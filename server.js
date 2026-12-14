// Hotaru — tiny self-hosted P2P screen share for friends.
// The server only relays connection setup (signaling). Video/audio go peer-to-peer.
const http = require('http');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { WebSocketServer } = require('ws');

const PORT = process.env.PORT || 3000;
const MAX_PER_ROOM = 8;

// TURN relay for when a direct connection fails (strict NAT/CGNAT).
// Uses Cloudflare TURN if CF_TURN_KEY_ID + CF_TURN_TOKEN are set (1000 GB/month free).
const STUN_ONLY = [{ urls: 'stun:stun.cloudflare.com:3478' }, { urls: 'stun:stun.l.google.com:19302' }];
let cached = null, cachedAt = 0;

async function getIceServers() {
  const { CF_TURN_KEY_ID: keyId, CF_TURN_TOKEN: token, METERED_URL } = process.env;
  if (!(keyId && token) && !METERED_URL) return STUN_ONLY;
  if (cached && Date.now() - cachedAt < 12 * 3600 * 1000) return cached; // creds last 24h
  try {
    let iceServers;
    if (keyId && token) {
      const r = await fetch(`https://rtc.live.cloudflare.com/v1/turn/keys/${keyId}/credentials/generate-ice-servers`, {
        method: 'POST',
        headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({ ttl: 86400 }),
      });
      if (!r.ok) throw new Error(`Cloudflare TURN HTTP ${r.status}`);
      ({ iceServers } = await r.json());
    } else {
      // Metered / Open Relay: https://<app>.metered.live/api/v1/turn/credentials?apiKey=...
      const r = await fetch(METERED_URL);
      if (!r.ok) throw new Error(`Metered TURN HTTP ${r.status}`);
      iceServers = await r.json();
    }
    // browsers block port 53, drop those URLs
    for (const s of iceServers) s.urls = [].concat(s.urls).filter((u) => !/:53\b/.test(u));
    cached = iceServers; cachedAt = Date.now();
    return cached;
  } catch (e) {
    console.error('TURN credentials failed, using STUN only:', e.message);
    return STUN_ONLY;
  }
}

const html = fs.readFileSync(path.join(__dirname, 'index.html'));

const server = http.createServer(async (req, res) => {
  if (req.url === '/ice') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    return res.end(JSON.stringify(await getIceServers()));
  }
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end(html);
});

// The server is deliberately dumb: rooms are opaque ids derived from the secret link,
// and signal payloads are AES-GCM ciphertext it can't read. It never sees names, the link or SDP.
const wss = new WebSocketServer({ server, maxPayload: 128 * 1024 });
const rooms = new Map(); // roomId -> Map(peerId -> ws)
let nextId = 1;

const send = (ws, obj) => ws.readyState === 1 && ws.send(JSON.stringify(obj));

// A connection can die without a goodbye (network change, a proxy dropping it): ping every 30 s and
// close the ones that didn't answer the last ping, so the room hears they left.
setInterval(() => {
  for (const ws of wss.clients) {
    if (ws.alive === false) { ws.terminate(); continue; }
    ws.alive = false;
    ws.ping();
  }
}, Number(process.env.PING_MS) || 30_000); // PING_MS: shorter in tests

// ---------- friends: who's online (friends only), friend requests ----------
// Each install has a key pair; its friend code is the start of a hash of its public keys, so a code
// can't be claimed without the key: a connection proves it by signing a random challenge. Online
// status goes only between mutual friends (each lists the other); requests wait in memory while
// their sender stays connected. Nothing is stored.
const online = new Map(); // code -> ws (its .friend: { code, ed, x, name, watch: Set })
const pendingRequests = new Map(); // target code -> Map(sender code -> request)

const B32 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
function friendCode(ed, x) {
  const h = crypto.createHash('sha256').update(ed).update(x).digest().subarray(0, 10);
  let bits = 0, value = 0, out = '';
  for (const byte of h) {
    value = (value << 8) | byte;
    bits += 8;
    while (bits >= 5) { out += B32[(value >>> (bits - 5)) & 31]; bits -= 5; }
  }
  return out.match(/.{4}/g).join('-');
}
const b64 = (s) => { try { const b = Buffer.from(String(s), 'base64url'); return b.length === 32 ? b : null; } catch { return null; } };
const isCode = (c) => typeof c === 'string' && /^[A-Z2-7]{4}(-[A-Z2-7]{4}){3}$/.test(c);
const cleanName = (n) => String(n || '').slice(0, 32);
const card = (f) => ({ code: f.code, ed: f.ed.toString('base64url'), x: f.x.toString('base64url'), name: f.name });
const mutual = (a, b) => a.friend.watch.has(b.friend.code) && b.friend.watch.has(a.friend.code);
function presenceTo(a, b, isOnline) {
  send(a, { type: 'presence', code: b.friend.code, online: isOnline, name: isOnline ? b.friend.name : undefined });
}
// a's friends list changed, or it came / went: everyone it's mutual with hears, and it hears them
function refreshPresence(ws, wasMutual = new Set()) {
  const now = new Set();
  for (const code of ws.friend.watch) {
    const other = online.get(code);
    if (other && other !== ws && mutual(ws, other)) {
      now.add(code);
      if (!wasMutual.has(code)) { presenceTo(ws, other, true); presenceTo(other, ws, true); }
    }
  }
  for (const code of wasMutual) {
    if (now.has(code)) continue;
    const other = online.get(code);
    presenceTo(ws, { friend: { code } }, false);
    if (other) presenceTo(other, ws, false);
  }
  ws.friend.mutual = now;
}
function deliverRequest(target, req) {
  send(target, { type: 'request', from: card(req.from) });
}
const requestBudget = new WeakMap();

function onFriendMessage(ws, msg) {
  const f = ws.friend;
  if (msg.type === 'hello' && !f) {
    const ed = b64(msg.ed), x = b64(msg.x);
    if (!ed || !x) return ws.close();
    ws.friend = { ed, x, name: cleanName(msg.name), watch: new Set(), mutual: new Set(), nonce: crypto.randomBytes(32).toString('base64url') };
    return send(ws, { type: 'challenge', nonce: ws.friend.nonce });
  }
  if (!f) return;
  if (msg.type === 'auth' && !f.code) {
    let ok = false;
    try {
      const key = crypto.createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: f.ed.toString('base64url') }, format: 'jwk' });
      ok = crypto.verify(null, Buffer.from(`hotaru-friends:${f.nonce}`), key, Buffer.from(String(msg.sig || ''), 'base64url'));
    } catch {}
    if (!ok) return ws.close();
    f.code = friendCode(f.ed, f.x);
    const old = online.get(f.code);
    if (old && old !== ws) old.close(); // the same install, connected again
    online.set(f.code, ws);
    send(ws, { type: 'ready', code: f.code });
    // requests that waited for us
    for (const req of pendingRequests.get(f.code)?.values() || []) deliverRequest(ws, req);
    return;
  }
  if (!f.code) return;
  if (msg.type === 'friends' && Array.isArray(msg.codes)) {
    if (typeof msg.name === 'string') f.name = cleanName(msg.name);
    const before = new Set(f.mutual);
    f.watch = new Set(msg.codes.filter(isCode).slice(0, 500));
    refreshPresence(ws, before);
    // the other side's view of us may have changed too
    for (const code of new Set([...before, ...f.watch])) {
      const other = online.get(code);
      if (other && other !== ws) refreshPresence(other, new Set(other.friend.mutual));
    }
  } else if (msg.type === 'request' && isCode(msg.to) && msg.to !== f.code) {
    const used = requestBudget.get(ws) || 0;
    if (used >= 30) return; // per connection, plenty for people
    requestBudget.set(ws, used + 1);
    if (!pendingRequests.has(msg.to)) pendingRequests.set(msg.to, new Map());
    const req = { from: f };
    pendingRequests.get(msg.to).set(f.code, req);
    (f.sent ||= new Set()).add(msg.to);
    const target = online.get(msg.to);
    if (target) deliverRequest(target, req);
  } else if ((msg.type === 'accept' || msg.type === 'decline') && isCode(msg.to)) {
    // an answer to a request it got: the sender hears (with our keys, when it's a yes)
    const req = pendingRequests.get(f.code)?.get(msg.to);
    if (!req) return;
    pendingRequests.get(f.code).delete(msg.to);
    const sender = online.get(msg.to);
    if (sender) send(sender, msg.type === 'accept' ? { type: 'accepted', from: card(f) } : { type: 'declined', from: f.code });
  } else if (['call', 'call-end', 'call-answer'].includes(msg.type) && isCode(msg.to) && f.mutual.has(msg.to)) {
    // calls, between friends who are both online: ringing, hanging up before an answer, the answer.
    // The room is theirs already (from their keys), so this only rings.
    const other = online.get(msg.to);
    if (!other) return;
    if (msg.type === 'call') send(other, { type: 'call', from: f.code, name: f.name });
    else if (msg.type === 'call-end') send(other, { type: 'call-end', from: f.code });
    else send(other, { type: 'call-answer', from: f.code, accept: msg.accept === true });
  }
}

function onFriendClose(ws) {
  const f = ws.friend;
  if (!f?.code || online.get(f.code) !== ws) return;
  online.delete(f.code);
  for (const code of f.mutual) {
    const other = online.get(code);
    if (other) { presenceTo(other, ws, false); other.friend.mutual.delete(f.code); }
  }
  // its requests stop waiting (it sends them again next time)
  for (const to of f.sent || []) {
    pendingRequests.get(to)?.delete(f.code);
    if (pendingRequests.get(to)?.size === 0) pendingRequests.delete(to);
  }
}

wss.on('connection', (ws) => {
  let room = null;
  let id = null;
  ws.on('pong', () => { ws.alive = true; });

  ws.on('message', (raw) => {
    let msg;
    try { msg = JSON.parse(raw); } catch { return; }

    if (['hello', 'auth', 'friends', 'request', 'accept', 'decline', 'call', 'call-end', 'call-answer'].includes(msg.type) && !room) {
      onFriendMessage(ws, msg);
    } else if (msg.type === 'join' && !room && !ws.friend) {
      const roomId = String(msg.room || '');
      if (!/^[0-9a-f]{32}$/.test(roomId)) return ws.close(); // old clients / garbage
      if (!rooms.has(roomId)) rooms.set(roomId, new Map());
      const peers = rooms.get(roomId);
      if (peers.size >= MAX_PER_ROOM) { send(ws, { type: 'full' }); return ws.close(); }

      room = roomId;
      id = String(nextId++);
      send(ws, { type: 'welcome', id, peers: [...peers.keys()] });
      for (const peerWs of peers.values()) send(peerWs, { type: 'peer-joined', id });
      peers.set(id, ws);
      console.log(`[room ${room.slice(0, 6)}] peer ${id} joined (${peers.size} in room)`);
    } else if (msg.type === 'signal' && room) {
      if (typeof msg.data !== 'string') return;
      const target = rooms.get(room)?.get(String(msg.to));
      if (target) send(target, { type: 'signal', from: id, data: msg.data });
    }
  });

  ws.on('close', () => {
    onFriendClose(ws);
    if (!room) return;
    const peers = rooms.get(room);
    if (!peers?.delete(id)) return;
    for (const peerWs of peers.values()) send(peerWs, { type: 'peer-left', id });
    if (peers.size === 0) rooms.delete(room);
  });
});

server.listen(PORT, () => console.log(`Hotaru on http://localhost:${PORT}`));

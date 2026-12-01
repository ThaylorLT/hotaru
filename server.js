// Hotaru — tiny self-hosted P2P screen share for friends.
// The server only relays connection setup (signaling). Video/audio go peer-to-peer.
const http = require('http');
const fs = require('fs');
const path = require('path');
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

wss.on('connection', (ws) => {
  let room = null;
  let id = null;
  ws.on('pong', () => { ws.alive = true; });

  ws.on('message', (raw) => {
    let msg;
    try { msg = JSON.parse(raw); } catch { return; }

    if (msg.type === 'join' && !room) {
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
    if (!room) return;
    const peers = rooms.get(room);
    if (!peers?.delete(id)) return;
    for (const peerWs of peers.values()) send(peerWs, { type: 'peer-left', id });
    if (peers.size === 0) rooms.delete(room);
  });
});

server.listen(PORT, () => console.log(`Hotaru on http://localhost:${PORT}`));

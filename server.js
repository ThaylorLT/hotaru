// Telinha — tiny self-hosted P2P screen share for friends.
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
  const { CF_TURN_KEY_ID: keyId, CF_TURN_TOKEN: token } = process.env;
  if (!keyId || !token) return STUN_ONLY;
  if (cached && Date.now() - cachedAt < 12 * 3600 * 1000) return cached; // creds last 24h
  try {
    const r = await fetch(`https://rtc.live.cloudflare.com/v1/turn/keys/${keyId}/credentials/generate-ice-servers`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ ttl: 86400 }),
    });
    if (!r.ok) throw new Error(`Cloudflare TURN HTTP ${r.status}`);
    const { iceServers } = await r.json();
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

const wss = new WebSocketServer({ server });
const rooms = new Map(); // roomName -> Map(id -> { ws, name })
let nextId = 1;

const send = (ws, obj) => ws.readyState === 1 && ws.send(JSON.stringify(obj));

wss.on('connection', (ws) => {
  let room = null;
  let id = null;

  ws.on('message', (raw) => {
    let msg;
    try { msg = JSON.parse(raw); } catch { return; }

    if (msg.type === 'join' && !room) {
      const roomName = String(msg.room || '').slice(0, 64);
      if (!roomName) return;
      if (!rooms.has(roomName)) rooms.set(roomName, new Map());
      const peers = rooms.get(roomName);
      if (peers.size >= MAX_PER_ROOM) { send(ws, { type: 'full' }); return ws.close(); }

      room = roomName;
      id = String(nextId++);
      const name = String(msg.name || 'anon').slice(0, 32);
      send(ws, { type: 'welcome', id, peers: [...peers].map(([pid, p]) => ({ id: pid, name: p.name })) });
      for (const p of peers.values()) send(p.ws, { type: 'peer-joined', id, name });
      peers.set(id, { ws, name });
      console.log(`[${room}] ${name} joined (${peers.size} in room)`);
    } else if (msg.type === 'signal' && room) {
      const target = rooms.get(room)?.get(String(msg.to));
      if (target) send(target.ws, { type: 'signal', from: id, data: msg.data });
    }
  });

  ws.on('close', () => {
    if (!room) return;
    const peers = rooms.get(room);
    if (!peers?.delete(id)) return;
    for (const p of peers.values()) send(p.ws, { type: 'peer-left', id });
    if (peers.size === 0) rooms.delete(room);
  });
});

server.listen(PORT, () => console.log(`Telinha on http://localhost:${PORT}`));

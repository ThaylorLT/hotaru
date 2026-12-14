// Friends on the server (server.js): a key proves a friend code, requests reach their target (also
// one that comes online later), an accept hands over the keys, and online status goes only between
// mutual friends. Plain WebSocket clients with Node's own Ed25519/X25519 keys, no browser.
const { spawn } = require('child_process');
const crypto = require('crypto');
const path = require('path');
const WebSocket = require('ws');

const PORT = 3590;
const URL = `ws://localhost:${PORT}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let passed = 0, failed = 0;
function check(name, ok, detail = '') {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name} ${ok ? '' : detail}`);
  ok ? passed++ : failed++;
}

function identity() {
  const ed = crypto.generateKeyPairSync('ed25519');
  const x = crypto.generateKeyPairSync('x25519');
  const raw = (k) => Buffer.from(k.export({ format: 'jwk' }).x, 'base64url');
  return { ed, edPub: raw(ed.publicKey), xPub: raw(x.publicKey) };
}

// one install's friends connection: every message it got, kept
function connect(id, name, { auth = true } = {}) {
  return new Promise((resolve) => {
    const ws = new WebSocket(URL);
    const c = { ws, got: [], code: null };
    c.send = (m) => ws.send(JSON.stringify(m));
    c.last = (type) => [...c.got].reverse().find((m) => m.type === type);
    c.wait = async (pred, ms = 3000) => {
      for (const t = Date.now(); Date.now() - t < ms; await sleep(30)) {
        const m = c.got.find(pred);
        if (m) return m;
      }
      return null;
    };
    ws.on('message', (raw) => {
      const m = JSON.parse(raw);
      c.got.push(m);
      if (m.type === 'challenge') {
        const sig = auth ? crypto.sign(null, Buffer.from(`hotaru-friends:${m.nonce}`), id.ed.privateKey) : Buffer.alloc(64);
        c.send({ type: 'auth', sig: sig.toString('base64url') });
      }
      if (m.type === 'ready') { c.code = m.code; resolve(c); }
    });
    ws.on('close', () => { c.closed = true; resolve(c); });
    ws.on('open', () => c.send({ type: 'hello', ed: id.edPub.toString('base64url'), x: id.xPub.toString('base64url'), name }));
  });
}

(async () => {
  const server = spawn('node', ['server.js'], { cwd: path.join(__dirname, '..'), env: { ...process.env, PORT }, stdio: 'ignore' });
  await sleep(700);
  try {
    const lucasId = identity(), biaId = identity(), evaId = identity();

    const forged = await connect(lucasId, 'impostor', { auth: false });
    check('a code needs its key: a wrong signature is shut out', forged.closed && !forged.code);

    const lucas = await connect(lucasId, 'Lucas');
    check('a signed challenge gives the friend code', /^[A-Z2-7]{4}(-[A-Z2-7]{4}){3}$/.test(lucas.code || ''), lucas.code);
    const again = await connect(lucasId, 'Lucas');
    check('the same key, the same code', again.code === lucas.code);
    check('…and the older connection goes', !!(await (async () => { await sleep(200); return lucas.ws.readyState !== 1; })()));
    const l = again;

    // Lucas asks Bia, who isn't online yet: the request waits for her
    l.send({ type: 'request', to: 'AAAA-BBBB-CCCC-DDDD' }); // nobody: nothing happens
    const biaCode = await (async () => { const b = await connect(biaId, 'Bia'); const code = b.code; b.ws.close(); await sleep(100); return code; })();
    l.send({ type: 'request', to: biaCode });
    await sleep(100);
    const bia = await connect(biaId, 'Bia');
    const req = await bia.wait((m) => m.type === 'request');
    check('a request waits until its target comes online', req?.from?.code === l.code && req.from.name === 'Lucas', JSON.stringify(req));
    check('it carries the sender\'s keys', req?.from?.ed === lucasId.edPub.toString('base64url') && req?.from?.x === lucasId.xPub.toString('base64url'));

    // not friends yet: no online status either way, even if one lists the other
    bia.send({ type: 'friends', codes: [l.code] });
    await sleep(200);
    check('one side listing the other shows nothing', !l.got.some((m) => m.type === 'presence') && !bia.got.some((m) => m.type === 'presence'));

    bia.send({ type: 'accept', to: l.code });
    const acc = await l.wait((m) => m.type === 'accepted');
    check('an accept hands over Bia\'s keys', acc?.from?.code === bia.code && acc.from.ed === biaId.edPub.toString('base64url'), JSON.stringify(acc));
    l.send({ type: 'friends', codes: [bia.code] });
    const seenByL = await l.wait((m) => m.type === 'presence' && m.code === bia.code && m.online);
    const seenByB = await bia.wait((m) => m.type === 'presence' && m.code === l.code && m.online);
    check('mutual friends: each sees the other online, with the name', seenByL?.name === 'Bia' && seenByB?.name === 'Lucas');

    // a stranger who knows Lucas's code sees nothing
    const eva = await connect(evaId, 'Eva');
    eva.send({ type: 'friends', codes: [l.code] });
    await sleep(300);
    check('a stranger with your code doesn\'t see you online', !eva.got.some((m) => m.type === 'presence'));
    eva.send({ type: 'request', to: l.code });
    const evaReq = await l.wait((m) => m.type === 'request' && m.from.code === eva.code);
    l.send({ type: 'decline', to: eva.code });
    check('a declined request tells its sender', !!evaReq && !!(await eva.wait((m) => m.type === 'declined' && m.from === l.code)));

    // calls: friends ring each other; a stranger can't ring
    l.send({ type: 'call', to: bia.code });
    const ring = await bia.wait((m) => m.type === 'call');
    check('a call rings the friend, with who', ring?.from === l.code && ring.name === 'Lucas', JSON.stringify(ring));
    bia.send({ type: 'call-answer', to: l.code, accept: true });
    check('the answer gets back to the caller', (await l.wait((m) => m.type === 'call-answer'))?.accept === true);
    l.send({ type: 'call', to: bia.code });
    await bia.wait((m) => m.type === 'call' && bia.got.filter((x) => x.type === 'call').length === 2);
    l.send({ type: 'call-end', to: bia.code });
    check('hanging up before an answer stops the ringing', !!(await bia.wait((m) => m.type === 'call-end' && m.from === l.code)));
    eva.send({ type: 'call', to: l.code });
    await sleep(300);
    check('a stranger can\'t ring you', !l.got.some((m) => m.type === 'call'));

    bia.ws.close();
    check('going offline tells the friend', !!(await l.wait((m) => m.type === 'presence' && m.code === bia.code && m.online === false)));
    const bia2 = await connect(biaId, 'Bia');
    bia2.send({ type: 'friends', codes: [l.code] });
    check('coming back tells the friend again', !!(await l.wait((m, i) => m.type === 'presence' && m.code === bia.code && m.online && l.got.indexOf(m) > l.got.findIndex((x) => x.online === false))));
    // Lucas removes Bia: both stop seeing each other
    const before = bia2.got.length;
    l.send({ type: 'friends', codes: [] });
    check('unfriending: the other sees you go offline', !!(await bia2.wait((m) => bia2.got.indexOf(m) >= before && m.type === 'presence' && m.code === l.code && m.online === false)));
    for (const c of [l, bia2, eva]) c.ws.close();
  } catch (e) {
    check('test crashed', false, e.stack);
  } finally {
    server.kill();
    console.log(`\n${passed}/${passed + failed} passed`);
    process.exit(failed ? 1 : 0);
  }
})();

// The server restarts in the middle of a room (free hosts do that). Everyone stays connected: the
// website and the native app reconnect in the background, and when the same person (hello.cid)
// shows up on a new server id, the connection both still have is kept (hello.keep): nothing
// restarts. Nobody "leaves" or "joins" in the chat.
// Run: node test/reconnect.js   (after `cargo build --release` in native/)
const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const path = require('path');

const ROOT = path.join(__dirname, '..');
const CHROME = process.env.CHROME || '/usr/bin/google-chrome';
const BIN = process.env.HOTARU_BIN || path.join(ROOT, 'native/target/release/hotaru');
const PORT = 3410;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const check = (name, ok, extra = '') => { results.push(ok); console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${ok || !extra ? '' : '  ' + extra}`); };
const until = async (fn, ms = 15000) => { const end = Date.now() + ms; let v; while (Date.now() < end) { if ((v = await fn())) return v; await sleep(200); } return v; };

const startServer = () => spawn('node', ['server.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: 'ignore' });

// animated canvas + tone instead of a real screen (same as e2e.js)
const fakeDisplay = () => {
  MediaDevices.prototype.getDisplayMedia = async function () {
    const c = Object.assign(document.createElement('canvas'), { width: 640, height: 360 });
    const ctx = c.getContext('2d');
    let f = 0;
    setInterval(() => { ctx.fillStyle = `hsl(${f++ % 360},70%,50%)`; ctx.fillRect(0, 0, 640, 360); }, 33);
    const stream = c.captureStream(30);
    const ac = new AudioContext();
    const osc = ac.createOscillator(); const dst = ac.createMediaStreamDestination();
    osc.connect(dst); osc.start();
    stream.addTrack(dst.stream.getAudioTracks()[0]);
    return stream;
  };
};

function startNative(link, name) {
  const proc = spawn(BIN, ['join', link, '--name', name], { stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, HOTARU_FAKE_SCREEN: '1', HOTARU_FAKE_MIC: '1' } });
  const lines = [];
  for (const stream of [proc.stdout, proc.stderr]) {
    let buf = '';
    stream.on('data', (d) => {
      buf += d.toString();
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        lines.push(buf.slice(0, i));
        if (process.env.NATIVE_LOG) console.log(`  ${name} | ${buf.slice(0, i)}`);
        buf = buf.slice(i + 1);
      }
    });
  }
  return { lines, has: (re) => lines.some((l) => re.test(l)), count: (re) => lines.filter((l) => re.test(l)).length, say: (t) => proc.stdin.write(t + '\n'), kill: () => proc.kill() };
}

(async () => {
  let server = startServer();
  await sleep(800);
  const browser = await puppeteer.launch({ executablePath: CHROME, headless: 'new', args: ['--no-sandbox', '--no-proxy-server', '--autoplay-policy=no-user-gesture-required', '--use-fake-ui-for-media-stream'] });
  const pageErrors = [];
  const open = async (url, name, room) => {
    const page = await (await browser.createBrowserContext()).newPage();
    page.on('pageerror', (e) => pageErrors.push(`${name}: ${e.message}`));
    if (process.env.PAGE_LOG) page.on('console', (m) => console.log(`  ${name} console | ${m.text()}`));
    await page.evaluateOnNewDocument(fakeDisplay);
    // no start screen: the name is saved beforehand (asked only on a first visit); a link
    // joins its room, and without one the sidebar's + makes a new room
    await page.evaluateOnNewDocument((n) => { localStorage.setItem('telinha-name', n); sessionStorage.setItem('hotaru-stay-out', '1'); }, name);
    await page.goto(url);
    if (!url.includes('#')) {
      await page.$eval('#addRoomBtn', (b) => b.click());
      if (room) await page.$eval('#addInput', (e, n) => { e.value = n; }, room);
      await Promise.all([page.waitForNavigation(), page.$eval('#addBtn', (b) => b.click())]);
    }
    await page.waitForFunction(() => joined, { timeout: 15000 });
    await page.$eval('#voiceBtn', (b) => b.click()); // in the call: screens go to the people in it
    await page.waitForFunction(() => me.voice.on, { timeout: 10000 });
    return page;
  };
  const frames = (p, label) => p.evaluate((label) => {
    const v = [...document.querySelectorAll('.tile')].find((t) => t.querySelector('.label')?.textContent === label)?.querySelector('video');
    return v && v.videoWidth ? v.getVideoPlaybackQuality().totalVideoFrames : 0;
  }, label);
  const playing = async (p, label) => { const a = await frames(p, label); await sleep(1000); const b = await frames(p, label); return b > a; };
  const texts = (p) => p.$$eval('#messages .msg .text', (els) => els.map((e) => e.textContent));
  const sinceRestart = async (p) => { const t = await texts(p); return t.slice(t.findIndex((x) => x.startsWith('Lost the server'))); };
  const say = (p, text) => p.evaluate((t) => { $('chatInput').value = t; $('chatForm').requestSubmit(); }, text);
  // everyone connected exactly once (no old connection left over), by name
  const settled = (p, names) => p.evaluate((names) => {
    const ps = [...peers.values()];
    return ps.length === names.length && ps.every((x) => !x.orphan && x.pc.connectionState === 'connected' && x.dc?.readyState === 'open')
      && names.every((n) => ps.some((x) => x.name === n));
  }, names);
  let n1, n2;
  try {
    const a = await open(`http://localhost:${PORT}/`, 'Lucas', 'reconnect');
    const link = await a.evaluate(() => location.href);
    n1 = startNative(link, 'Nativo');
    n2 = startNative(link, 'Nativo2');
    const b = await open(link, 'Bia');
    check('everyone connects', !!(await until(async () => n1.has(/connected to Bia/) && n2.has(/connected to Bia/) && await settled(a, ['Nativo', 'Nativo2', 'Bia']), 30000)));
    // one after the other: two apps changing their connection at the very same moment collide, and
    // webrtcbin can't take back an offer (PROTOCOL.md: WebRTC)
    n1.say('/voice');
    await until(() => n1.has(/\[voice\] you: in voice/) && n2.has(/\[voice\] Nativo: in voice/));
    await sleep(1500);
    n2.say('/voice');
    await until(() => n2.has(/\[voice\] you: in voice/) && n1.has(/\[voice\] Nativo2: in voice/));
    await sleep(1500);
    n1.say('/share');
    await b.$eval('#shareBtn', (x) => x.click());
    const tilesInfo = (p) => p.evaluate(() => [...document.querySelectorAll('.tile')].map((t) => { const v = t.querySelector('video'); return `${t.dataset.key}:${t.querySelector(".label").textContent}:${v?.videoWidth}x${v?.videoHeight}:${v?.getVideoPlaybackQuality().totalVideoFrames}:${v?.paused}:${v?.readyState}`; }));
    check('Lucas plays Nativo\'s screen', !!(await until(() => playing(a, 'Nativo'), 25000)), JSON.stringify(await tilesInfo(a)));
    check('Lucas plays Bia\'s screen', !!(await until(() => playing(a, 'Bia'), 25000)),
      JSON.stringify(await tilesInfo(a)));

    // the server restarts
    server.kill('SIGKILL');
    await sleep(1500);
    server = startServer();
    check('native: notices the server is gone', !!(await until(() => n1.has(/^\[room\] lost the server/), 10000)), n1.lines.join('\n'));
    check('website: notices the server is gone', !!(await until(async () => (await texts(a)).some((t) => t.startsWith('Lost the server')), 10000)));
    n1.say('during the restart');
    check('chat still works with no server', !!(await until(async () => (await texts(a)).includes('during the restart'))));
    check('native: reconnects', !!(await until(() => n1.has(/^\[room\] reconnected to the server/), 30000)), n1.lines.join('\n'));
    check('website: reconnects', !!(await until(async () => (await texts(a)).includes('Reconnected to the server.') && (await texts(b)).includes('Reconnected to the server.'), 30000)));
    check('native: did not leave the room', !n1.has(/^\[room\] left/));

    // the connections are kept, everywhere
    check('Lucas: everyone connected, nobody twice', !!(await until(() => settled(a, ['Nativo', 'Nativo2', 'Bia']), 30000)),
      JSON.stringify(await a.evaluate(() => [...peers.values()].map((x) => `${x.key}:${x.name}:${x.orphan}:${x.pc.connectionState}`))));
    check('Bia: same', !!(await until(() => settled(b, ['Lucas', 'Nativo', 'Nativo2']), 30000)));
    check('Nativo: kept the connections to Lucas, Bia and Nativo2', !!(await until(() => n1.has(/^\[peer\] Lucas: still connected/) && n1.has(/^\[peer\] Bia: still connected/) && n1.has(/^\[peer\] Nativo2: still connected/), 30000)), n1.lines.join('\n'));
    check('Nativo: nothing reconnected', !n1.has(/: reconnected$/), n1.lines.join('\n'));
    check('Lucas plays Nativo\'s screen again', !!(await until(() => playing(a, 'Nativo'), 25000)),
      JSON.stringify(await tilesInfo(a)) + '\n' + JSON.stringify(await a.evaluate(() => [...peers.values()].map((x) => `${x.key}:${x.name}:${x.pc.signalingState}:${x.pc.connectionState}:` + x.pc.getTransceivers().map((t) => `${t.mid}/${t.direction}/${t.currentDirection}`).join(','))), null, 1));
    check('Lucas plays Bia\'s screen again', !!(await until(() => playing(a, 'Bia'), 25000)));
    const rtcInfo = (p) => p.evaluate(() => [...peers.values()].map((x) => `${x.key}:${x.name}:${x.pc.signalingState}:${x.pc.connectionState}:defer=${x.deferTracks}:polite=${x.polite}:` +
      x.pc.getTransceivers().map((t) => `${t.mid}/${t.direction}/${t.currentDirection}/${t.sender.track?.kind}`).join(',')));
    check('Nativo2 still receives both screens, never restarted', n2.count(/^\[media\] receiving video from Nativo$/) === 1 && n2.count(/^\[media\] receiving video from Bia$/) === 1,
      JSON.stringify(await rtcInfo(b), null, 1));
    const restarted = (await sinceRestart(a)).concat(await sinceRestart(b)).filter((t) => t.endsWith('started sharing'));
    check('no "started sharing" again', restarted.length === 0, restarted.join(' | '));
    check('one tile per screen for Lucas', (await a.$$eval('.tile', (t) => t.length)) === 2);
    await sleep(6000); // a wrong "left" would show up 5 s after an old connection ends
    const noise = (await sinceRestart(a)).concat(await sinceRestart(b)).filter((t) => / (left|joined)$/.test(t));
    check('nobody "left" or "joined" in the chat', noise.length === 0, noise.join(' | '));
    await say(a, 'after the restart');
    check('chat reaches everyone on the new connections', !!(await until(async () => (await texts(b)).includes('after the restart') && n1.has(/Lucas: after the restart/), 10000)));

    // someone new joins after the restart
    const d = await open(link, 'Dani');
    check('newcomer plays both screens', !!(await until(async () => await playing(d, 'Nativo') && await playing(d, 'Bia'), 25000)));
    check('Lucas sees Dani join', !!(await until(async () => (await texts(a)).includes('Dani joined') && await settled(a, ['Nativo', 'Nativo2', 'Bia', 'Dani']), 15000)));

    // Lucas's connection to the server dies without the server noticing (it still holds the old one,
    // as can happen behind a proxy): Lucas reconnects, and everyone keeps one connection to Lucas
    const textsBefore = (await texts(b)).length;
    await a.evaluate(() => {
      window.oldWs = ws;
      ws.onmessage = null; ws.onclose = null;
      for (const p of peers.values()) p.orphan = true;
      reconnecting = true;
      connect();
    });
    check('Nativo: keeps its connection to Lucas', !!(await until(() => n1.count(/^\[peer\] Lucas: still connected/) >= 2, 20000)), n1.lines.join('\n'));
    check('Bia: one connection to Lucas', !!(await until(() => settled(b, ['Lucas', 'Nativo', 'Nativo2', 'Dani']), 20000)),
      JSON.stringify(await b.evaluate(() => [...peers.values()].map((x) => `${x.key}:${x.name}:${x.orphan}:${x.pc.connectionState}`))));
    await a.evaluate(() => window.oldWs.close()); // the server notices now: peer-left for the old id
    check('Lucas: one connection to everyone', !!(await until(() => settled(a, ['Nativo', 'Nativo2', 'Bia', 'Dani']), 20000)));
    check('Lucas plays both screens', !!(await until(async () => await playing(a, 'Nativo') && await playing(a, 'Bia'), 25000)));
    const noise2 = (await texts(b)).slice(textsBefore).filter((t) => / (left|joined)$/.test(t));
    check('no "left"/"joined" for Lucas', noise2.length === 0, noise2.join(' | '));

    // a connection between two people fails while the server's fine: it's rebuilt, quietly
    {
      const textsA = (await texts(a)).length;
      const nativoReplaced = n1.count(/^\[peer\] Lucas: reconnected/);
      await a.evaluate(() => rebuild([...peers.values()].find((p) => p.name === 'Nativo' && !p.orphan)));
      check('rebuild (browser ↔ app): Nativo swaps in the fresh connection from Lucas', !!(await until(() => n1.count(/^\[peer\] Lucas: reconnected/) > nativoReplaced, 20000)), n1.lines.slice(-15).join('\n'));
      check('rebuild (browser ↔ app): Lucas is connected to Nativo again, once', !!(await until(() => a.evaluate(() => {
        const ps = [...peers.values()].filter((p) => p.name === 'Nativo');
        return ps.length === 1 && ps[0].pc.connectionState === 'connected';
      }), 25000)), JSON.stringify(await a.evaluate(() => [...peers.values()].map((p) => [p.key, p.name, p.orphan, p.pc.connectionState]))));
      check('rebuild (browser ↔ app): Lucas plays Nativo\'s screen again', !!(await until(() => playing(a, 'Nativo'), 25000)));
      const noise3 = (await texts(a)).slice(textsA).filter((t) => / (left|joined)$/.test(t));
      check('rebuild (browser ↔ app): no "left"/"joined"', noise3.length === 0, noise3.join(' | '));

      const n2got = n2.count(/^\[media\] receiving video from Nativo$/);
      const n1replaced = n1.count(/^\[peer\] Nativo2: reconnected/);
      const [n1at, n2at] = [n1.lines.length, n2.lines.length];
      n2.say('/rebuild Nativo');
      check('rebuild (app ↔ app): both swap in a fresh connection', !!(await until(() => n1.count(/^\[peer\] Nativo2: reconnected/) > n1replaced && n2.has(/^\[peer\] Nativo: reconnected/), 20000)),
        n2.lines.slice(-15).join('\n'));
      check('rebuild (app ↔ app): Nativo2 gets Nativo\'s screen again', !!(await until(() => n2.count(/^\[media\] receiving video from Nativo$/) > n2got, 25000)), n2.lines.slice(-15).join('\n'));
      const noise4 = n1.lines.slice(n1at).concat(n2.lines.slice(n2at)).filter((l) => / (left|joined)/.test(l) && !l.startsWith('[debug]'));
      check('rebuild (app ↔ app): no "left"/"joined"', noise4.length === 0, noise4.join('\n'));
    }

    // leaving still works
    await a.close();
    check('Nativo notices Lucas left', !!(await until(() => n1.has(/^\[peer\] Lucas left/), 20000)), n1.lines.join('\n'));
    check('Bia sees Lucas left', !!(await until(async () => (await texts(b)).includes('Lucas left'), 20000)));
    const errs = n1.lines.concat(n2.lines).filter((l) => !l.startsWith('[debug]') && !/gupnp/.test(l) && /failed decryption|could not|\[webrtc\]/i.test(l));
    check('no errors', errs.length === 0 && pageErrors.length === 0, errs.concat(pageErrors).join('\n'));
  } catch (e) {
    check('test crashed', false, e.stack);
  } finally {
    n1?.kill(); n2?.kill();
    await browser.close();
    server.kill();
    const failed = results.filter((ok) => !ok).length;
    console.log(`\n${results.length - failed}/${results.length} passed`);
    process.exit(failed ? 1 : 0);
  }
})();

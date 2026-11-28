// End-to-end: the native Rust client in a room with the real website (headless Chrome).
// Run: node test/native-e2e.js   (after `cargo build --release` in native/)
// Env: CHROME=/path/to/chrome   TELINHA_BIN=/path/to/telinha
const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const path = require('path');
const fs = require('fs');

const ROOT = path.join(__dirname, '..');
const CHROME = process.env.CHROME || '/usr/bin/google-chrome';
const BIN = process.env.TELINHA_BIN || path.join(ROOT, 'native/target/release/telinha');
const PORT = 3400;
const BASE = `http://localhost:${PORT}/`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const check = (name, ok, extra = '') => { results.push(ok); console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${ok || !extra ? '' : '  ' + extra}`); };
const until = async (fn, ms = 15000) => { const end = Date.now() + ms; let v; while (Date.now() < end) { if ((v = await fn())) return v; await sleep(200); } return v; };

// fake screen with audio for the browser that shares
const fakeDisplay = () => {
  MediaDevices.prototype.getDisplayMedia = async function () {
    const c = Object.assign(document.createElement('canvas'), { width: 640, height: 360 });
    const x = c.getContext('2d'); let f = 0;
    setInterval(() => { x.fillStyle = `hsl(${f++ % 360},70%,50%)`; x.fillRect(0, 0, 640, 360); }, 33);
    const s = c.captureStream(30);
    const ac = new AudioContext(); const o = ac.createOscillator(); const d = ac.createMediaStreamDestination();
    o.connect(d); o.start(); s.addTrack(d.stream.getAudioTracks()[0]);
    return s;
  };
};

// the native client, with its output collected line by line
function startNative(link, name) {
  const proc = spawn(BIN, ['join', link, '--name', name], { stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env } });
  const lines = [];
  for (const stream of [proc.stdout, proc.stderr]) {
    let buf = '';
    stream.on('data', (d) => {
      buf += d.toString();
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i);
        lines.push(line);
        if (process.env.NATIVE_LOG) console.log(`  | ${line}`);
        buf = buf.slice(i + 1);
      }
    });
  }
  return {
    lines,
    has: (re) => lines.some((l) => re.test(l)),
    say: (text) => proc.stdin.write(text + '\n'),
    quit: () => proc.stdin.write('/quit\n'),
    exited: new Promise((r) => proc.on('exit', r)),
    kill: () => proc.kill(),
  };
}

(async () => {
  const log = fs.openSync('/tmp/telinha-native-server.log', 'w');
  const server = spawn('node', ['server.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: ['ignore', log, log] });
  await sleep(800);
  const browser = await puppeteer.launch({
    executablePath: CHROME, headless: 'new',
    args: ['--no-sandbox', '--no-proxy-server', '--disable-background-networking', '--disable-sync', '--no-first-run',
      '--disable-component-update', '--autoplay-policy=no-user-gesture-required'],
  });
  const open = async (url, name, room) => {
    const ctx = await browser.createBrowserContext();
    const page = await ctx.newPage();
    page.on('pageerror', (e) => console.log(`  [${name} pageerror] ${e.message}`));
    page.on('console', (m) => { if (m.type() === 'error') console.log(`  [${name} console.error] ${m.text()}`); });
    await page.evaluateOnNewDocument(fakeDisplay);
    await page.goto(url);
    await page.$eval('#nameInput', (e, n) => { e.value = n; }, name);
    if (room) await page.$eval('#roomInput', (e, n) => { e.value = n; }, room);
    await page.$eval('#joinBtn', (b) => b.click());
    await page.waitForSelector('#app', { visible: true });
    return page;
  };
  const members = (p) => p.$$eval('.member:not(.self)', (els) => els.map((e) => `${e.querySelector('.name').textContent}:${e.className}`));
  const msgs = (p) => p.$$eval('#messages .msg:not(.sys)', (els) => els.map((e) => `${e.querySelector('b').textContent}: ${e.querySelector('.text').textContent}`));
  const sys = (p) => p.$$eval('#messages .sys', (els) => els.map((e) => e.textContent));
  const say = async (p, t) => { await p.$eval('#chatInput', (e, v) => { e.value = v; }, t); await p.$eval('#chatForm', (f) => f.requestSubmit()); };
  let native;

  try {
    // 1. Lucas (browser) creates the room and says something before the native client arrives
    const a = await open(BASE, 'Lucas', 'Game Night');
    const link = await a.evaluate(() => location.href);
    await say(a, 'before native');

    // 2. the native client joins with the same link
    native = startNative(link, 'Nativo');
    check('native: joins the room (same room id as the browser)', await until(() => native.has(/^\[room\] joined "game-night" as Nativo/)), native.lines.join('\n'));
    check('native: learns Lucas\'s name from his encrypted hello', await until(() => native.has(/^\[peer\] Lucas is here/)), native.lines.join('\n'));
    check('native: WebRTC connection to the browser', await until(() => native.has(/^\[peer\] connected to Lucas/)), native.lines.join('\n'));
    check('browser: sees Nativo connected (green)', !!(await until(async () => (await members(a)).find((m) => m.startsWith('Nativo') && m.includes('connected')))), JSON.stringify(await members(a)));
    check('browser: system message "Nativo joined"', !!(await until(async () => (await sys(a)).some((t) => t.includes('Nativo joined')))));
    check('native: receives chat history on join', await until(() => native.has(/^\[chat\] \d\d:\d\d Lucas: before native$/)), native.lines.join('\n'));

    // 3. chat both ways
    await say(a, 'oi nativo, tudo bem? ✓');
    check('native: receives a live message (UTF-8 intact)', await until(() => native.has(/^\[chat\] \d\d:\d\d Lucas: oi nativo, tudo bem\? ✓$/)), native.lines.join('\n'));
    native.say('oi browser, aqui é o Rust');
    check('browser: receives the native message', !!(await until(async () => (await msgs(a)).includes('Nativo: oi browser, aqui é o Rust'))), JSON.stringify(await msgs(a)));

    // 4. Suélen joins after the native client: she starts the connection, native answers
    const b = await open(link, 'Suélen');
    check('native: "Suélen joined"', await until(() => native.has(/^\[peer\] Suélen joined/)), native.lines.join('\n'));
    check('native: connected to Suélen (native answering side)', await until(() => native.has(/^\[peer\] connected to Suélen/)), native.lines.join('\n'));
    const histB = await until(async () => { const m = await msgs(b); return m.length >= 3 && m; });
    check('browser B: history from both peers, no duplicates', JSON.stringify(histB) === JSON.stringify(['Lucas: before native', 'Lucas: oi nativo, tudo bem? ✓', 'Nativo: oi browser, aqui é o Rust']), JSON.stringify(await msgs(b)));
    await say(b, 'cheguei');
    check('native: receives Suélen\'s message', await until(() => native.has(/^\[chat\] \d\d:\d\d Suélen: cheguei$/)), native.lines.join('\n'));

    // 5. Lucas shares his screen: the native client receives video and audio (and stays up)
    await a.$eval('#shareBtn', (x) => x.click());
    check('native: receives Lucas\'s video and audio', await until(() => native.lines.filter((l) => /^\[media\] receiving .* from Lucas/.test(l)).length >= 2), native.lines.join('\n'));
    const bSees = await until(async () => b.$$eval('.tile:not([data-peer="me"]) video', (vs) => vs.some((v) => v.videoWidth > 0)));
    check('browser B still gets the stream normally', !!bSees);
    await a.$eval('#stopBtn', (x) => x.click());
    check('native: "Lucas stopped sharing"', await until(() => native.has(/^\[media\] Lucas stopped sharing/)), native.lines.join('\n'));

    // 6. Suélen shares (native answered her first offer, so it's the DTLS client there), and then
    //    Lucas shares again (a third negotiation on the link where native is the DTLS server)
    await b.$eval('#shareBtn', (x) => x.click());
    check('native: receives Suélen\'s video and audio', await until(() => native.lines.filter((l) => /^\[media\] receiving .* from Suélen/.test(l)).length >= 2), native.lines.join('\n'));
    await b.$eval('#stopBtn', (x) => x.click());
    await a.$eval('#shareBtn', (x) => x.click());
    check('native: receives Lucas\'s second share', await until(() => native.lines.filter((l) => /^\[media\] receiving .* from Lucas/.test(l)).length >= 4), native.lines.join('\n'));
    await a.$eval('#stopBtn', (x) => x.click());
    const errs = native.lines.filter((l) => /failed decryption|could not|\[webrtc\]/i.test(l));
    check('native: no decryption or WebRTC errors', errs.length === 0, errs.join('\n'));

    // 7. the native client leaves
    native.quit();
    await native.exited;
    check('browsers: "Nativo left"', !!(await until(async () => (await sys(a)).some((t) => t.includes('Nativo left')) && (await sys(b)).some((t) => t.includes('Nativo left')))));
    const serverLog = fs.readFileSync('/tmp/telinha-native-server.log', 'utf8');
    check('server never saw names, room label or chat', !/Lucas|Suélen|Nativo|game|oi |cheguei/i.test(serverLog.replace('Telinha on', '')), serverLog);
  } catch (e) {
    check('test crashed', false, e.stack);
  } finally {
    native?.kill();
    await browser.close();
    server.kill();
    const failed = results.filter((ok) => !ok).length;
    console.log(`\n${results.length - failed}/${results.length} passed`);
    process.exit(failed ? 1 : 0);
  }
})();

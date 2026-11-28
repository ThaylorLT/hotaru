// The server restarts in the middle of a room (free hosts do that): connections already made keep
// working, the native app reconnects for newcomers, and two native apps that both reconnect
// replace their old connection with a new one (same person, by hello.cid).
// Run: node test/native-reconnect.js   (after `cargo build --release` in native/)
const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const path = require('path');

const ROOT = path.join(__dirname, '..');
const CHROME = process.env.CHROME || '/usr/bin/google-chrome';
const BIN = process.env.TELINHA_BIN || path.join(ROOT, 'native/target/release/telinha');
const PORT = 3410;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const check = (name, ok, extra = '') => { results.push(ok); console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${ok || !extra ? '' : '  ' + extra}`); };
const until = async (fn, ms = 15000) => { const end = Date.now() + ms; let v; while (Date.now() < end) { if ((v = await fn())) return v; await sleep(200); } return v; };

const startServer = () => spawn('node', ['server.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: 'ignore' });

function startNative(link, name) {
  const proc = spawn(BIN, ['join', link, '--name', name], { stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, TELINHA_FAKE_SCREEN: '1' } });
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
  return { lines, has: (re) => lines.some((l) => re.test(l)), say: (t) => proc.stdin.write(t + '\n'), kill: () => proc.kill() };
}

(async () => {
  let server = startServer();
  await sleep(800);
  const browser = await puppeteer.launch({ executablePath: CHROME, headless: 'new', args: ['--no-sandbox', '--no-proxy-server', '--autoplay-policy=no-user-gesture-required'] });
  const open = async (url, name, room) => {
    const page = await (await browser.createBrowserContext()).newPage();
    await page.goto(url);
    await page.$eval('#nameInput', (e, n) => { e.value = n; }, name);
    if (room) await page.$eval('#roomInput', (e, n) => { e.value = n; }, room);
    await page.$eval('#joinBtn', (b) => b.click());
    await page.waitForSelector('#app', { visible: true });
    return page;
  };
  const nativeFrames = (p) => p.evaluate(() => {
    const v = [...document.querySelectorAll('.tile')].find((t) => t.querySelector('.label')?.textContent === 'Nativo')?.querySelector('video');
    return v && v.videoWidth ? v.getVideoPlaybackQuality().totalVideoFrames : 0;
  });
  const playing = async (p) => { const a = await nativeFrames(p); await sleep(1000); const b = await nativeFrames(p); return b > a; };
  const texts = (p) => p.$$eval('#messages .msg .text', (els) => els.map((e) => e.textContent));
  let n1, n2;
  try {
    const a = await open(`http://localhost:${PORT}/`, 'Lucas', 'reconnect');
    const link = await a.evaluate(() => location.href);
    n1 = startNative(link, 'Nativo');
    n2 = startNative(link, 'Nativo2');
    check('both native apps connect', !!(await until(() => n1.has(/connected to Lucas/) && n1.has(/connected to Nativo2/) && n2.has(/connected to Nativo$/), 25000)));
    n1.say('/share');
    check('browser plays Nativo\'s screen', !!(await until(() => playing(a), 20000)));

    // the server restarts
    server.kill('SIGKILL');
    await sleep(1500);
    server = startServer();
    check('native: notices the server is gone', !!(await until(() => n1.has(/^\[room\] lost the server/), 10000)), n1.lines.join('\n'));
    check('native: reconnects', !!(await until(() => n1.has(/^\[room\] reconnected to the server/), 30000)), n1.lines.join('\n'));
    check('native: did not leave the room', !n1.has(/^\[room\] left/));
    await sleep(3000);
    check('browser (still on the old connection) keeps playing Nativo\'s screen', !!(await until(() => playing(a), 10000)));
    n1.say('still here after the restart');
    check('chat still reaches the browser (directly, no server)', !!(await until(async () => (await texts(a)).includes('still here after the restart'))));

    // the two native apps both reconnected: their new connection replaces the old one
    check('native apps: old connection replaced by a new one (same cid)', !!(await until(() => n1.has(/^\[peer\] Nativo2: reconnected/) && n2.has(/^\[peer\] Nativo: reconnected/), 30000)), n1.lines.concat(n2.lines).join('\n'));
    check('Nativo2 receives the share again on the new connection', !!(await until(() => n2.lines.filter((l) => /^\[media\] receiving video from Nativo$/.test(l)).length >= 2, 20000)), n2.lines.join('\n'));

    // someone new joins after the restart: they reach Nativo through the new server session
    const d = await open(link, 'Dani');
    check('newcomer after the restart plays Nativo\'s screen', !!(await until(() => playing(d), 25000)));

    // the browser on the old connection closes: Nativo drops that connection
    await a.close();
    check('native: notices Lucas (old connection) left', !!(await until(() => n1.has(/^\[peer\] Lucas left/), 45000)), n1.lines.join('\n'));
    const errs = n1.lines.concat(n2.lines).filter((l) => /failed decryption|could not|\[webrtc\]/i.test(l));
    check('no errors', errs.length === 0, errs.join('\n'));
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

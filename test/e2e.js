// End-to-end test: headless Chromes join Telinha through the real server.
// Run: npm test   (set CHROME=/path/to/chrome-or-chromium if not at /usr/bin/google-chrome)
const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');
const CHROME = process.env.CHROME || '/usr/bin/google-chrome';

const PORT = 3200;
const BASE = `http://localhost:${PORT}/`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const check = (name, ok, extra = '') => { results.push([name, ok]); console.log(`${ok ? 'PASS' : 'FAIL'}  ${name} ${extra}`); };

// Fake screen: animated canvas + 440 Hz tone, so we test real media flowing over WebRTC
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

async function openPage(browser, url, name, roomName) {
  const page = await browser.newPage();
  page.on('dialog', async (d) => { console.log(`  [${name} dialog] ${d.message()}`); await d.dismiss(); });
  page.on('pageerror', (e) => console.log(`  [${name} pageerror] ${e.message}`));
  page.on('console', (m) => { if (m.type() === 'error') console.log(`  [${name} console] ${m.text()}`); });
  await page.evaluateOnNewDocument(fakeDisplay);
  await page.goto(url);
  await page.$eval('#nameInput', (e, n) => { e.value = n; }, name);
  if (roomName) await page.type('#roomInput', roomName);
  await page.click('#joinBtn');
  await page.waitForSelector('#room', { visible: true, timeout: 5000 });
  return page;
}

const click = async (p, sel) => { await p.bringToFront(); await p.$eval(sel, (e) => e.click()); };
const members = (p) => p.$$eval('.member', (els) => els.map((e) => `${e.textContent}:${e.className}`));
const tiles = (p) => p.$$eval('.tile', (els) => els.map((t) => {
  const v = t.querySelector('video');
  return { label: t.querySelector('span').textContent, w: v.videoWidth, audio: v.srcObject?.getAudioTracks().length || 0, local: v.muted && !v.controls };
}));

(async () => {
  const log = fs.openSync('/tmp/telinha-server.log', 'w');
  const server = spawn('node', ['server.js'], { cwd: path.join(__dirname, '..'), env: { ...process.env, PORT }, stdio: ['ignore', log, log] });
  await sleep(800);

  const browser = await puppeteer.launch({
    executablePath: CHROME, headless: 'new', protocolTimeout: 20000, timeout: 20000,
    args: ['--no-sandbox', '--no-proxy-server', '--disable-background-networking', '--disable-sync', '--no-first-run', '--disable-gpu', '--disable-component-update', '--disable-features=MediaRouter,OptimizationHints', '--autoplay-policy=no-user-gesture-required', '--use-fake-ui-for-media-stream'],
  });

  try {
    // 1. Lucas creates a room
    const a = await openPage(browser, BASE, 'Lucas', 'Sala dos Amigos');
    const link = await a.evaluate(() => location.href);
    check('room link has secret in fragment', /#sala-dos-amigos\.[A-Za-z0-9_-]{22}$/.test(link), link);
    check('header shows label', (await a.$eval('#roomLabel', (e) => e.textContent)).includes('sala-dos-amigos'));

    // 2. Suélen opens the link
    const b = await openPage(browser, link, 'Suélen');
    await sleep(2500);
    const ma = await members(a), mb = await members(b);
    check('Lucas sees Suélen (name via encrypted hello)', ma.some((m) => m.startsWith('Suélen')), JSON.stringify(ma));
    check('Suélen sees Lucas', mb.some((m) => m.startsWith('Lucas')), JSON.stringify(mb));

    // 3. Lucas shares → Suélen gets video + audio
    await click(a, '#shareBtn');
    await sleep(4000);
    const tb = await tiles(b);
    const remote = tb.find((t) => !t.local);
    check('Suélen receives Lucas stream with video', remote && remote.w > 0, JSON.stringify(tb));
    check('…with audio track', remote && remote.audio === 1);
    check('…labelled with Lucas', remote && remote.label === 'Lucas');
    check('peers connected (green)', (await members(b)).some((m) => m.includes('connected')));

    // 4. Both share at the same time (offer collision / perfect negotiation through the encrypted queue)
    await Promise.all([click(a, '#stopBtn'), click(b, '#shareBtn')]);
    await sleep(500);
    await click(a, '#shareBtn');
    await sleep(4000);
    const ta2 = (await tiles(a)).filter((t) => !t.local), tb2 = (await tiles(b)).filter((t) => !t.local);
    check('simultaneous shares: Lucas sees Suélen', ta2.some((t) => t.label === 'Suélen' && t.w > 0), JSON.stringify(ta2));
    check('simultaneous shares: Suélen sees Lucas', tb2.some((t) => t.label === 'Lucas' && t.w > 0), JSON.stringify(tb2));

    // 5. Stop removes the tile on the other side
    await click(a, '#stopBtn');
    await sleep(1500);
    check('stop removes tile for viewer', !(await tiles(b)).some((t) => t.label === 'Lucas'));

    // 6. Tampered ciphertext is rejected
    const tamper = await b.evaluate(async () => {
      const sealed = await seal({ hello: { name: 'x' } }, '1', '2');
      const bytes = fromB64(sealed); bytes[20] ^= 1;
      try { await unseal(toB64(bytes), '1', '2'); return 'accepted'; } catch { return 'rejected'; }
    });
    check('tampered message rejected', tamper === 'rejected');
    const redirect = await b.evaluate(async () => {
      const sealed = await seal({ hello: { name: 'x' } }, '1', '2');
      try { await unseal(sealed, '1', '3'); return 'accepted'; } catch { return 'rejected'; }
    });
    check('message redirected to another peer rejected', redirect === 'rejected');

    // 7. Wrong secret = different room, sees nobody
    const wrong = link.replace(/.$/, (c) => (c === 'A' ? 'B' : 'A'));
    const c = await openPage(browser, wrong, 'Intruso');
    await sleep(1500);
    check('wrong key lands in an empty room', (await members(c)).length === 0);
    check('real room never sees the intruder', !(await members(a)).some((m) => m.startsWith('Intruso')) && (await members(a)).length === 1);

    // 8. What the server saw
    const serverLog = fs.readFileSync('/tmp/telinha-server.log', 'utf8');
    check('server log has no names or room label', !/Lucas|Suélen|Intruso|sala/i.test(serverLog.replace('Telinha on', '')), '\n' + serverLog.trim());
  } catch (e) {
    check('test crashed', false, e.stack);
  } finally {
    await browser.close();
    server.kill();
    const failed = results.filter(([, ok]) => !ok).length;
    console.log(`\n${results.length - failed}/${results.length} passed`);
    process.exit(failed ? 1 : 0);
  }
})();

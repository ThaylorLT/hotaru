// Website friends: two browsers (separate storage) add each other by code, see each other online,
// and the "Add friend" in the person menu works with the code a room peer told us.
// Run: node test/web-friends.js   (CHROME=/path/to/chrome if not at /usr/bin/google-chrome)
const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const path = require('path');
const CHROME = process.env.CHROME || '/usr/bin/google-chrome';
const PORT = 3610;
const BASE = `http://localhost:${PORT}/`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const until = async (fn, ms = 10000) => { const end = Date.now() + ms; let v; while (Date.now() < end) { if ((v = await fn())) return v; await sleep(200); } return v; };
const results = [];
const check = (name, ok, extra = '') => { results.push(ok); console.log(`${ok ? 'PASS' : 'FAIL'}  ${name} ${extra}`); };

async function open(browser, name, url = BASE) {
  const ctx = await browser.createBrowserContext();
  const page = await ctx.newPage();
  page.on('pageerror', (e) => console.log(`  [${name} pageerror] ${e.message}`));
  page.on('dialog', (d) => d.accept());
  await page.evaluateOnNewDocument((n) => { localStorage.setItem('telinha-name', n); sessionStorage.setItem('hotaru-stay-out', '1'); }, name);
  await page.goto(url);
  await page.waitForFunction(() => friends.connected, { timeout: 10000 });
  return page;
}
const rows = (p) => p.$$eval('#friendList .friend-row', (els) => els.map((e) => `${e.querySelector('b').textContent}|${e.querySelector('small')?.textContent || ''}|${e.className}`));

(async () => {
  const server = spawn('node', ['server.js'], { cwd: path.join(__dirname, '..'), env: { ...process.env, PORT }, stdio: 'ignore' });
  await sleep(700);
  const browser = await puppeteer.launch({ executablePath: CHROME, headless: 'new', args: ['--no-sandbox', '--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream'] });
  try {
    // the code matches the app's and the server's test vector
    const a = await open(browser, 'ana');
    const vec = await a.evaluate(() => friendCode(new Uint8Array(32), new Uint8Array(32).fill(1)));
    check('code test vector', vec === 'LSCZ-KX3Q-SKB6-ZTRL', vec);
    const codeA = await a.evaluate(() => friends.me.code);
    check('settings shows the code', (await a.$eval('#myCode', (e) => e.textContent)) === codeA, codeA);
    const b = await open(browser, 'bia');
    const codeB = await b.evaluate(() => friends.me.code);
    check('codes differ', codeA !== codeB);

    // bad and own codes
    await a.$eval('#addFriendBtn', (x) => x.click());
    await a.$eval('#friendInput', (e) => { e.value = 'nope'; });
    await a.$eval('#friendForm', (f) => f.requestSubmit());
    check('bad code refused', /not a friend code/.test(await a.$eval('#friendError', (e) => e.textContent)));
    await a.$eval('#friendInput', (e, c) => { e.value = c; }, codeA);
    await a.$eval('#friendForm', (f) => f.requestSubmit());
    check('own code refused', /your own/.test(await a.$eval('#friendError', (e) => e.textContent)));

    // ana asks bia (lowercase, with the prefix, no dashes)
    await a.$eval('#friendInput', (e, c) => { e.value = `hotaru-${c.replace(/-/g, '').toLowerCase()}`; }, codeB);
    await a.$eval('#friendForm', (f) => f.requestSubmit());
    check('asked row', (await until(async () => (await rows(a)).find((r) => r.includes('request sent'))))?.startsWith(codeB), JSON.stringify(await rows(a)));
    const ask = await until(async () => (await rows(b)).find((r) => r.includes('wants to be friends')));
    check('bia gets the request', ask?.startsWith('ana'), ask);
    await b.$eval('#friendList .friend-row .yes', (x) => x.click());
    const onA = await until(async () => (await rows(a)).find((r) => r.startsWith('bia|online')));
    const onB = await until(async () => (await rows(b)).find((r) => r.startsWith('ana|online')));
    check('online both ways', !!onA && !!onB, `${onA} / ${onB}`);
    check('saved', (await a.evaluate(() => JSON.parse(localStorage.getItem('hotaru-friends')).length)) === 1);

    // their own room: the same for both, from their keys, and nobody else's
    const roomA = await a.evaluate(() => friendRoom(friends.list[0]));
    const roomB = await b.evaluate(() => friendRoom(friends.list[0]));
    check('a room of their own: the same both ways', roomA === roomB && /^friends\.[A-Za-z0-9_-]{22}$/.test(roomA), `${roomA} / ${roomB}`);

    // a call: Bia declines, then Ana calls again and Bia accepts: both in that room, in voice
    await a.$eval('#friendList .friend-row .call', (x) => x.click());
    check('calling shows on the caller', /Calling bia/.test(await a.$eval('#callText', (e) => e.textContent)));
    await b.waitForFunction(() => !document.getElementById('callBar').hidden && !document.getElementById('callYes').hidden, { timeout: 5000 });
    check('it rings on the friend', /ana is calling/.test(await b.$eval('#callText', (e) => e.textContent)));
    await b.$eval('#callNo', (x) => x.click());
    check('declined: the caller hears', !!(await until(async () => /declined/.test(await a.$eval('#callText', (e) => e.textContent)))));
    await sleep(2700);
    await a.$eval('#friendList .friend-row .call', (x) => x.click());
    await b.waitForFunction(() => !document.getElementById('callYes').hidden && !document.getElementById('callBar').hidden, { timeout: 5000 });
    await Promise.all([a.waitForNavigation(), b.waitForNavigation(), b.$eval('#callYes', (x) => x.click())]);
    const inCall = async (p) => p.evaluate(() => ({ frag: joinedFrag, voice: !!(me.voice.on), title: document.getElementById('roomName').textContent }));
    await a.waitForFunction(() => joined && me.voice.on, { timeout: 15000 });
    await b.waitForFunction(() => joined && me.voice.on, { timeout: 15000 });
    const ca = await inCall(a), cb = await inCall(b);
    check('accepted: both in their room, in voice, named after the other', ca.frag === roomA && cb.frag === roomA && ca.voice && cb.voice && ca.title === 'bia' && cb.title === 'ana', JSON.stringify([ca, cb]));
    check('their room stays out of the rooms list', await a.evaluate(() => !savedRooms().some((r) => r.frag.startsWith('friends.'))));
    await a.waitForFunction(() => friends.connected, { timeout: 10000 });
    await b.waitForFunction(() => friends.connected, { timeout: 10000 });

    // bia leaves: offline for ana
    await b.close();
    check('goes offline', !!(await until(async () => (await rows(a)).find((r) => r.startsWith('bia|offline')))), JSON.stringify(await rows(a)));

    // a third: in a room together, ana adds cai from the person menu
    await a.evaluate(() => leaveVoice()); // (in a call, a new room would open beside it)
    await a.$eval('#addRoomBtn', (x) => x.click());
    await a.$eval('#addInput', (e) => { e.value = 'pals'; });
    await Promise.all([a.waitForNavigation(), a.$eval('#addBtn', (x) => x.click())]);
    await a.waitForFunction(() => joined, { timeout: 15000 });
    const c = await open(browser, 'cai', a.url());
    await c.waitForFunction(() => joined, { timeout: 15000 });
    await a.waitForFunction(() => friends.connected && friends.peerCodes.size > 0, { timeout: 15000 });
    await a.waitForFunction(() => document.querySelector('.member:not(.self)'), { timeout: 15000 });
    await a.evaluate(() => document.querySelector('.member:not(.self)').click());
    await a.waitForFunction(() => !document.getElementById('volPop').hidden, { timeout: 5000 });
    check('menu: Add friend', (await a.$eval('#vpFriend', (e) => !e.hidden && e.textContent)) === 'Add friend');
    await a.$eval('#vpFriend', (e) => e.click());
    check('menu: request sent', (await a.$eval('#vpFriend', (e) => e.textContent)) === 'Friend request sent');
    await c.waitForFunction(() => friends.incoming.length === 1, { timeout: 10000 });
    await c.evaluate(() => { showRooms(true); });
    await c.$eval('#friendList .friend-row .yes', (x) => x.click());
    check('cai befriended', !!(await until(() => a.evaluate(() => friends.list.some((f) => f.name === 'cai')))));
  } catch (e) {
    check('no exception', false, e.stack);
  } finally {
    await browser.close();
    server.kill();
  }
  const failed = results.filter((x) => !x).length;
  console.log(`\n${results.length - failed}/${results.length} passed`);
  process.exit(failed ? 1 : 0);
})();

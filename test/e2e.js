// End-to-end test: headless Chromes join Hotaru through the real server.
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
// poll until fn() is truthy (or timeout) instead of guessing sleep lengths
const until = async (fn, ms = 10000) => { const end = Date.now() + ms; let v; while (Date.now() < end) { if ((v = await fn())) return v; await sleep(200); } return v; };
const dcStates = (p) => p.evaluate(() => [...peers.entries()].map(([id, x]) => `${id}:${x.name}:${x.pc.connectionState}/${x.dc?.readyState}`));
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
  // no start screen: the name is saved beforehand (asked only on a first visit); a link
  // joins its room, and without one the sidebar's + makes a new room
  await page.evaluateOnNewDocument((n) => { localStorage.setItem('telinha-name', n); sessionStorage.setItem('hotaru-stay-out', '1'); }, name);
  await page.goto(url);
  if (!url.includes('#')) {
    await page.$eval('#addRoomBtn', (b) => b.click());
    if (roomName) await page.$eval('#addInput', (e, n) => { e.value = n; }, roomName);
    await Promise.all([page.waitForNavigation(), page.$eval('#addBtn', (b) => b.click())]);
  }
  await page.waitForFunction(() => joined, { timeout: 15000 });
  return page;
}

const click = async (p, sel) => { await p.bringToFront(); await p.$eval(sel, (e) => e.click()); };
const members = (p) => p.$$eval('.member:not(.self)', (els) => els.map((e) => `${e.querySelector('.name').textContent}${e.querySelector('.tag').textContent}:${e.className}`));
const tiles = (p) => p.$$eval('.tile', (els) => els.map((t) => {
  const v = t.querySelector('video');
  return { label: t.querySelector('.label').textContent, w: v.videoWidth, audio: v.srcObject?.getAudioTracks().length || 0, local: t.dataset.peer === 'me' };
}));

(async () => {
  const log = fs.openSync('/tmp/hotaru-server.log', 'w');
  const server = spawn('node', ['server.js'], { cwd: path.join(__dirname, '..'), env: { ...process.env, PORT }, stdio: ['ignore', log, log] });
  await sleep(800);

  const browser = await puppeteer.launch({
    executablePath: CHROME, headless: 'new', protocolTimeout: 20000, timeout: 20000,
    args: ['--no-sandbox', '--no-proxy-server', '--disable-background-networking', '--disable-sync', '--no-first-run', '--disable-gpu', '--disable-component-update', '--disable-features=MediaRouter,OptimizationHints', '--autoplay-policy=no-user-gesture-required', '--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream'],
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
    check('connected before anyone shares', mb.some((m) => m.includes('connected')), JSON.stringify(mb));

    // 3. Screens are for the call: Lucas can share only in voice; Suélen, outside it, only sees
    // that he shares (nothing is sent to her); once she joins voice, his screen comes
    check('screens: sharing needs voice', await a.$eval('#shareBtn', (e) => e.disabled && /Join voice/.test(e.title)));
    await click(a, '#voiceBtn');
    await a.waitForFunction(() => me.voice.on, { timeout: 10000 });
    await click(a, '#shareBtn');
    const outside = await until(() => b.evaluate(() => {
      const note = $('empty').textContent;
      return /Lucas is sharing: join voice to watch/.test(note) && {
        note, tiles: document.querySelectorAll('.tile:not([data-peer="me"])').length,
        icon: !!document.querySelector('#members .member.peer .ic use[href="#i-screen"]'),
      };
    }));
    await sleep(1500);
    const sent = await b.evaluate(() => document.querySelectorAll('.tile:not([data-peer="me"])').length);
    check('screens: outside the call Suélen sees that Lucas shares, gets no screen', outside && outside.icon && sent === 0, JSON.stringify({ outside, sent }));
    await click(b, '#voiceBtn');
    await sleep(4000);
    // 3b. Suélen in the call: she gets video + audio
    const tb = await tiles(b);
    const remote = tb.find((t) => !t.local);
    check('Suélen receives Lucas stream with video', remote && remote.w > 0, JSON.stringify(tb));
    check('…with audio track', remote && remote.audio === 1);
    check('…labelled with Lucas', remote && remote.label === 'Lucas');
    const ui = await b.evaluate(async () => {
      const tile = document.querySelector('.tile:not([data-peer="me"])');
      const v = tile.querySelector('video');
      const mute = tile.querySelector('.controls button');
      const before = tile.sound.muted; mute.click(); await new Promise((r) => setTimeout(r, 50));
      const after = tile.sound.muted; mute.click();
      return { ar: tile.style.getPropertyValue('--ar'), slider: !!tile.querySelector('.controls .vol'),
               nativeControls: v.controls, toggled: before !== after, fsBtn: !!tile.querySelector('.controls button:last-child') };
    });
    check('player: custom controls (mute, volume, fullscreen), no native bar', ui.slider && ui.fsBtn && !ui.nativeControls, JSON.stringify(ui));
    // their sound 0–200%, 100% in the middle, the percentage next to it (click: 100% again)
    const boost = await b.evaluate(async () => {
      document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); // lets Web Audio run
      await audioCtx.resume();
      const tile = document.querySelector('.tile:not([data-peer="me"])');
      const pct = tile.querySelector('.controls .percent'), vol = tile.querySelector('.controls .vol');
      // a click on the wedge where x (0–2) is
      const set = (x) => {
        const r = vol.getBoundingClientRect();
        vol.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerId: 1, clientX: r.left + (r.width * x) / 2, clientY: r.top + r.height - 2 }));
      };
      const start = pct.textContent;
      set(1.3);
      const boosted = { text: pct.textContent, gain: tile.sound.gain.gain.value, elMuted: tile.querySelector('video').muted, osd: tile.querySelector('.osd.on')?.textContent };
      set(1.04);
      const sticky = pct.textContent;
      set(0.5);
      const half = { text: pct.textContent, gain: tile.sound.gain.gain.value };
      pct.click();
      const back = { text: pct.textContent, bar: vol.getAttribute('aria-valuenow'), gain: tile.sound.gain.gain.value };
      return { start, boosted, sticky, half, back };
    });
    check('player: volume like VLC, 0–200% (130% plays 1.3x and shows on the picture, sticks at 100%, 50% is cubic, click the % for 100%)',
      boost.start === '100%' && boost.boosted.text === '130%' && Math.abs(boost.boosted.gain - 1.3) < 1e-6 && boost.boosted.elMuted && boost.boosted.osd === 'Volume 130%'
        && boost.sticky === '100%' && boost.half.text === '50%' && Math.abs(boost.half.gain - 0.125) < 1e-6
        && boost.back.text === '100%' && boost.back.bar === '100' && boost.back.gain === 1, JSON.stringify(boost));
    check('player: mute button toggles audio', ui.toggled);
    check('player: frame uses the real aspect ratio', Math.abs(Number(ui.ar) - 640 / 360) < 0.01, ui.ar);
    // the person menu: hide Lucas's screen (no tile, no sound, paused), then show it again
    const hide = await b.evaluate(async () => {
      [...document.querySelectorAll('#members .member.peer')].find((r) => r.textContent.includes('Lucas')).click();
      const tile = () => document.querySelector('.tile:not([data-peer="me"])');
      const allTab = () => $('tabs').firstChild.textContent;
      const before = allTab();
      $('vpHide').click();
      const hidden = { shown: getComputedStyle(tile()).display !== 'none', tab: allTab(), paused: tile().querySelector('video').paused,
        sound: tile().querySelector('video').srcObject.getAudioTracks().some((t) => t.enabled),
        icon: document.querySelector('#members .member.peer .ic.off use')?.getAttribute('href'), note: $('empty').textContent };
      $('vpHide').click();
      await new Promise((r) => setTimeout(r, 300));
      const back = { shown: getComputedStyle(tile()).display !== 'none', tab: allTab(), playing: !tile().querySelector('video').paused,
        sound: tile().querySelector('video').srcObject.getAudioTracks().some((t) => t.enabled) };
      document.body.click();
      return { before, hidden, back };
    });
    check('person menu: hide their screen: no tile, no sound, the screen icon in red', !hide.hidden.shown && hide.hidden.tab === 'All (0)' && hide.hidden.paused
      && !hide.hidden.sound && hide.hidden.icon === '#i-screen' && hide.hidden.note === "Lucas's screen is hidden. Click their name to show it.", JSON.stringify(hide));
    check('person menu: show it again: tile, picture and sound back', hide.back.shown && hide.back.tab === hide.before && hide.back.playing && hide.back.sound, JSON.stringify(hide));
    // Camera: Lucas turns his on while sharing his screen; Suélen gets it as its own tile next to
    // the screen; off again: only the camera's tile goes
    {
      await a.bringToFront();
      await a.click('#camBtn');
      const cam = await until(() => b.evaluate(() => {
        const t = [...document.querySelectorAll('.tile')].find((x) => x.querySelector('.label')?.textContent === 'Lucas (camera)');
        const v = t?.querySelector('video');
        return v && v.videoWidth > 0 && { size: [v.videoWidth, v.videoHeight], tiles: document.querySelectorAll('.tile').length,
          icon: !!document.querySelector('#members .member.peer .ic use[href="#i-camera"]'), says: chatLog.some((m) => m.sys && m.text === 'Lucas turned their camera on') };
      }), 20000);
      const mine = await a.evaluate(() => ({ button: $('camBtn').title, on: $('camBtn').classList.contains('on'), tile: !!document.querySelector('.tile .label') && [...document.querySelectorAll('.tile .label')].some((l) => l.textContent === 'You (camera)') }));
      await a.click('#camBtn');
      const off = await until(() => b.evaluate(() => {
        const labels = [...document.querySelectorAll('.tile .label')].map((l) => l.textContent);
        return !labels.includes('Lucas (camera)') && { labels };
      }));
      check('camera: Suélen sees Lucas\'s camera as its own tile, with the icon', cam && cam.tiles >= 2 && cam.icon && cam.says, JSON.stringify(cam));
      check('camera: Lucas sees himself, the button says Turn off', mine.tile && mine.button === 'Turn off camera' && mine.on, JSON.stringify(mine));
      check('camera: off again: its tile goes, the screen stays', off && off.labels.includes('Lucas'), JSON.stringify(off));
    }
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

    // 6. Chat
    const say = async (p, text) => { await p.$eval('#chatInput', (e, t) => { e.value = t; }, text); await p.$eval('#chatForm', (f) => f.requestSubmit()); };
    const msgs = (p) => p.$$eval('#messages .msg:not(.sys)', (els) => els.map((e) => ({
      name: e.querySelector('b').textContent, text: e.textContent, links: [...e.querySelectorAll('a')].map((a) => a.href), bold: e.querySelectorAll('b').length })));
    await say(a, 'oi gente <b>x</b> https://example.com/a?b=1');
    await sleep(800);
    const mb1 = await msgs(b);
    check('chat: Suélen gets Lucas message', mb1.length === 1 && mb1[0].name === 'Lucas', JSON.stringify(mb1));
    check('chat: link is clickable', mb1[0]?.links[0] === 'https://example.com/a?b=1');
    check('chat: HTML shown as text, not rendered', mb1[0]?.bold === 1 && mb1[0]?.text.includes('<b>x</b>'));
    await say(b, 'bora');
    await sleep(800);
    const ma1 = await msgs(a);
    check('chat: order preserved on both sides', ma1.map((m) => m.name).join() === 'Lucas,Suélen', JSON.stringify(ma1.map((m) => m.name)));
    await say(b, 'segunda linha');
    await sleep(500);
    const grouping = await a.$$eval('#messages .msg:not(.sys)', (els) => els.map((e) => e.classList.contains('cont')));
    check('chat: same-author run shows the name once', grouping.join() === 'false,false,true', JSON.stringify(grouping));
    const times = await a.evaluate(() => {
      const [first, , cont] = document.querySelectorAll('#messages .msg:not(.sys)');
      const vis = (el) => getComputedStyle(el).visibility !== 'hidden' && getComputedStyle(el).opacity !== '0';
      const rect = (el) => el.getBoundingClientRect().left;
      const prevText = cont.previousElementSibling.querySelector('.text');
      return { firstLead: vis(first.querySelector('.lead')), contLead: vis(cont.querySelector('.lead')),
               title: !!cont.querySelector('.lead').title,
               aligned: Math.abs(rect(cont.querySelector('.text')) - rect(prevText)) < 0.5,
               leftEdge: Math.round(rect(first.querySelector('.lead')) - rect(document.getElementById('messages'))) };
    });
    check('chat: first line shows time, continuation time only on hover', times.firstLead && !times.contLead && times.title, JSON.stringify(times));
    check('chat: continuation text aligned with the line above, rows start at the left edge', times.aligned && times.leftEdge <= 12, JSON.stringify(times));
    check('chat: system message when someone joins', (await a.$$eval('#messages .sys', (els) => els.map((e) => e.textContent))).some((t) => t.includes('Suélen joined')));

    // 7. Late joiner gets history (from both peers, deduplicated)
    await click(a, '#shareBtn'); // Lucas is already sharing when Pedro arrives
    const p3 = await openPage(browser, link, 'Pedro');
    await p3.waitForFunction(() => peers.size >= 2 && [...peers.values()].every((x) => x.dc?.readyState === 'open'), { timeout: 15000 });
    await click(p3, '#voiceBtn'); // into the call, where the screens are
    const late = await until(async () => (await tiles(p3)).find((t) => t.label === 'Lucas' && t.w > 0), 15000);
    check('newcomer joining the call sees a stream that was already running', !!late, late ? '' : JSON.stringify({ tiles: await tiles(p3), p: await dcStates(p3) }));
    await click(a, '#stopBtn');
    await until(async () => (await msgs(p3)).length >= 3);
    const mp = await msgs(p3);
    check('chat: late joiner gets history once', mp.map((m) => m.name).join() === 'Lucas,Suélen,Suélen', JSON.stringify(mp.map((m) => m.name)));
    await say(p3, 'cheguei');
    const ok = await until(async () => (await msgs(a)).length === 4 && (await msgs(b)).length === 4);
    check('chat: late joiner message reaches everyone', ok, ok ? '' : JSON.stringify({ a: await dcStates(a), b: await dcStates(b), p: await dcStates(p3), bmsgs: (await msgs(b)).map((m) => m.name) }));
    await p3.close();
    await sleep(1000);
    check('chat: system message when someone leaves', (await a.$$eval('#messages .sys', (els) => els.map((e) => e.textContent))).some((t) => t.includes('Pedro left')));

    // Files: Lucas shares a file, Suélen downloads it straight from him, byte for byte
    {
      const crypto = require('crypto');
      const dir = fs.mkdtempSync('/tmp/hotaru-files-');
      const src = path.join(dir, 'fotos da viagem.bin');
      const data = crypto.randomBytes(3 * 1024 * 1024 + 123);
      fs.writeFileSync(src, data);
      const saved = path.join(dir, 'saved');
      fs.mkdirSync(saved);
      const cdp = await browser.target().createCDPSession();
      await cdp.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: saved });
      await (await a.$('#filePick')).uploadFile(src);
      const card = await until(() => b.evaluate(() => {
        const c = [...document.querySelectorAll('.filecard')].pop();
        return c && { name: c.querySelector('.fname').textContent, sub: c.querySelector('.fsub').textContent, button: c.querySelector('button')?.textContent };
      }));
      check('files: the offer shows up for Suélen with a Download button', card?.name === 'fotos da viagem.bin' && card.button === 'Download' && card.sub === '3.1 MB', JSON.stringify(card));
      const own = await a.evaluate(() => [...document.querySelectorAll('.filecard .fsub')].pop()?.textContent);
      check('files: Lucas sees it as his own', own?.includes('you shared this'), own);
      await b.evaluate(() => [...document.querySelectorAll('.filecard button')].pop().click());
      await say(b, 'baixando'); // chat goes on during the transfer
      const done = await until(() => fs.existsSync(path.join(saved, 'fotos da viagem.bin')) && !fs.readdirSync(saved).some((f) => f.endsWith('.crdownload'))
        && fs.statSync(path.join(saved, 'fotos da viagem.bin')).size === data.length, 20000);
      check('files: download arrives complete and identical', done && fs.readFileSync(path.join(saved, 'fotos da viagem.bin')).equals(data),
        done ? '' : JSON.stringify({ files: fs.readdirSync(saved), state: await b.evaluate(() => [...fileStates.values()]) }));
      check('files: chat kept working during the transfer', (await msgs(a)).some((m) => m.text?.includes('baixando')));
      const after = await b.evaluate(() => [...document.querySelectorAll('.filecard')].pop().querySelector('.fsub').textContent);
      check('files: card says downloaded', after.includes('downloaded'), after);
      // Pictures: a photo comes with a thumbnail; a small GIF downloads by itself and plays
      {
        const { execFileSync } = require('child_process');
        execFileSync('python3', ['-c', `
from PIL import Image, ImageDraw
im = Image.new('RGB', (1600, 1000), (240, 140, 80)); ImageDraw.Draw(im).ellipse((650, 380, 950, 680), fill=(255, 220, 120)); im.save('${dir}/sunset.png')
frames = [Image.new('RGB', (120, 80), (20, 30, 60 + i * 8)) for i in range(10)]
frames[0].save('${dir}/dance.gif', save_all=True, append_images=frames[1:], duration=80, loop=0)`]);
        await (await a.$('#filePick')).uploadFile(path.join(dir, 'sunset.png'));
        const photo = await until(() => b.evaluate(() => {
          const c = [...document.querySelectorAll('.filecard')].find((x) => x.querySelector('.fname').textContent === 'sunset.png');
          const img = c?.querySelector('img.pic');
          return img && img.complete && img.naturalWidth > 0 && { src: img.src.slice(0, 23), w: img.width, h: img.height, natural: img.naturalWidth };
        }));
        check('pictures: a photo shows as a thumbnail (320x200, from the sender)', photo?.src === 'data:image/jpeg;base64,' && photo.w === 320 && photo.h === 200 && photo.natural <= 320, JSON.stringify(photo));
        await (await a.$('#filePick')).uploadFile(path.join(dir, 'dance.gif'));
        const gif = await until(() => b.evaluate(() => {
          const c = [...document.querySelectorAll('.filecard')].find((x) => x.querySelector('.fname').textContent === 'dance.gif');
          const img = c?.querySelector('img.pic');
          return img && img.src.startsWith('blob:') && { src: img.src.slice(0, 5), button: c.querySelector('button')?.textContent };
        }), 15000);
        check('pictures: a GIF downloads by itself and plays (still offered to download)', gif?.src === 'blob:' && gif.button === 'Download', JSON.stringify(gif));
        const ownGif = await a.evaluate(() => [...document.querySelectorAll('.filecard')].find((x) => x.querySelector('.fname').textContent === 'dance.gif')?.querySelector('img.pic')?.src.slice(0, 5));
        check('pictures: the sender sees their own GIF playing', ownGif === 'blob:', ownGif);
      }
      const rates = await b.evaluate(() => [speedAndEta(0, 5), speedAndEta(2e6, 3e7), speedAndEta(1e6, 3e8), speedAndEta(1e6, 4e9)]);
      check('files: download speed and time left read right', JSON.stringify(rates) === JSON.stringify(['', '2.0 MB/s, 15 s left', '1.0 MB/s, 5 min left', '1.0 MB/s, 1 h 6 min left']), JSON.stringify(rates));
      const refused = await b.evaluate(async () => {
        const m = { id: 'gone-1', ts: Date.now(), name: 'Lucas', text: 'x', file: { name: 'old.txt', size: 5, from: [...peers.values()][0].cid } };
        addChat(m);
        getFile('gone-1');
        await new Promise((r) => setTimeout(r, 1500));
        return fileStates.get('gone-1');
      });
      check('files: a file the sharer no longer has fails with a reason', refused?.kind === 'failed' && /isn't shared anymore/.test(refused.why), JSON.stringify(refused));
      // pasting a picture (a screenshot) and dropping a file on the chat box share them too
      const pastedAndDropped = await a.evaluate(async () => {
        const dt = new DataTransfer();
        dt.items.add(new File([new Uint8Array([137, 80, 78, 71])], 'image.png', { type: 'image/png' }));
        $('chatInput').focus();
        const paste = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
        $('chatInput').dispatchEvent(paste);
        const drop = new DataTransfer();
        drop.items.add(new File(['oi'], 'dropped.txt', { type: 'text/plain' }));
        $('chatInput').dispatchEvent(new DragEvent('drop', { dataTransfer: drop, bubbles: true, cancelable: true }));
        return { pasteHandled: paste.defaultPrevented, chatBox: $('chatInput').value };
      });
      const names = await until(async () => {
        const n = await b.evaluate(() => [...document.querySelectorAll('.filecard .fname')].map((e) => e.textContent));
        return n.some((x) => /^pasted \d\d-\d\d-\d\d\.png$/.test(x)) && n.includes('dropped.txt') ? n : null;
      });
      check('files: a pasted picture and a file dropped on the chat box are shared', !!names && pastedAndDropped.pasteHandled && pastedAndDropped.chatBox === '',
        JSON.stringify({ pastedAndDropped, names: await b.evaluate(() => [...document.querySelectorAll('.filecard .fname')].map((e) => e.textContent)) }));
      const textPaste = await a.evaluate(() => {
        const dt = new DataTransfer();
        dt.setData('text/plain', 'só texto');
        const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
        $('chatInput').dispatchEvent(ev);
        return ev.defaultPrevented;
      });
      check('files: pasting text is left to the chat box', textPaste === false);
      fs.rmSync(dir, { recursive: true, force: true });
    }

    // Voice: Chrome's fake microphone beeps, which is enough to see sound arrive and stop
    // (both out of the call first, as these tests start from there)
    await click(a, '#leaveVoiceBtn');
    await click(b, '#leaveVoiceBtn');
    await sleep(1000);
    {
      const voiceOf = (p) => p.evaluate(() => {
        const peer = [...peers.values()][0];
        return { inVoice: !!peer?.voiceIn, playing: !!peer?.voiceIn && !peer.voiceIn.el.paused, heard: peer ? heardGain(peer) : 0,
          speaking: !!peer?.speaking, state: peer?.voiceState, tiles: [...document.querySelectorAll('.tile .label')].filter((l) => l.textContent === 'Lucas').length,
          icon: document.querySelector('#members .member:not(.self) .tag use[href*="mic"], #members .member:not(.self) .tag use[href*="headphones"]')?.getAttribute('href') };
      });
      // bytes of their voice that reached us so far
      const voiceBytes = (p) => p.evaluate(async () => {
        const peer = [...peers.values()][0];
        if (!peer?.voiceIn) return 0;
        const id = peer.voiceIn.stream.getAudioTracks()[0]?.id;
        let n = 0;
        (await peer.pc.getStats()).forEach((r) => { if (r.type === 'inbound-rtp' && r.kind === 'audio' && r.trackIdentifier === id) n = r.bytesReceived; });
        return n;
      });
      // how loud their voice arrives (before our volume), measured from the stream itself
      const level = (p) => p.evaluate(async () => {
        const v = [...peers.values()][0]?.voiceIn;
        if (!v) return 0;
        const an = audioCtx.createAnalyser();
        an.fftSize = 2048;
        v.src.connect(an);
        const buf = new Float32Array(an.fftSize);
        let peak = 0;
        for (let i = 0; i < 6; i++) {
          await new Promise((r) => setTimeout(r, 50));
          an.getFloatTimeDomainData(buf);
          let sum = 0;
          for (const x of buf) sum += x * x;
          peak = Math.max(peak, Math.sqrt(sum / buf.length));
        }
        v.src.disconnect(an);
        return peak;
      });
      await click(a, '#voiceBtn');
      const heard = await until(async () => { const v = await voiceOf(b); return v.playing && v.state?.on ? v : null; });
      check('voice: Suélen plays Lucas\'s voice, not as a tile', !!heard && heard.tiles === 0, JSON.stringify(await voiceOf(b)));
      check('voice: Suélen\'s list shows Lucas in voice', heard?.icon === '#i-headphones', JSON.stringify(heard));
      check('voice: "Lucas joined voice" in Suélen\'s chat', (await b.$$eval('#messages .sys', (els) => els.map((e) => e.textContent))).some((t) => t.includes('Lucas joined voice')));
      const b1 = await voiceBytes(b); await sleep(1500); const b2 = await voiceBytes(b);
      check('voice: sound keeps arriving', b2 > b1 + 2000, `${b1} → ${b2}`);
      check('voice: Lucas shows as speaking (the beeps)', !!(await until(async () => (await voiceOf(b)).speaking)));
      const loud = await until(async () => (await level(b)) > 0.01);
      check('voice: Suélen hears sound (level above zero)', !!loud);
      // mute with the keyboard shortcut
      await a.bringToFront();
      await a.keyboard.down('Control'); await a.keyboard.down('Shift'); await a.keyboard.press('KeyM'); await a.keyboard.up('Shift'); await a.keyboard.up('Control');
      const muted = await until(async () => { const v = await voiceOf(b); return v.state?.muted ? v : null; });
      check('voice: Ctrl+Shift+M mutes; Suélen sees the muted icon', muted?.icon === '#i-mic-off', JSON.stringify(await voiceOf(b)));
      const silent = await until(async () => (await level(b)) < 0.001 && !(await voiceOf(b)).speaking, 8000);
      check('voice: muted means silence and no speaking ring', !!silent);
      await click(a, '#micBtn');
      check('voice: unmuting brings the sound back', !!(await until(async () => (await level(b)) > 0.01)));
      // both in voice, Suélen deafens: she hears nothing, Lucas sees it
      await click(b, '#voiceBtn');
      check('voice: Lucas plays Suélen\'s voice too', !!(await until(async () => (await voiceOf(a)).playing)));
      await click(b, '#deafBtn');
      check('voice: deafened plays nothing', (await voiceOf(b)).heard === 0, JSON.stringify(await voiceOf(b)));
      check('voice: Lucas sees Suélen deafened', (await until(async () => (await voiceOf(a)).icon === '#i-headphones-off')), JSON.stringify(await voiceOf(a)));
      check('voice: deafened is also muted', (await until(async () => (await level(a)) < 0.001, 8000)));
      await click(b, '#deafBtn');
      check('voice: undeafen plays again', (await voiceOf(b)).heard === 1, JSON.stringify(await voiceOf(b)));
      // no microphone (none plugged in, or not allowed): in voice anyway, listening only, muted
      await click(b, '#leaveVoiceBtn');
      await b.evaluate(() => {
        window.realGUM = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
        navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException('Requested device not found', 'NotFoundError'));
      });
      await click(b, '#voiceBtn');
      const listening = await until(async () => { const v = await voiceOf(a); return v.state?.on ? v : null; });
      check('voice: no microphone still joins voice, muted', listening?.state?.muted === true && await b.evaluate(() => me.voice.on && me.voice.muted), JSON.stringify(listening));
      check('voice: no microphone says so in the chat', (await b.$$eval('#messages .sys', (els) => els.map((e) => e.textContent))).some((t) => t.includes('listening only')));
      check('voice: no microphone still hears Lucas', !!(await until(async () => (await voiceOf(b)).playing && (await level(b)) > 0.01)));
      await click(b, '#micBtn');
      check('voice: no microphone can\'t unmute', await b.evaluate(() => me.voice.muted));
      await click(b, '#leaveVoiceBtn');
      check('voice: leaving drops the no-microphone mute', await b.evaluate(() => !me.voice.on && !me.voice.muted));
      await b.evaluate(() => { navigator.mediaDevices.getUserMedia = window.realGUM; });
      await click(b, '#voiceBtn'); // back in, with a microphone (as the tests below expect)
      check('voice: with a microphone again, back in voice unmuted', !!(await until(async () => (await b.evaluate(() => me.voice.on && !me.voice.muted && !noMic)) && (await voiceOf(b)).playing)));
      // per-person volume: Suélen makes Lucas +100% from the member list; what comes out of the
      // gain node gets about twice as loud
      const outLevel = () => b.evaluate(async () => {
        const v = [...peers.values()][0].voiceIn;
        const an = audioCtx.createAnalyser();
        an.fftSize = 2048;
        v.gain.connect(an);
        const buf = new Float32Array(an.fftSize);
        let peak = 0;
        for (let i = 0; i < 20; i++) {
          await new Promise((r) => setTimeout(r, 50));
          an.getFloatTimeDomainData(buf);
          let sum = 0;
          for (const x of buf) sum += x * x;
          peak = Math.max(peak, Math.sqrt(sum / buf.length));
        }
        v.gain.disconnect(an);
        return { peak, running: audioCtx.state };
      });
      const before = await outLevel();
      check('voice: their voice flows through Web Audio', before.running === 'running' && before.peak > 0.005, JSON.stringify(before));
      await b.evaluate(() => [...document.querySelectorAll('#members .member.peer')].find((r) => r.textContent.includes('Lucas')).click());
      const shown = () => b.evaluate(() => ({ db: $('vpDb').textContent, louder: $('vpLouder').textContent }));
      check('voice volume: clicking someone opens the popup at 0 dB', await b.evaluate(() => !$('volPop').hidden && $('vpDb').textContent === '0 dB' && $('vpLouder').textContent === ''));
      for (let i = 0; i < 5; i++) await click(b, '#vpUp');
      const set = await b.evaluate(() => ({ db: $('vpDb').textContent, louder: $('vpLouder').textContent, saved: JSON.parse(localStorage.getItem('hotaru-voice-db'))['Lucas'],
        heard: heardGain([...peers.values()][0]), tag: document.querySelector('#members .member.peer .gain')?.textContent }));
      check('voice volume: +10 dB (sounds +100%) shown, saved by name, applied, tagged in the list', set.db === '+10 dB' && set.louder === '+100%' && set.saved === 10
        && Math.abs(set.heard - 3.162) < 0.01 && set.tag === '+10 dB', JSON.stringify(set));
      const after = await outLevel();
      check('voice volume: +10 dB plays about 3x the signal', after.peak > before.peak * 2.5, `${before.peak.toFixed(4)} → ${after.peak.toFixed(4)}`);
      for (let i = 0; i < 25; i++) await click(b, '#vpUp');
      const top = await shown();
      check('voice volume: tops out at +20 dB (+300%)', top.db === '+20 dB' && top.louder === '+300%' && (await b.evaluate(() => $('vpUp').disabled)), JSON.stringify(top));
      await click(b, '#vpReset');
      for (let i = 0; i < 21; i++) await click(b, '#vpDown');
      const atMuted = await b.evaluate(() => ({ db: $('vpDb').textContent, louder: $('vpLouder').textContent, heard: heardGain([...peers.values()][0]) }));
      check('voice volume: below -40 dB it mutes (-100%)', atMuted.db === 'Muted' && atMuted.louder === '-100%' && atMuted.heard === 0, JSON.stringify(atMuted));
      await click(b, '#vpUp');
      check('voice volume: up from muted is -40 dB', (await shown()).db === '-40 dB');
      await click(b, '#vpReset');
      check('voice volume: reset is 0 dB and forgets it', await b.evaluate(() => $('vpDb').textContent === '0 dB' && !('Lucas' in JSON.parse(localStorage.getItem('hotaru-voice-db'))) && heardGain([...peers.values()][0]) === 1));
      // mute their voice for us: silent, remembered by name, and back
      const muteFor = await b.evaluate(() => {
        $('vpMute').click();
        const on = { heard: heardGain([...peers.values()][0]), saved: JSON.parse(localStorage.getItem('hotaru-voice-muted')),
          icon: [...document.querySelectorAll('#members .member.peer .ic.off use')].map((u) => u.getAttribute('href')) };
        $('vpMute').click();
        return { on, off: { heard: heardGain([...peers.values()][0]), saved: JSON.parse(localStorage.getItem('hotaru-voice-muted')) } };
      });
      check('person menu: mute their voice for us, remembered, and unmute', muteFor.on.heard === 0 && muteFor.on.saved[0] === 'Lucas' && muteFor.on.icon.includes('#i-speaker-off')
        && muteFor.off.heard === 1 && muteFor.off.saved.length === 0, JSON.stringify(muteFor));
      // an older version's save (percent of the signal) carries over: +100% was +6 dB
      const migrated = await b.evaluate(() => {
        const out = {};
        for (const [name, p] of Object.entries({ X: 100, Y: -100, Z: 0 })) {
          const g = 1 + Math.max(-100, Math.min(200, p)) / 100;
          const db = g <= 0 ? MUTED_DB : clampDb(Math.round((20 * Math.log10(g)) / 2) * 2);
          if (db) out[name] = db;
        }
        return out;
      });
      check('voice volume: older saves convert (+100% was +6 dB, -100% muted)', JSON.stringify(migrated) === '{"X":6,"Y":-100}', JSON.stringify(migrated));
      await b.evaluate(() => document.body.click());
      check('voice volume: clicking elsewhere closes the popup', await b.evaluate(() => $('volPop').hidden));
      // a screen share on top of voice: one tile, voice goes on
      await click(a, '#shareBtn');
      const both = await until(async () => { const v = await voiceOf(b); return v.tiles === 1 && v.playing ? v : null; });
      check('voice: screen share and voice together (one tile, voice still playing)', !!both, JSON.stringify(await voiceOf(b)));
      await click(a, '#stopBtn');
      check('voice: stopping the share keeps voice', !!(await until(async () => { const v = await voiceOf(b); return v.tiles === 0 && v.playing; })));
      // leaving voice
      await click(a, '#leaveVoiceBtn');
      check('voice: Suélen stops playing Lucas after he leaves voice', !!(await until(async () => !(await voiceOf(b)).inVoice)), JSON.stringify(await voiceOf(b)));
      check('voice: "Lucas left voice"', (await b.$$eval('#messages .sys', (els) => els.map((e) => e.textContent))).some((t) => t.includes('Lucas left voice')));
      await click(b, '#leaveVoiceBtn');
    }

    const self = await a.$eval('.member.self .name', (e) => e.textContent);
    check('own name in the member list', self === 'Lucas (you)', self);

    // Emoji: the picker puts one where the cursor is, then closes
    const emo = await a.evaluate(() => {
      const input = $('chatInput');
      input.value = 'oi tudo bem';
      input.setSelectionRange(2, 2);
      $('emojiBtn').click();
      const open = !$('emojiPop').hidden;
      [...$('emojiPop').children].find((b) => b.textContent === '🔥').click();
      const out = { open, value: input.value, closed: $('emojiPop').hidden, count: $('emojiPop').children.length };
      input.value = '';
      return out;
    });
    const codes = await a.evaluate(() => [shortcodes(':smile: oi :fire::fire:'), shortcodes('são 10:30 e :nope: fica'), shortcodes('http://localhost:3600/#abc'), shortcodes(':+1: :THUMBSUP: ::')]);
    check('emoji: shortcodes become emoji (the same as the app)', JSON.stringify(codes) === JSON.stringify(['😄 oi 🔥🔥', 'são 10:30 e :nope: fica', 'http://localhost:3600/#abc', '👍 👍 ::']), JSON.stringify(codes));
    // suggestions while typing ":he": ↓ then Enter takes the second (heart_eyes), Esc closes
    await a.bringToFront(); // typing needs the tab in front
    await a.click('#chatInput');
    await a.type('#chatInput', 'olha :he');
    const sug = await a.evaluate(() => ({ shown: !$('suggestPop').hidden, first: $('suggestPop').firstChild?.textContent, rows: $('suggestPop').children.length }));
    await a.keyboard.press('ArrowDown');
    await a.keyboard.press('Enter');
    const taken = await a.evaluate(() => ({ value: $('chatInput').value, closed: $('suggestPop').hidden }));
    await a.type('#chatInput', ':fir');
    await a.keyboard.press('Escape');
    const escaped = await a.evaluate(() => { const v = { value: $('chatInput').value, closed: $('suggestPop').hidden }; $('chatInput').value = ''; return v; });
    check('emoji: suggestions while typing, ↓ + Enter takes one, Esc closes', sug.shown && sug.first === '❤️:heart:' && sug.rows === 6
      && taken.value === 'olha 😍 ' && taken.closed && escaped.value === 'olha 😍 :fir' && escaped.closed, JSON.stringify({ sug, taken, escaped }));
    check('emoji: the picker puts 🔥 at the cursor and closes', emo.open && emo.value === 'oi🔥 tudo bem' && emo.closed && emo.count === 48, JSON.stringify(emo));

    // Profile pictures: Suélen picks one; Lucas sees it next to her name (list and chat), and
    // the letter on a color again once she takes it away
    {
      const made = await b.evaluate(async () => {
        const c = Object.assign(document.createElement('canvas'), { width: 300, height: 200 });
        const g = c.getContext('2d'); g.fillStyle = '#c33'; g.fillRect(0, 0, 300, 200); g.fillStyle = '#33c'; g.fillRect(100, 50, 100, 100);
        const blob = await new Promise((r) => c.toBlob(r));
        const data = await avatarFrom(blob);
        setMyAvatar(data);
        const img = new Image(); img.src = data; await img.decode();
        return { size: [img.width, img.height], chars: data.length, saved: localStorage.getItem('hotaru-avatar') === data, mine: !!$('myAvatar').style.backgroundImage };
      });
      const seen = await until(() => a.evaluate(() => {
        const row = [...document.querySelectorAll('#members .member.peer')].find((r) => r.textContent.includes('Suélen'));
        const face = row?.querySelector('.avatar');
        return face?.style.backgroundImage.startsWith('url("data:image/jpeg') && { chat: [...document.querySelectorAll('.msg .avatar[data-name="Suélen"]')].every((f) => f.style.backgroundImage.startsWith('url(')) };
      }));
      await b.evaluate(() => setMyAvatar(''));
      const gone = await until(() => a.evaluate(() => {
        const face = [...document.querySelectorAll('#members .member.peer')].find((r) => r.textContent.includes('Suélen'))?.querySelector('.avatar');
        return face && !face.style.backgroundImage && { letter: face.textContent.replace('\u200b', ''), color: face.style.backgroundColor };
      }));
      // the crop dialog: a half red, half blue picture; the square moved to the right: blue
      const cropped = await b.evaluate(async () => {
        const c = Object.assign(document.createElement('canvas'), { width: 400, height: 200 });
        const g = c.getContext('2d'); g.fillStyle = '#f00'; g.fillRect(0, 0, 200, 200); g.fillStyle = '#00f'; g.fillRect(200, 0, 200, 200);
        await openCrop(await new Promise((r) => c.toBlob(r)));
        const shown = !$('cropPop').hidden && [crop.w, crop.h, crop.size];
        crop.x = crop.w - crop.size; drawCrop();
        $('cropUse').click();
        const img = new Image(); img.src = myAvatar; await img.decode();
        const k = Object.assign(document.createElement('canvas'), { width: 96, height: 96 }).getContext('2d');
        k.drawImage(img, 0, 0);
        const [r, , bl] = k.getImageData(48, 48, 1, 1).data;
        return { shown, closed: $('cropPop').hidden, r, b: bl };
      });
      check('avatar: the crop dialog uses the square you put it on', cropped.shown && cropped.shown[0] === 300 && cropped.shown[2] === 150 && cropped.closed && cropped.b > 200 && cropped.r < 60, JSON.stringify(cropped));
      check('avatar: a picked picture becomes a 96 px square JPEG, saved', made.size[0] === 96 && made.size[1] === 96 && made.chars < 40000 && made.saved && made.mine, JSON.stringify(made));
      check('avatar: Lucas sees it in the list and the chat', !!seen, JSON.stringify(seen));
      check('avatar: taken away: her letter on her color', gone && gone.letter === 'S' && gone.color === 'rgb(79, 166, 91)', JSON.stringify(gone));
    }

    // Replies: Suélen answers Lucas's message; Lucas sees the quote above it and can jump to it
    {
      await say(a, 'alguém quer jogar?');
      await until(() => b.evaluate(() => chatLog.some((m) => m.text === 'alguém quer jogar?')));
      const bar = await b.evaluate(() => {
        const el = [...$('messages').children].find((c) => c.textContent.includes('alguém quer jogar?'));
        el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 300 }));
        const menu = !$('msgMenu').hidden;
        $('msgMenu').querySelector('[data-do="reply"]').click();
        if (!menu) return { shown: false, text: 'no menu' };
        return { shown: !$('replyBar').hidden, text: $('replyBar').textContent };
      });
      await say(b, 'eu topo');
      const seen = await until(() => a.evaluate(() => {
        const m = chatLog.find((x) => x.text === 'eu topo');
        const el = m && [...$('messages').children].find((c) => c.dataset.id === m.id);
        return el?.querySelector('.quote') && { reply: m.reply, quote: el.querySelector('.quote').textContent, cont: el.classList.contains('cont') };
      }));
      const jumped = await a.evaluate(async () => {
        const m = chatLog.find((x) => x.text === 'eu topo');
        [...$('messages').children].find((c) => c.dataset.id === m.id).querySelector('.quote').click();
        return [...$('messages').children].find((c) => c.dataset.id === m.reply.id).classList.contains('flash');
      });
      const after = await b.evaluate(() => ({ bar: getComputedStyle($('replyBar')).display === 'none', sent: chatLog.find((x) => x.text === 'eu topo').reply?.name }));
      check('reply: Reply opens the bar with what it answers', bar.shown && bar.text.includes('Lucas') && bar.text.includes('alguém quer jogar?'), JSON.stringify(bar));
      check('reply: Lucas sees the quote above it (its own run)', seen && seen.reply.name === 'Lucas' && seen.reply.text === 'alguém quer jogar?' && seen.quote.includes('Lucas')
        && !seen.cont, JSON.stringify(seen));
      check('reply: the quote jumps to the message it answers; the bar goes once sent', jumped && after.bar && after.sent === 'Lucas', JSON.stringify({ jumped, after }));
    }

    // Typing: Suélen sees "Lucas is typing…" (Lucas's tab is in front, hers isn't); his message
    // clears it, and since she's looking elsewhere it counts as unread with a dot on the icon
    {
      await b.evaluate(() => { typers.clear(); drawTyping(); });
      await a.evaluate(() => { typedAt = 0; });
      await a.type('#chatInput', 'já vai');
      const shown = await until(() => b.evaluate(() => !$('typing').hidden && $('typing').textContent));
      await a.$eval('#chatForm', (f) => f.requestSubmit());
      const gone = await until(() => b.evaluate(() => $('typing').hidden));
      const unreadB = await until(() => b.evaluate(() => unread > 0 && { unread, title: document.title, dotted: icons.every(([l, h]) => l.href !== h) }));
      check('typing: "Lucas is typing..." shows, and goes when his message arrives', shown === 'Lucas is typing...' && gone, JSON.stringify({ shown, gone }));
      check('typing: names for 1, 2, 3 and more people', JSON.stringify(await a.evaluate(() => [typingText(['A']), typingText(['A', 'B']), typingText(['A', 'B', 'C']), typingText(['A', 'B', 'C', 'D'])]))
        === JSON.stringify(['A is typing', 'A and B are typing', 'A, B and C are typing', 'Several people are typing']));
      check('unread: a message while looking elsewhere counts in the title and dots the icon', unreadB && unreadB.title === `(${unreadB.unread}) hotaru` && unreadB.dotted, JSON.stringify(unreadB));
      await b.evaluate(() => { unread = 0; document.title = 'hotaru'; setUnreadDot(false); });
    }

    // Themes: the menu behind the sliders button picks a theme and an accent, both remembered
    const theme = await a.evaluate(() => {
      document.querySelector('#roomLabel .theme-btn').click();
      const open = !$('themePop').hidden;
      $('themePop').querySelector('[data-pick="aero"]').click();
      $('themePop').querySelector('[data-accent="#a07cf2"]').click();
      const css = getComputedStyle(document.documentElement);
      const out = { open, theme: document.documentElement.dataset.theme, saved: localStorage.getItem('telinha-theme'), accent: localStorage.getItem('hotaru-accent'),
        accentVar: css.getPropertyValue('--accent').trim(), onAccent: css.getPropertyValue('--on-accent').trim(),
        sky: getComputedStyle(document.body).backgroundImage.startsWith('linear-gradient'),
        glossy: getComputedStyle($('shareBtn')).backgroundImage.startsWith('linear-gradient') };
      $('themePop').querySelector('[data-accent=""]').click();
      $('themePop').querySelector('[data-pick="dark"]').click();
      out.back = { theme: document.documentElement.dataset.theme, accent: localStorage.getItem('hotaru-accent'), flat: getComputedStyle($('shareBtn')).backgroundImage === 'none' };
      document.body.click();
      out.closed = $('themePop').hidden;
      return out;
    });
    check('themes: Aero and a purple accent, remembered, glossy', theme.open && theme.theme === 'aero' && theme.saved === 'aero' && theme.accent === '#a07cf2'
      && theme.accentVar === '#a07cf2' && theme.onAccent === '#ffffff' && theme.sky && theme.glossy, JSON.stringify(theme));
    const swatches = await a.evaluate(() => { fillThemePop(); return [...$('themePop').querySelectorAll('.sw:not(.custom)')].map((b) => b.dataset.accent); });
    check('themes: no swatch that looks like Dark\'s own yellow', !swatches.includes('#f2b631') && swatches[0] === '' && swatches.length === 8, JSON.stringify(swatches));
    // the last swatch: any color, from the system's color picker
    const custom = await a.evaluate(() => {
      fillThemePop();
      const input = $('themePop').querySelector('.sw.custom input');
      input.value = '#3355aa';
      input.dispatchEvent(new Event('input'));
      input.dispatchEvent(new Event('change'));
      const out = { saved: localStorage.getItem('hotaru-accent'), accentVar: getComputedStyle(document.documentElement).getPropertyValue('--accent').trim(),
        on: $('themePop').querySelector('.sw.custom').classList.contains('on') };
      $('themePop').querySelector('[data-accent=""]').click();
      out.reset = localStorage.getItem('hotaru-accent');
      return out;
    });
    check('themes: any color from the picker, remembered', custom.saved === '#3355aa' && custom.accentVar === '#3355aa' && custom.on && custom.reset === null, JSON.stringify(custom));
    check('themes: back to Dark with its own accent, flat again; the menu closes', theme.back.theme === 'dark' && theme.back.accent === null && theme.back.flat && theme.closed, JSON.stringify(theme));

    // 8. Tampered ciphertext is rejected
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

    // 8b. Saved history: everyone keeps what they saw (in their browser), so the chat survives
    // everyone leaving. Pedro (another browser profile, nothing saved) comes to an empty room; when
    // Lucas comes back, he brings the chat.
    {
      const h1 = await openPage(browser, BASE, 'Lucas', 'guardados');
      const hlink = await h1.evaluate(() => location.href);
      await say(h1, 'isso fica salvo');
      await sleep(2600); // saved within 2 s
      await h1.close();
      const other = await browser.createBrowserContext();
      const p = await openPage(other, hlink, 'Pedro');
      await sleep(1500);
      check('history: nobody here, nothing to see', (await msgs(p)).length === 0, JSON.stringify(await msgs(p)));
      const h2 = await openPage(browser, hlink, 'Lucas');
      check('history: saved on Lucas\'s side, shown again', !!(await until(async () => (await msgs(h2)).some((m) => m.text.includes('isso fica salvo')))));
      check('history: Lucas brings it to Pedro', !!(await until(async () => (await msgs(p)).some((m) => m.text.includes('isso fica salvo')))), JSON.stringify(await msgs(p)));
      await h2.close();
      await other.close();
    }

    // 8c. No start screen: a first visit asks only for a name; the sidebar keeps the rooms we were in
    // (newest first, ours marked), a row goes there, its x leaves and forgets it, and with no room
    // the page says how to get one.
    {
      const ctx = await browser.createBrowserContext();
      const p = await ctx.newPage();
      await p.evaluateOnNewDocument(fakeDisplay);
      await p.goto(BASE);
      check('rooms: a first visit asks for a name', await p.$eval('#join', (e) => getComputedStyle(e).display !== 'none'));
      await p.type('#nameInput', 'Nova');
      await p.click('#joinBtn');
      check('rooms: then home, no room yet, and how to make one (no sidebar)', await p.evaluate(() => !$('home').hidden && !$('noRooms').hidden
        && $('noRooms').textContent.includes('+') && getComputedStyle($('side')).display === 'none'));
      const make = async (label) => {
        await p.$eval('#addRoomBtn', (b) => b.click());
        await p.$eval('#addInput', (e, n) => { e.value = n; }, label);
        await Promise.all([p.waitForNavigation(), p.$eval('#addBtn', (b) => b.click())]);
        await p.waitForFunction(() => joined, { timeout: 15000 });
      };
      await make('primeira');
      await make('segunda');
      check('rooms: the name stays', await p.evaluate(() => myName) === 'Nova');
      await p.$eval('#roomsBtn', (b) => b.click());
      const rows = () => p.$$eval('.room-row', (els) => els.map((e) => `${e.querySelector('.pin') ? '^' : ''}${e.querySelector('span').textContent.split(' · ')[0]}${e.classList.contains('current') ? '*' : ''}`));
      check('rooms: newest first, ours marked', JSON.stringify(await rows()) === '["segunda*","primeira"]', JSON.stringify(await rows()));
      // right-click: pin to the top (pinned rooms stay first, whatever happens elsewhere)
      const menuOn = async (i, what) => {
        await p.$$eval('.room-row', (els, i) => els[i].dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 50, clientY: 80 })), i);
        await p.$eval(`#roomMenu [data-do="${what}"]`, (b) => b.click());
      };
      await menuOn(1, 'pin');
      check('rooms: pinned to the top', JSON.stringify(await rows()) === '["^primeira","segunda*"]', JSON.stringify(await rows()));
      await make('terceira');
      await p.$eval('#roomsBtn', (b) => b.click());
      check('rooms: a new room goes under the pinned ones', JSON.stringify(await rows()) === '["^primeira","terceira*","segunda"]', JSON.stringify(await rows()));
      // the others go by activity: a message in segunda puts it above terceira
      await Promise.all([p.waitForNavigation(), p.$$eval('.room-row', (els) => els[2].click())]);
      await p.waitForFunction(() => joined, { timeout: 15000 });
      await say(p, 'movimento');
      await p.$eval('#roomsBtn', (b) => b.click());
      check('rooms: the unpinned ones by their last message', JSON.stringify(await rows()) === '["^primeira","segunda*","terceira"]', JSON.stringify(await rows()));
      await menuOn(2, 'pin');
      await menuOn(1, 'up');
      check('rooms: a pinned room moves up', JSON.stringify(await rows()) === '["^terceira","^primeira","segunda*"]', JSON.stringify(await rows()));
      await menuOn(0, 'pin');
      check('rooms: unpinned, back by its activity', JSON.stringify(await rows()) === '["^primeira","segunda*","terceira"]', JSON.stringify(await rows()));
      // dragging: terceira (last) up to the top pins it there; dragged back down, it's unpinned
      const dragRow = async (i, dy) => {
        await p.$$eval('.room-row', (els, i) => els[i].scrollIntoView({ block: 'end' }), i);
        const box = await (await p.$$('.room-row'))[i].boundingBox();
        const x = box.x + 40, y = box.y + box.height / 2;
        await p.mouse.move(x, y);
        await p.mouse.down();
        for (let k = 1; k <= 8; k++) await p.mouse.move(x, y + (dy * k) / 8);
        await p.mouse.up();
        await sleep(200);
      };
      await dragRow(2, -64);
      check('rooms: dragged to the top, pinned there', JSON.stringify(await rows()) === '["^terceira","^primeira","segunda*"]', JSON.stringify(await rows()));
      await dragRow(0, 64);
      check('rooms: dragged down past the pinned ones, unpinned again', JSON.stringify(await rows()) === '["^primeira","segunda*","terceira"]', JSON.stringify(await rows()));
      await Promise.all([p.waitForNavigation(), p.$$eval('.room-row', (els) => els[0].click())]);
      await p.waitForFunction(() => joined, { timeout: 15000 });
      check('rooms: a row goes to that room', await p.evaluate(() => roomLabel) === 'primeira');
      await p.$eval('#roomsBtn', (b) => b.click());
      await Promise.all([p.waitForNavigation(), p.$eval('.room-row.current .icon-btn', (b) => b.click())]);
      await sleep(500);
      check('rooms: its x leaves and forgets it', !(await p.evaluate(() => joined)) && JSON.stringify(await rows()) === '["segunda","terceira"]', JSON.stringify(await rows()));
      check('rooms: then home, and the list stays', await p.evaluate(() => !$('home').hidden && document.querySelectorAll('.room-row').length === 2));
      // in a room, home keeps it: the bar on top goes back (no reload)
      await Promise.all([p.waitForNavigation(), p.$$eval('.room-row', (els) => els[0].click())]);
      await p.waitForFunction(() => joined, { timeout: 15000 });
      await p.$eval('#roomsBtn', (b) => b.click());
      const homeInRoom = await p.evaluate(() => ({ home: !$('home').hidden, bar: document.querySelector('.room-row.current')?.textContent, side: getComputedStyle($('side')).display !== 'none',
        chat: getComputedStyle($('chat')).display === 'none', on: $('roomsBtn').classList.contains('on') }));
      await p.$eval('.room-row.current', (b) => b.click());
      const back = await p.evaluate(() => ({ home: $('home').hidden, chat: getComputedStyle($('chat')).display !== 'none', joined }));
      check('rooms: home from a room keeps it (its people stay at the side), its row goes back', homeInRoom.home && /^segunda/.test(homeInRoom.bar) && homeInRoom.side && homeInRoom.chat && homeInRoom.on
        && back.home && back.chat && back.joined, JSON.stringify({ homeInRoom, back }));
      await ctx.close();
    }

    // 8d. Other rooms during a call: the call goes on in its room while Rafa looks at another one (a
    // frame over the page), its sidebar leads back and mutes it; joining voice there ends the first.
    {
      const c1 = await browser.createBrowserContext(), c2 = await browser.createBrowserContext();
      const r = await openPage(c1, BASE, 'Rafa', 'chamada');
      const t = await openPage(c2, await r.evaluate(() => location.href), 'Tati');
      await click(r, '#voiceBtn');
      await click(t, '#voiceBtn');
      await t.waitForFunction(() => me.voice.on, { timeout: 10000 });
      await click(t, '#shareBtn');
      await until(() => r.evaluate(() => document.querySelectorAll('.tile:not([data-peer="me"])').length === 1));
      const outra = await r.evaluate(() => newFragment('outra'));
      await r.evaluate((f) => goTo(f), outra);
      let fr;
      await until(() => (fr = r.frames().find((f) => f.url().includes('embed'))) && fr.evaluate(() => joined).catch(() => false));
      await until(() => fr.evaluate(() => !$('callPanel').hidden));
      const away = await r.evaluate(() => ({ voice: me.voice.on, bg: inBackground, frame: !document.querySelector('.room-frame').classList.contains('off'), hash: location.hash }));
      const panel = await fr.evaluate(() => $('callBack').textContent);
      const tView = await t.evaluate(() => [...peers.values()].map((p) => `${p.name}:${p.pc.connectionState}:${p.voiceState?.on}`));
      check('calls: another room opens beside the call, which goes on (its screens silent)', away.voice && away.bg && away.frame && away.hash === '#' + outra
        && panel === 'In call: chamada · 2' && JSON.stringify(tView) === '["Rafa:connected:true"]', JSON.stringify({ away, panel, tView }));
      await fr.$eval('#micBtn', (b) => b.click());
      const muted = await until(() => t.evaluate(() => [...peers.values()][0]?.voiceState?.muted));
      const micShown = await until(() => fr.evaluate(() => $('micBtn').classList.contains('off')));
      await fr.$eval('#micBtn', (b) => b.click());
      const unmuted = await until(() => t.evaluate(() => [...peers.values()][0]?.voiceState?.muted === false));
      check('calls: mute from the other room reaches the call', muted && micShown && unmuted, JSON.stringify({ muted, micShown, unmuted }));
      // home: the call's room is marked, a click on it goes back
      await fr.$eval('#roomsBtn', (b) => b.click());
      const marked = await r.evaluate(() => [...document.querySelectorAll('.room-row')].filter((e) => e.querySelector('.in-call')).map((e) => e.firstChild.textContent));
      check('calls: home marks the call\'s room', marked.length === 1 && /^chamada/.test(marked[0]), JSON.stringify(marked));
      await r.evaluate(() => [...document.querySelectorAll('.room-row')].find((e) => e.querySelector('.in-call')).click());
      await sleep(500);
      const back = await r.evaluate(() => ({ frames: document.querySelectorAll('.room-frame').length, bg: inBackground, side: getComputedStyle($('side')).display !== 'none',
        tiles: document.querySelectorAll('.tile:not([data-peer="me"])').length, hash: location.hash, sound: [...document.querySelectorAll('.tile:not([data-peer="me"])')].every((e) => e.querySelector('video').srcObject.getAudioTracks().every((a) => a.enabled)) }));
      check('calls: back to the call, the other room left', back.frames === 0 && !back.bg && back.side && back.tiles === 1 && back.sound && back.hash !== '#' + outra, JSON.stringify(back));
      // there again, joining voice ends the call in chamada (and leaves chamada: nothing keeps it)
      await r.evaluate((f) => goTo(f), outra);
      await until(() => (fr = r.frames().find((f) => f.url().includes('embed'))) && fr.evaluate(() => joined).catch(() => false));
      await fr.$eval('#voiceBtn', (b) => b.click());
      const gone = await until(() => r.evaluate(() => selfGone && !me.voice.on && !peers.size));
      const tAlone = await until(() => t.evaluate(() => peers.size === 0));
      const panelOff = await fr.evaluate(() => $('callPanel').hidden && me.voice.on);
      check('calls: joining voice in the other room ends the first call', gone && tAlone && panelOff, JSON.stringify({ gone, tAlone, panelOff }));
      // home from the room in the frame: over it, and back
      await fr.$eval('#roomsBtn', (b) => b.click());
      const home = await r.evaluate(() => ({ home: !$('home').hidden, rows: [...document.querySelectorAll('.room-row')].map((e) => e.className + ':' + e.textContent), frame: document.querySelector('.room-frame').classList.contains('off'), side: getComputedStyle($('side')).display === 'none' }));
      await r.$eval('.room-row.current', (b) => b.click());
      const shown = await r.evaluate(() => !document.querySelector('.room-frame').classList.contains('off') && $('home').hidden);
      check('calls: home over the room in the frame (marked in call), its row goes back', home.home && home.rows.some((x) => /current/.test(x) && /^outra.*in call$/.test(x.split(':')[1])) && home.frame && home.side && shown, JSON.stringify({ home, shown }));
      await c1.close();
      await c2.close();
    }

    // 9. Wrong secret = different room, sees nobody
    const wrong = link.replace(/.$/, (c) => (c === 'A' ? 'B' : 'A'));
    const c = await openPage(browser, wrong, 'Intruso');
    await sleep(1500);
    check('wrong key lands in an empty room', (await members(c)).length === 0);
    check('real room never sees the intruder', !(await members(a)).some((m) => m.startsWith('Intruso')) && (await members(a)).length === 1);

    // 10. What the server saw
    const serverLog = fs.readFileSync('/tmp/hotaru-server.log', 'utf8');
    check('server log has no names, room label or chat', !/Lucas|Suélen|Pedro|Intruso|sala|bora|cheguei/i.test(serverLog.replace('Hotaru on', '')), '\n' + serverLog.trim());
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

// End-to-end: the native Rust client in a room with the real website (headless Chrome):
// chat both ways, receiving browsers' screens, and sharing its own (a test picture, H.264).
// Run: node test/native-e2e.js   (after `cargo build --release` in native/)
// Env: CHROME=/path/to/chrome   HOTARU_BIN=/path/to/hotaru
const puppeteer = require('puppeteer-core');
const { spawn } = require('child_process');
const path = require('path');
const fs = require('fs');

const ROOT = path.join(__dirname, '..');
const CHROME = process.env.CHROME || '/usr/bin/google-chrome';
const BIN = process.env.HOTARU_BIN || path.join(ROOT, 'native/target/release/hotaru');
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
// With HOTARU_TEST_AUDIO=1 (needs PipeWire + pipewire-pulse running), a fake game plays a
// tone once /share has started, from a child of a "window" process; Nativo shares that window.
const AUDIO = !!process.env.HOTARU_TEST_AUDIO;
const FILES = fs.mkdtempSync('/tmp/hotaru-e2e-files-');
const NATIVE_DOWNLOADS = path.join(FILES, 'native-downloads');
const BROWSER_DOWNLOADS = path.join(FILES, 'browser-downloads');
fs.mkdirSync(NATIVE_DOWNLOADS);
fs.mkdirSync(BROWSER_DOWNLOADS);
const GO = `/tmp/hotaru-e2e-game-${process.pid}`;
let gameWindow = null, voiceChat = null;
function startGameWindow() {
  // through PulseAudio, like games under Proton and browsers
  const game = `gst-launch-1.0 -q audiotestsrc is-live=true freq=880 volume=0.5 ! audioconvert ! pulsesink client-name=FakeGame`;
  gameWindow = spawn('sh', ['-c', `while [ ! -e ${GO} ]; do sleep 0.2; done; ${game}`], { stdio: 'ignore' });
  // and a voice chat that must never be heard: not part of that window
  voiceChat = spawn('gst-launch-1.0', ['-q', 'audiotestsrc', 'is-live=true', 'freq=300', 'volume=0.1', '!', 'audioconvert', '!', 'pulsesink', 'client-name=Discord'], { stdio: 'ignore' });
}

function startNative(link, name, extraEnv = {}) {
  // HOTARU_FAKE_SCREEN: /share sends a moving test picture instead of opening the screen picker
  // ('2': every other /share or /switch gets another picture and size, to see a switch happen)
  const env = { ...process.env, HOTARU_FAKE_SCREEN: '2', XDG_DOWNLOAD_DIR: NATIVE_DOWNLOADS, HOTARU_FAKE_MIC: '1', HOTARU_FAKE_CAMERA: '1', HOTARU_SHOW_SPEAKING: '1', HOTARU_FETCH_PREVIEWS: '1' };
  if (AUDIO) env.HOTARU_FAKE_AUDIO_PID = String(gameWindow.pid);
  Object.assign(env, extraEnv);
  const proc = spawn(BIN, ['join', link, '--name', name], { stdio: ['pipe', 'pipe', 'pipe'], env });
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
  const log = fs.openSync('/tmp/hotaru-native-server.log', 'w');
  const server = spawn('node', ['server.js'], { cwd: ROOT, env: { ...process.env, PORT }, stdio: ['ignore', log, log] });
  await sleep(800);
  const browser = await puppeteer.launch({
    executablePath: CHROME, headless: 'new',
    args: ['--no-sandbox', '--no-proxy-server', '--disable-background-networking', '--disable-sync', '--no-first-run',
      '--disable-component-update', '--autoplay-policy=no-user-gesture-required', '--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream'],
  });
  const open = async (url, name, room) => {
    const ctx = await browser.createBrowserContext();
    const page = await ctx.newPage();
    page.on('pageerror', (e) => console.log(`  [${name} pageerror] ${e.message}`));
    page.on('console', (m) => { if (m.type() === 'error') console.log(`  [${name} console.error] ${m.text()}`); });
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
    return page;
  };
  const members = (p) => p.$$eval('.member:not(.self)', (els) => els.map((e) => `${e.querySelector('.name').textContent}:${e.className}`));
  const msgs = (p) => p.$$eval('#messages .msg:not(.sys)', (els) => els.map((e) => `${e.querySelector('.who b').textContent}: ${e.querySelector('.text').textContent}`));
  const sys = (p) => p.$$eval('#messages .sys', (els) => els.map((e) => e.textContent));
  // Nativo's tile in a browser: size and decoded frame count (null while there's no picture)
  const nativeVideo = (p) => p.evaluate(() => {
    const tile = [...document.querySelectorAll('.tile')].find((t) => t.querySelector('.label')?.textContent === 'Nativo');
    const v = tile?.querySelector('video');
    return v && v.videoWidth ? { w: v.videoWidth, h: v.videoHeight, frames: v.getVideoPlaybackQuality().totalVideoFrames } : null;
  });
  // what the browser receives from Nativo (for failure messages): inbound RTP per kind
  const inbound = (p) => p.evaluate(async () => {
    const out = [];
    for (const peer of peers.values()) {
      if (peer.name !== 'Nativo') continue;
      (await peer.pc.getStats()).forEach((r) => {
        if (r.type === 'inbound-rtp') out.push(`${r.kind}: ${r.packetsReceived} packets, ${r.bytesReceived} bytes, decoded ${r.framesDecoded ?? '-'}`);
      });
    }
    return out.join('; ') || 'no stats';
  });
  // average size of Nativo's audio packets over 2 s: a few bytes is silence, real sound is ~100+
  const audioBytesPerPacket = async (p) => {
    const read = () => p.evaluate(async () => {
      let packets = 0, bytes = 0;
      for (const peer of peers.values()) {
        if (peer.name !== 'Nativo') continue;
        // the screen's sound only (not its voice: it's in the call too)
        const voice = peer.voiceIn?.stream.getAudioTracks()[0]?.id;
        (await peer.pc.getStats()).forEach((r) => {
          if (r.type === 'inbound-rtp' && r.kind === 'audio' && r.trackIdentifier !== voice) { packets += r.packetsReceived; bytes += r.bytesReceived; }
        });
      }
      return { packets, bytes };
    });
    const x = await read();
    await sleep(2000);
    const y = await read();
    return y.packets > x.packets ? Math.round((y.bytes - x.bytes) / (y.packets - x.packets)) : 0;
  };
  // playing = there's a picture and frames keep getting decoded
  const playing = async (p) => {
    const before = await nativeVideo(p);
    await sleep(1000);
    const after = await nativeVideo(p);
    return before && after && after.frames > before.frames ? after : null;
  };
  const say = async (p, t) => { await p.$eval('#chatInput', (e, v) => { e.value = v; }, t); await p.$eval('#chatForm', (f) => f.requestSubmit()); };
  let native;

  try {
    // 1. Lucas (browser) creates the room and says something before the native client arrives
    const a = await open(BASE, 'Lucas', 'Game Night');
    const link = await a.evaluate(() => location.href);
    await say(a, 'before native');

    // 2. the native client joins with the same link
    if (AUDIO) startGameWindow();
    native = startNative(link, 'Nativo');
    check('native: joins the room (same room id as the browser)', await until(() => native.has(/^\[room\] joined "game-night" as Nativo/)), native.lines.join('\n'));
    check('native: learns Lucas\'s name from his encrypted hello', await until(() => native.has(/^\[peer\] Lucas is here/)), native.lines.join('\n'));
    check('native: WebRTC connection to the browser', await until(() => native.has(/^\[peer\] connected to Lucas/)), native.lines.join('\n'));
    check('browser: sees Nativo connected (green)', !!(await until(async () => (await members(a)).find((m) => m.startsWith('Nativo') && m.includes('connected')))), JSON.stringify(await members(a)));
    check('browser: system message "Nativo joined"', !!(await until(async () => (await sys(a)).some((t) => t.includes('Nativo joined')))));
    // everyone into the call as they arrive: screens and cameras are for the people in it
    await a.bringToFront();
    await a.$eval('#voiceBtn', (e) => e.click());
    native.say('/voice');
    check('native: /voice joins voice', await until(() => native.has(/^\[voice\] you: in voice$/)), native.lines.slice(-8).join('\n'));
    check('native: sees Lucas in the call', await until(() => native.has(/^\[voice\] Lucas: in voice$/)), native.lines.filter((l) => l.startsWith('[voice]')).join('\n'));
    check('native: receives chat history on join', await until(() => native.has(/^\[chat\] \d\d:\d\d Lucas: before native$/)), native.lines.join('\n'));

    // 3. chat both ways
    await say(a, 'oi nativo, tudo bem? ✓');
    check('native: receives a live message (UTF-8 intact)', await until(() => native.has(/^\[chat\] \d\d:\d\d Lucas: oi nativo, tudo bem\? ✓$/)), native.lines.join('\n'));
    native.say('oi browser, aqui é o Rust');
    check('browser: receives the native message', !!(await until(async () => (await msgs(a)).includes('Nativo: oi browser, aqui é o Rust'))), JSON.stringify(await msgs(a)));
    // profile pictures, both ways
    const jpeg = await a.evaluate(async () => {
      const c = Object.assign(document.createElement('canvas'), { width: 120, height: 120 });
      const g = c.getContext('2d'); g.fillStyle = '#2a7'; g.fillRect(0, 0, 120, 120);
      const data = await avatarFrom(await new Promise((r) => c.toBlob(r)));
      setMyAvatar(data);
      return data;
    });
    check('native: gets Lucas\'s picture', await until(() => native.has(new RegExp(`^\\[peer\\] Lucas's picture: ${jpeg.length} bytes$`))), native.lines.join('\n'));
    native.say(`/avatar ${jpeg}`);
    check('browser: shows Nativo\'s picture', !!(await until(() => a.evaluate(() => [...document.querySelectorAll('#members .member.peer')]
      .find((r) => r.textContent.includes('Nativo'))?.querySelector('.avatar').style.backgroundImage.startsWith('url("data:image/jpeg')))));
    await a.evaluate(() => setMyAvatar(''));
    check('native: Lucas took his picture away', await until(() => native.has(/^\[peer\] Lucas's picture: 0 bytes$/)), native.lines.join('\n'));

    // cameras, both ways
    await a.click('#camBtn');
    check('native: receives Lucas\'s camera', await until(() => native.has(/^\[media\] receiving camera from Lucas$/), 15000), native.lines.join('\n'));
    await a.click('#camBtn');
    check('native: Lucas turned it off', await until(() => native.has(/^\[media\] Lucas turned their camera off$/)), native.lines.join('\n'));
    // let Lucas's renegotiation (his camera going) finish first: webrtcbin pairs an offer's new
    // m-line with a transceiver of ours that isn't negotiated yet (upstream behavior), so both
    // sides adding video at the same moment can cross wires
    await until(() => a.evaluate(() => [...peers.values()].every((p) => p.pc.signalingState === 'stable' && !p.makingOffer)));
    await sleep(1500);
    native.say('/camera');
    const nativeCam = await until(() => a.evaluate(() => {
      const t = [...document.querySelectorAll('.tile')].find((x) => x.querySelector('.label')?.textContent === 'Nativo (camera)');
      const v = t?.querySelector('video');
      return v && v.videoWidth > 0 && [v.videoWidth, v.videoHeight];
    }), 20000);
    check('browser: plays Nativo\'s camera (720p)', nativeCam && nativeCam[0] === 1280 && nativeCam[1] === 720, JSON.stringify(nativeCam));
    native.say('/camera off');
    check('browser: Nativo\'s camera tile goes', !!(await until(() => a.evaluate(() => ![...document.querySelectorAll('.tile .label')].some((l) => l.textContent === 'Nativo (camera)')))));

    // replies, both ways
    await a.evaluate(() => {
      const m = chatLog.find((x) => x.name === 'Nativo');
      replyTo(m);
      $('chatInput').value = 'respondendo';
      $('chatForm').requestSubmit();
    });
    check('native: sees a reply with its quote', await until(() => native.has(/^\[chat\] \d\d:\d\d Lucas ↪ Nativo "oi browser, aqui é o Rust": respondendo$/)), native.lines.join('\n'));
    native.say('/reply de volta');
    const back = await until(() => a.evaluate(() => chatLog.find((x) => x.text === 'de volta')?.reply));
    check('browser: the app\'s reply quotes Lucas', back && back.name === 'Lucas' && back.text === 'respondendo', JSON.stringify(back));

    // typing, both ways
    await a.evaluate(() => { typedAt = 0; $('chatInput').value = 'x'; $('chatInput').dispatchEvent(new Event('input')); $('chatInput').value = ''; });
    check('native: hears that Lucas is typing', await until(() => native.has(/^\[chat\] Lucas is typing$/)), native.lines.join('\n'));
    native.say('/typing');
    check('browser: "Nativo is typing..."', (await until(() => a.evaluate(() => !$('typing').hidden && $('typing').textContent))) === 'Nativo is typing...');

    // 4. Suélen joins after the native client: she starts the connection, native answers
    const b = await open(link, 'Suélen');
    check('native: "Suélen joined"', await until(() => native.has(/^\[peer\] Suélen joined/)), native.lines.join('\n'));
    check('native: connected to Suélen (native answering side)', await until(() => native.has(/^\[peer\] connected to Suélen/)), native.lines.join('\n'));
    await b.$eval('#voiceBtn', (e) => e.click());
    await until(() => native.has(/^\[voice\] Suélen: in voice$/));
    const histB = await until(async () => { const m = await msgs(b); return m.length >= 5 && m; });
    check('browser B: history from both peers, no duplicates', JSON.stringify(histB) === JSON.stringify(['Lucas: before native', 'Lucas: oi nativo, tudo bem? ✓', 'Nativo: oi browser, aqui é o Rust', 'Lucas: respondendo', 'Nativo: de volta']), JSON.stringify(await msgs(b)));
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

    // 7. the native client shares its screen (a test picture): both browsers play it
    native.say('/share');
    check('native: "sharing your screen"', await until(() => native.has(/^\[media\] sharing your screen/)), native.lines.join('\n'));
    for (const [p, who] of [[a, 'Lucas'], [b, 'Suélen']]) {
      const v = await until(() => playing(p), 20000);
      check(`browser ${who}: plays Nativo's screen${v ? ` (${v.w}x${v.h})` : ''}`, !!v, `${JSON.stringify(await nativeVideo(p))} ${await inbound(p)} tiles: ${JSON.stringify(await p.evaluate(() => [...document.querySelectorAll('.tile')].map((t) => [t.dataset.key, t.querySelector('.label')?.textContent, t.className])))}`);
    }
    // picture and sound in one tile: its mute button and slider control what you hear
    const nativeTiles = (p) => p.evaluate(() => [...document.querySelectorAll('.tile')]
      .filter((t) => t.querySelector('.label')?.textContent === 'Nativo')
      .map((t) => { const s = t.querySelector('video')?.srcObject; return { video: s?.getVideoTracks().length ?? 0, audio: s?.getAudioTracks().length ?? 0 }; }));
    const oneTile = await until(async () => { const t = await nativeTiles(a); return t.length === 1 && t[0].video === 1 && t[0].audio === 1 ? t : null; });
    check('browser Lucas: Nativo\'s picture and sound in one tile (so mute works)', !!oneTile, JSON.stringify(await nativeTiles(a)));
    // the mute button silences their sound at the track too (Firefox ignores the element's mute for late tracks)
    const nativeTile = (p) => p.evaluateHandle(() => [...document.querySelectorAll('.tile')].find((t) => t.querySelector('.label')?.textContent === 'Nativo'));
    const audioEnabled = async (p) => (await nativeTile(p)).evaluate((t) => t.querySelector('video').srcObject.getAudioTracks().map((x) => x.enabled));
    await (await nativeTile(a)).evaluate((t) => t.querySelector('.controls button').click());
    const mutedTracks = await audioEnabled(a);
    await (await nativeTile(a)).evaluate((t) => t.querySelector('.controls button').click());
    const unmutedTracks = await audioEnabled(a);
    check('browser Lucas: mute switches Nativo\'s sound off, unmute back on', JSON.stringify(mutedTracks) === '[false]' && JSON.stringify(unmutedTracks) === '[true]', `${JSON.stringify(mutedTracks)} ${JSON.stringify(unmutedTracks)}`);
    check('browsers: system message "Nativo started sharing"', !!(await until(async () => (await sys(a)).some((t) => t.includes('Nativo started sharing')))));
    const silent = await audioBytesPerPacket(a);
    check(`browser Lucas: receives Nativo's audio track (silent: ${silent} bytes/packet)`, silent > 0 && silent < 30);
    if (AUDIO) {
      // the shared window's game starts after the share: Nativo picks it up, and not Discord
      check('native: audio follows the shared window', await until(() => native.has(/^\[media\] audio: the window you picked/)), native.lines.join('\n'));
      fs.writeFileSync(GO, '');
      check('native: "sending audio from: FakeGame" (started after the share)', await until(() => native.has(/^\[media\] sending audio from: FakeGame$/)), native.lines.join('\n'));
      const loud = await until(async () => { const n = await audioBytesPerPacket(a); return n > 60 && n; }, 15000);
      check(`browser Lucas: hears the game (${loud} bytes/packet)`, !!loud);
      check('native: never captured Discord', !native.has(/sending audio from: .*Discord/));
      // the game quits: back to silence
      spawn('pkill', ['-P', String(gameWindow.pid)]); // the game is the window process's child
      check('native: notices the game stopped', await until(() => native.has(/^\[media\] audio: nothing playing there right now/) && native.lines.findLastIndex((l) => /nothing playing/.test(l)) > native.lines.findLastIndex((l) => /sending audio from: FakeGame/.test(l))), native.lines.join('\n'));
    }

    // 8. someone joins while native shares: native answers her first offer, then sends its screen
    const c = await open(link, 'Kailan');
    await c.waitForFunction(() => [...peers.values()].some((x) => x.name === 'Nativo' && x.dc?.readyState === 'open'), { timeout: 15000 });
    await c.$eval('#voiceBtn', (e) => e.click()); // into the call, where the screens are
    check('browser Kailan (joined mid-share): plays Nativo\'s screen', !!(await until(() => playing(c), 20000)), JSON.stringify(await nativeVideo(c)));

    // 9. Lucas shares too: screens go both ways on the same connection
    await a.$eval('#shareBtn', (x) => x.click());
    check('native: receives Lucas while sharing', await until(() => native.lines.filter((l) => /^\[media\] receiving .* from Lucas/.test(l)).length >= 6), native.lines.join('\n'));
    check('browser Lucas: still plays Nativo while sharing', !!(await until(() => playing(a))));
    await a.$eval('#stopBtn', (x) => x.click());

    // 10. /stop takes the tile away everywhere; /share brings it back
    native.say('/stop');
    const gone = await until(async () => !(await nativeVideo(a)) && !(await nativeVideo(b)) && !(await nativeVideo(c)));
    check('browsers: Nativo\'s tile gone after /stop', !!gone);
    native.say('/share');
    check('browsers: shares again after /stop', !!(await until(() => playing(a), 20000)) && !!(await until(() => playing(c), 20000)));

    // 11. /switch: something else (another picture, another size) on the same connections
    const startedBefore = (await sys(a)).filter((t) => t.includes('Nativo started sharing')).length;
    const before = await nativeVideo(a);
    native.say('/switch');
    check('native: "now sharing" after /switch', await until(() => native.has(/^\[media\] now sharing: /)), native.lines.join('\n'));
    for (const [who, p] of [['Lucas', a], ['Kailan', c]]) {
      const after = await until(async () => {
        const v = await nativeVideo(p);
        return v && v.w !== before?.w ? v : null;
      }, 20000);
      check(`browser ${who}: picture switched without stopping (${before?.w}x${before?.h} → ${after?.w}x${after?.h})`, !!after, JSON.stringify(await nativeVideo(p)));
      const moving = after && (await until(async () => ((await nativeVideo(p))?.frames ?? 0) > after.frames + 10));
      check(`browser ${who}: keeps playing after the switch`, !!moving);
    }
    const startedAfter = (await sys(a)).filter((t) => t.includes('Nativo started sharing')).length;
    check('browsers: a switch is no new "started sharing"', startedAfter === startedBefore, `${startedBefore} → ${startedAfter}`);
    // the stream settings (settings menu; /set in the terminal): smaller and fewer frames, from the next switch
    native.say('/set height 360');
    native.say('/set fps 30');
    native.say('/switch');
    check('native: shares at the chosen size and frame rate', await until(() => native.has(/^\[media\] now sharing: .*640×360, up to 30 fps/)), native.lines.filter((l) => l.startsWith('[media]')).join('\n'));
    const small = await until(async () => { const v = await nativeVideo(a); return v && v.h === 360 ? v : null; }, 20000);
    check('browser: gets the smaller picture (640x360)', !!small, JSON.stringify(await nativeVideo(a)));
    native.say('/set height 0');
    native.say('/set fps 60');
    // someone leaves while native shares: the others keep playing
    await c.close();
    check('native: "Kailan left" while sharing', await until(() => native.has(/^\[peer\] Kailan left/)), native.lines.join('\n'));
    check('browser Lucas: still plays after Kailan left', !!(await until(() => playing(a))));
    const errs2 = native.lines.filter((l) => !l.startsWith('[debug]') && /failed decryption|could not|\[webrtc\]/i.test(l));
    check('native: no errors while sharing', errs2.length === 0, errs2.join('\n'));

    // voice between the app and a browser (fake microphones: the app a steady tone, Chrome beeps),
    // while the app shares its screen
    {
      const nativeVoice = (p) => p.evaluate(async () => {
        const peer = [...peers.values()].find((x) => x.name === 'Nativo');
        const id = peer?.voiceIn?.stream.getAudioTracks()[0]?.id;
        let level = 0, bytes = 0;
        if (id) (await peer.pc.getStats()).forEach((r) => { if (r.type === 'inbound-rtp' && r.kind === 'audio' && r.trackIdentifier === id) bytes = r.bytesReceived; });
        // how loud it arrives (before our volume), from the stream itself
        const vin = peer?.voiceIn; // it may be swapped while we listen
        if (vin && audioCtx.state === 'running') {
          const an = audioCtx.createAnalyser();
          an.fftSize = 2048;
          vin.src.connect(an);
          const buf = new Float32Array(an.fftSize);
          for (let i = 0; i < 6; i++) {
            await new Promise((r) => setTimeout(r, 50));
            an.getFloatTimeDomainData(buf);
            let sum = 0;
            for (const x of buf) sum += x * x;
            level = Math.max(level, Math.sqrt(sum / buf.length));
          }
          try { vin.src.disconnect(an); } catch {} // already detached when they left voice
        }
        return { playing: !!peer?.voiceIn && !peer.voiceIn.el.paused, state: peer?.voiceState, speaking: !!peer?.speaking, level, bytes,
          tiles: [...document.querySelectorAll('.tile .label')].filter((l) => l.textContent === 'Nativo').length };
      });
      // (everyone is in the call since they arrived)
      const heard = await until(async () => { const v = await nativeVoice(a); return v.playing && v.level > 0.01 ? v : null; });
      check('browser: plays the app\'s voice, with sound', !!heard, JSON.stringify(await nativeVoice(a)));
      check('browser: the app\'s voice is no extra tile (just its screen)', heard?.tiles === 1, JSON.stringify(heard));
      check('browser: shows the app in voice, speaking', !!(await until(async () => { const v = await nativeVoice(a); return v.state?.on && v.speaking; })));
      check('native: hears Lucas\'s voice', await until(() => native.has(/^\[voice\] hearing Lucas$/)), native.lines.slice(-8).join('\n'));
      check('native: sees Lucas in voice', await until(() => native.has(/^\[voice\] Lucas: in voice$/)));
      check('native: Lucas is speaking (measured from his sound)', await until(() => native.has(/^\[voice\] \S+ speaking$/) && native.lines.some((l) => /^\[voice\] \d+-\d+ speaking$/.test(l))), native.lines.filter((l) => l.startsWith('[voice]')).join('\n'));
      native.say('/mute');
      check('browser: sees the app muted', !!(await until(async () => (await nativeVoice(a)).state?.muted)));
      check('browser: the app\'s muted voice is silent', !!(await until(async () => (await nativeVoice(a)).level < 0.001, 8000)), JSON.stringify(await nativeVoice(a)));
      native.say('/unmute');
      check('browser: unmuted, sound again', !!(await until(async () => { const v = await nativeVoice(a); return !v.state?.muted && v.level > 0.01; })), JSON.stringify(await nativeVoice(a)) + '\n' + native.lines.filter((l) => l.startsWith('[voice]')).join('\n'));
      // another microphone (here: the same fake one, noise suppression off): switched while in voice
      native.say('/set noise off');
      check('native: switches the microphone while in voice', await until(() => native.has(/^\[voice\] microphone switched$/)), native.lines.filter((l) => l.startsWith('[voice]')).join('\n'));
      const bytesBefore = (await nativeVoice(a)).bytes;
      check('browser: still hears the app after the switch', !!(await until(async () => { const v = await nativeVoice(a); return v.level > 0.01 && v.bytes > bytesBefore + 2000; })), JSON.stringify(await nativeVoice(a)));
      // our own volume (settings menu): right away, without switching anything
      native.say('/set volume 0');
      check('browser: hears nothing at mic volume 0%', !!(await until(async () => (await nativeVoice(a)).level < 0.002)), JSON.stringify(await nativeVoice(a)));
      native.say('/set volume 100');
      check('browser: hears the app again at 100%', !!(await until(async () => (await nativeVoice(a)).level > 0.01)), JSON.stringify(await nativeVoice(a)));
      // mic sensitivity: louder than the steady tone, nothing goes out; just above silence, it does
      native.say('/set sensitivity 100');
      check('browser: hears nothing under the mic sensitivity', !!(await until(async () => (await nativeVoice(a)).level < 0.002)), JSON.stringify(await nativeVoice(a)));
      native.say('/set sensitivity 1');
      check('browser: hears the app above the mic sensitivity', !!(await until(async () => (await nativeVoice(a)).level > 0.01)), JSON.stringify(await nativeVoice(a)));
      native.say('/set sensitivity 0');
      // push-to-talk: silent until the key is held
      native.say('/set ptt on');
      check('browser: push-to-talk, key up: nothing', !!(await until(async () => (await nativeVoice(a)).level < 0.002)), JSON.stringify(await nativeVoice(a)));
      native.say('/talk');
      check('browser: push-to-talk, key held: sound', !!(await until(async () => (await nativeVoice(a)).level > 0.01)), JSON.stringify(await nativeVoice(a)));
      native.say('/talk off');
      check('browser: push-to-talk, let go: nothing again', !!(await until(async () => (await nativeVoice(a)).level < 0.002)), JSON.stringify(await nativeVoice(a)));
      native.say('/set ptt off');
      check('browser: voice activity again: sound', !!(await until(async () => (await nativeVoice(a)).level > 0.01)), JSON.stringify(await nativeVoice(a)));
      // no microphone: the app still joins voice, listening only, muted (and can't unmute)
      {
        const mute = startNative(link, 'SemMic', { HOTARU_NO_MIC: '1' });
        await until(() => mute.has(/connected to Lucas/));
        mute.say('/voice');
        const seen = () => a.evaluate(() => [...peers.values()].find((x) => x.name === 'SemMic')?.voiceState);
        check('native, no microphone: in voice anyway, muted', !!(await until(async () => (await seen())?.on && (await seen())?.muted)), JSON.stringify(await seen()));
        check('native, no microphone: says it listens only', !!(await until(() => mute.has(/listening only/))), mute.lines.filter((l) => l.startsWith('[voice]')).join('\n'));
        check('native, no microphone: still hears the others', !!(await until(() => mute.has(/hearing Lucas/))));
        mute.say('/unmute');
        await sleep(800);
        check('native, no microphone: can\'t unmute', (await seen())?.muted === true && mute.has(/no microphone: plug one in/));
        mute.quit();
        await mute.exited;
      }
      check('native: a volume change is no microphone switch', native.lines.filter((l) => l === '[voice] microphone switched').length === 1, native.lines.filter((l) => l.startsWith('[voice]')).join('\n'));
      native.say('/deaf');
      check('browser: sees the app deafened', !!(await until(async () => (await nativeVoice(a)).state?.deaf)));
      native.say('/undeaf');
      await a.$eval('#micBtn', (e) => e.click());
      check('native: sees Lucas muted', await until(() => native.has(/^\[voice\] Lucas: in voice, muted$/)));
      await a.$eval('#leaveVoiceBtn', (e) => e.click());
      check('native: sees Lucas leave voice', await until(() => native.has(/^\[voice\] Lucas: not in voice$/)));
      native.say('/leavevoice');
      check('browser: stops playing the app\'s voice after it leaves', !!(await until(async () => !(await nativeVoice(a)).playing)), JSON.stringify(await nativeVoice(a)));
      check('browser: "Nativo left voice"', !!(await until(async () => (await sys(a)).some((t) => t.includes('Nativo left voice')), 5000)), JSON.stringify((await sys(a)).slice(-6)) + JSON.stringify(await nativeVoice(a)));
      // its screen was part of the call: Suélen (still in it) loses it
      check('native: leaving voice ends its share', await until(() => native.has(/you left voice/)), native.lines.filter((l) => l.startsWith('[media]')).slice(-4).join('\n'));
      check('browser Suélen: the app\'s screen goes when it leaves the call', !!(await until(() => b.evaluate(() => ![...document.querySelectorAll('.tile .label')].some((l) => l.textContent === 'Nativo')))));
    }

    // shortcodes: the app sends :fire:, the browser shows 🔥
    native.say('pronto :fire: :thumbsup:');
    check('browser: the app\'s :fire: arrives as 🔥', !!(await until(() => a.evaluate(() => chatLog.some((m) => m.text === 'pronto 🔥 👍'))), 10000), JSON.stringify(await a.evaluate(() => chatLog.slice(-3).map((m) => m.text))));

    // files between the app and a browser, both ways, byte for byte (while the app shares its screen)
    {
      const crypto = require('crypto');
      const cdp = await browser.target().createCDPSession();
      // each person has their own browser profile here: allow downloads in Lucas's
      await cdp.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: BROWSER_DOWNLOADS, browserContextId: a.browserContext().id });
      // the app shares, Lucas's browser downloads
      const fromApp = path.join(FILES, 'do app.bin');
      const appData = crypto.randomBytes(2 * 1024 * 1024 + 7);
      fs.writeFileSync(fromApp, appData);
      native.say(`/send ${fromApp}`);
      const card = await until(() => a.evaluate(() => {
        const c = [...document.querySelectorAll('.filecard')].find((x) => x.querySelector('.fname').textContent === 'do app.bin');
        return c && c.querySelector('button')?.textContent;
      }));
      check('browser: sees the app\'s file with a Download button', card === 'Download', String(card));
      await a.evaluate(() => [...document.querySelectorAll('.filecard')].find((x) => x.querySelector('.fname').textContent === 'do app.bin').querySelector('button').click());
      const got = path.join(BROWSER_DOWNLOADS, 'do app.bin');
      const arrived = await until(() => fs.existsSync(got) && fs.statSync(got).size === appData.length && !fs.readdirSync(BROWSER_DOWNLOADS).some((f) => f.endsWith('.crdownload')), 30000);
      check('browser: the app\'s file arrives identical', arrived && fs.readFileSync(got).equals(appData),
        arrived ? '' : JSON.stringify({ files: fs.readdirSync(BROWSER_DOWNLOADS), state: await a.evaluate(() => [...fileStates.values()]) }));
      // Lucas's browser shares, the app downloads
      const fromBrowser = path.join(FILES, 'do navegador.bin');
      const browserData = crypto.randomBytes(3 * 1024 * 1024 + 99);
      fs.writeFileSync(fromBrowser, browserData);
      await (await a.$('#filePick')).uploadFile(fromBrowser);
      const offer = await until(() => native.lines.map((l) => l.match(/^\[file\] \d\d:\d\d Lucas: do navegador\.bin \(3\.1 MB\) — \/get (\S+)$/)).find(Boolean));
      check('native: sees Lucas\'s file offer', !!offer, native.lines.slice(-10).join('\n'));
      native.say(`/get ${offer?.[1]}`);
      const savedLine = await until(() => native.lines.map((l) => l.match(/^\[file\] \S+: saved to (.+)$/)).find(Boolean), 30000);
      const savedPath = savedLine?.[1];
      check('native: Lucas\'s file arrives identical, in Downloads', savedPath === path.join(NATIVE_DOWNLOADS, 'do navegador.bin') && fs.readFileSync(savedPath).equals(browserData),
        native.lines.filter((l) => l.startsWith('[file]')).join('\n'));
      check('native: no half-written files left', !fs.readdirSync(NATIVE_DOWNLOADS).some((f) => f.endsWith('.part')), fs.readdirSync(NATIVE_DOWNLOADS).join());
      // the same file again: a second copy, not over the first
      native.say(`/get ${offer?.[1]}`);
      const second = await until(() => native.lines.filter((l) => /^\[file\] \S+: saved to /.test(l)).length >= 2, 30000);
      check('native: downloading again saves "name (1)"', second && fs.existsSync(path.join(NATIVE_DOWNLOADS, 'do navegador (1).bin')), fs.readdirSync(NATIVE_DOWNLOADS).join());
      // pictures: noisy ones, so the thumbnails come out as big as they're allowed to be
      require('child_process').execFileSync('python3', ['-c', `
import random
from PIL import Image
random.seed(1)
for name, size in (('ruido do app.png', (1800, 1200)), ('ruido do navegador.png', (1600, 1600))):
    im = Image.new('RGB', size); im.putdata([(random.randrange(256), random.randrange(256), random.randrange(256)) for _ in range(size[0] * size[1])]); im.save('${FILES}/' + name)
frames = [Image.new('RGB', (100, 60), (i * 20, 80, 160)) for i in range(8)]
frames[0].save('${FILES}/pulo.gif', save_all=True, append_images=frames[1:], duration=90, loop=0)`]);
      native.say(`/send ${path.join(FILES, 'ruido do app.png')}`);
      const appPic = await until(() => a.evaluate(() => {
        const c = [...document.querySelectorAll('.filecard')].find((x) => x.querySelector('.fname').textContent === 'ruido do app.png');
        const img = c?.querySelector('img.pic');
        return img && img.complete && img.naturalWidth > 0 && { src: img.src.slice(0, 23), chars: img.src.length, w: img.width, h: img.height };
      }));
      check('browser: the app\'s picture shows as a thumbnail', appPic?.src === 'data:image/jpeg;base64,' && appPic.w === 320 && appPic.h === 213, JSON.stringify(appPic));
      await (await a.$('#filePick')).uploadFile(path.join(FILES, 'ruido do navegador.png'));
      const bigThumb = await until(() => native.lines.find((l) => l.includes('ruido do navegador.png')));
      const sentChars = await a.evaluate(() => chatLog.find((m) => m.file?.name === 'ruido do navegador.png')?.file.thumb?.length);
      check('native: gets a picture offer with a full-size thumbnail', !!bigThumb && sentChars > 30000, `${sentChars} chars; ${bigThumb}`);
      await (await a.$('#filePick')).uploadFile(path.join(FILES, 'pulo.gif'));
      const gifLine = await until(() => native.lines.find((l) => /^\[file\] \S+: preview at .*pulo\.gif$/.test(l)), 20000);
      check('native: a small GIF downloads by itself to play', !!gifLine, native.lines.filter((l) => l.startsWith('[file]')).join('\n'));
      check('native: the GIF preview isn\'t in Downloads', !fs.existsSync(path.join(NATIVE_DOWNLOADS, 'pulo.gif')), fs.readdirSync(NATIVE_DOWNLOADS).join());
    }

    // 11. the native client leaves
    native.quit();
    await native.exited;
    check('browsers: "Nativo left"', !!(await until(async () => (await sys(a)).some((t) => t.includes('Nativo left')) && (await sys(b)).some((t) => t.includes('Nativo left')))));
    check('browsers: Nativo\'s tile gone after leaving', !!(await until(async () => !(await nativeVideo(a)) && !(await nativeVideo(b)))));
    const serverLog = fs.readFileSync('/tmp/hotaru-native-server.log', 'utf8');
    check('server never saw names, room label or chat', !/Lucas|Suélen|Kailan|Nativo|game|oi |cheguei/i.test(serverLog.replace('Hotaru on', '')), serverLog);
  } catch (e) {
    check('test crashed', false, e.stack);
    fs.rmSync(FILES, { recursive: true, force: true });
  } finally {
    if (AUDIO) { try { fs.unlinkSync(GO); } catch {} if (gameWindow) spawn('pkill', ['-P', String(gameWindow.pid)]); gameWindow?.kill(); voiceChat?.kill(); }
    native?.kill();
    await browser.close();
    server.kill();
    const failed = results.filter((ok) => !ok).length;
    console.log(`\n${results.length - failed}/${results.length} passed`);
    process.exit(failed ? 1 : 0);
  }
})();

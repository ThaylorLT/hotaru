<p align="center">
  <img src="native/ui/icons/hotaru.png" width="96" alt="">
</p>

<h1 align="center">hotaru</h1>

<p align="center">Watch each other's screens with friends: peer to peer, end-to-end encrypted, with sound.</p>

<p align="center">
  <a href="https://github.com/kleemxnn/hotaru/releases/latest"><b>Download</b></a> ·
  <a href="https://hotaru-1.onrender.com">Open in the browser</a>
</p>

<p align="center">
  <a href="https://github.com/kleemxnn/hotaru/releases/latest"><img src="https://img.shields.io/github/v/release/kleemxnn/hotaru?label=release&color=2bbcd4" alt="latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-brightgreen" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows-lightgrey" alt="Linux and Windows">
  <img src="https://img.shields.io/badge/built%20with-Rust-dea584?logo=rust&logoColor=white" alt="built with Rust">
</p>

---

hotaru (蛍, firefly) is a small screen-share app for a group of friends: one person makes a room,
shares the link, and everyone can share a screen or a window and watch the others', side by side
or one at a time, with a chat on the side.

- **Peer to peer.** Video and sound go straight between you and your friends (WebRTC). The server
  only introduces you to each other.
- **End-to-end encrypted.** The room's key is in the link, after the `#`, which browsers never send
  to the server. The server sees an opaque room id and encrypted messages it can't read.
- **App sound.** Share a window and its sound goes with it (Windows, and Linux on
  Hyprland); share a whole screen and the sound of your apps goes with it.
- **App or browser.** The desktop app (Windows, Linux) encodes with your GPU and shares app sound;
  anyone can also just open the link in a browser to watch or share.
- **Voice.** Join voice to talk, with or without anyone sharing a screen. Mute (Ctrl+Shift+M),
  deafen (Ctrl+Shift+D), and a green ring shows who's talking.
- **Camera.** Turn yours on next to (or instead of) a screen share: it shows as its own picture.
- **Push-to-talk and mic sensitivity.** Send your voice only while a key is held (in any app, on
  Windows; on Linux through the desktop's global shortcuts), or only when you're louder than a line
  you drag in the settings.
- **Pop out.** Any screen or camera can go in a small window that stays on top of your other
  windows, so you can keep watching while you do something else.
- **Pictures, emoji and replies in chat.** Shared pictures show a preview right away, GIFs play in
  the chat, there's an emoji picker next to the message box, and any message can be replied to
  (right-click it).
- **Themes.** Dark, Light, OLED black, Night, and a glossy Frutiger Aero one, each with an accent
  color to pick (or any color you like), in the app's settings and behind the sliders button on
  the website.
- **Profile pictures.** Pick one in the settings and crop it: everyone sees it next to your name.
- **Per person.** Click someone's name to mute their voice for you, hide their screen, or set
  how loud they are.
- **Files.** Drop a file in the chat (📎) and anyone in the room can download it, straight from
  your computer to theirs, end-to-end encrypted. Nothing is uploaded anywhere, so you have to stay
  in the room while they download.

## Install

### Windows

Download `hotaru-setup-<version>.exe` from the
[latest release](https://github.com/kleemxnn/hotaru/releases/latest) and run it. It asks whether
to **install** it (Start menu, optional desktop shortcut, uninstaller) or make a **portable** copy
(a folder you can put anywhere; settings stay inside it). No admin rights needed.

The portable copy is also there as a zip: `hotaru-portable-<version>.zip`.

### Linux

Download `hotaru-linux-x86_64-<version>.tar.gz` from the
[latest release](https://github.com/kleemxnn/hotaru/releases/latest), then:

```sh
tar xzf hotaru-linux-x86_64-*.tar.gz
cd hotaru-linux-x86_64-*/
sh install.sh                # sh install.sh --remove to undo
```

(`sh install.sh` works even when the file lost its "executable" mark, which happens when it's
unpacked with some archive tools.)

It installs to `~/.local` (no root) and adds a menu entry. hotaru uses your system's GStreamer and
PipeWire; `install.sh` lists the packages for Arch, Debian/Ubuntu and Fedora. Built on Ubuntu
24.04, so it needs a distro at least that new.

**On Hyprland**, run `hotaru setup` once: it makes the screen-share picker tell hotaru what you
picked, so the right app's sound goes with it.

### Browser

Open [the website](https://hotaru-1.onrender.com), make a room and send the link. Works in
Chrome, Firefox and the browsers based on them. The browser shares screens with your mic or tab
audio, not app sound; the app does that.

## Build from source

The app is in `native/` (Rust: GStreamer for video and sound, Slint for the window). The website and
the server are `index.html` and `server.js` at the root.

**Linux:** install Rust and the GStreamer and PipeWire development packages (on Ubuntu:
`libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev
libpipewire-0.3-dev clang`), then:

```sh
cd native
cargo run --release
packaging/linux/package.sh      # the release package, in native/dist/
```

**Windows:** install Rust, Visual Studio's C++ build tools, GStreamer 1.28 (MSVC x86_64, with
`/TYPE=devel`) and [Inno Setup 6](https://jrsoftware.org/isinfo.php), then in PowerShell:

```powershell
cd native
cargo run --release
.\packaging\windows\installer.ps1   # installer + portable zip, in native\dist\
```

**Releases** are built by GitHub Actions (`.github/workflows/release.yml`): push a tag that matches
`native/Cargo.toml`'s version (`v0.1.0`) and it builds all three files and publishes the release.

## The server

`server.js` serves the website and passes encrypted messages between people in the same room
(Node, one dependency). Run it with `npm install && npm start` (port 3000, or `PORT`). For people
behind strict networks it can hand out TURN relays: set `CF_TURN_KEY_ID` and `CF_TURN_TOKEN`
(Cloudflare) or `METERED_URL`.

How rooms, keys and messages work is written down in [PROTOCOL.md](PROTOCOL.md), which the website
and the app both follow.

## Tests

```sh
npm install
npm test                  # the website: two browsers in a room
npm run test:reconnect    # dropped connections and server restarts
npm run test:native       # the app and the website together
cd native && cargo test
```

## License

[MIT](LICENSE)

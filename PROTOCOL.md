# Hotaru protocol (v1)

Every client (browser, and later the native Rust app) must follow this exactly to interoperate.

## Room link

```
https://<host>/#<label>.<secret>
```

- `secret`: 16 random bytes, base64url without padding (22 chars).
- `label`: optional human name, `[a-z0-9-]{0,32}`. If empty, the fragment is just `<secret>`.
- The whole fragment (`label.secret`, URL-decoded) is the **room secret** (`frag`).
- The fragment is never sent to the server (browsers don't send `#...`).

## Key derivation

HKDF-SHA256 with `ikm = UTF-8(frag)`, `salt = UTF-8("telinha-v1")` (Telinha was the app's first
name; the salt keeps it so existing links and older versions keep working):

| Output | `info` | Length |
|---|---|---|
| `roomId` | `"room-id"` | 16 bytes, sent as 32 lowercase hex chars |
| `key` | `"signal-key"` | 32 bytes, AES-256-GCM key |

## Server messages (WebSocket, JSON text frames)

Client → server:
- `{"type":"join","room":"<roomId>"}`: once, first message.
- `{"type":"signal","to":"<peerId>","data":"<sealed>"}`
- `{"type":"ping"}`: keepalive every 4 min (ignored by server).

Server → client:
- `{"type":"welcome","id":"<myId>","peers":["<peerId>", ...]}`
- `{"type":"peer-joined","id":"<peerId>"}`
- `{"type":"peer-left","id":"<peerId>"}`
- `{"type":"signal","from":"<peerId>","data":"<sealed>"}`
- `{"type":"full"}`: room has 8 peers, connection closed.

Peer ids are decimal strings assigned by the server.

## Sealed payloads

```
sealed = base64( iv[12] || AES-256-GCM(key, iv, plaintext, aad) )   // ciphertext includes the 16-byte tag
aad    = UTF-8("<roomId>|<fromId>|<toId>")
plaintext = UTF-8(JSON)
```

Drop any message that fails to decrypt.

Messages must be sent and processed **in order** per connection (encryption is async in browsers, so clients queue).

## Payload types (plaintext JSON)

| Payload | Meaning |
|---|---|
| `{"hello":{"name":"Lucas","cid":"…"}}` | Sent to every peer on `welcome` (to existing peers) and on `peer-joined` (to the newcomer). `cid` and `keep` (a list of cids): see "Server restarts". The native app adds `"rollback":false` (see below). |
| `{"description":{"type":"offer"\|"answer","sdp":"..."}}` | WebRTC SDP. |
| `{"candidate":{...RTCIceCandidateInit}}` | Trickle ICE candidate. |
| `{"stopped":true}` | Sender stopped sharing; remove its tiles. |

## WebRTC

- One `RTCPeerConnection` per pair (mesh), ICE servers from `GET /ice`.
- **The newcomer is the initiator.** On `welcome`, it creates a data channel labelled `chat` (ordered, not pre-negotiated) for each existing peer, which makes it send the first offer. Existing peers (`peer-joined`) **must not add media until they have answered that first offer**, so the initial negotiation never collides.
- After that, perfect negotiation handles collisions: the peer with the **numerically higher id is polite**, unless the other side's hello said `"rollback":false`: then you are the polite one. (The native app uses GStreamer's webrtcbin, which can't roll back an offer: it refuses every rollback, still true in GStreamer main as of 2026-11. So it always stays impolite towards browsers; between two native apps the id rule applies.)
- A collision is an offer that arrives while yours is out and not yet answered (the impolite side ignores it, the polite side rolls back). An offer that arrives after their answer to yours is a new one, to be answered. (The native app keeps track of this itself rather than reading webrtcbin's signaling state, which lags: webrtcbin applies descriptions in the background.)
- The native app sends H.264 (constrained baseline, announced as `profile-level-id=42e0..`, what Firefox requires) and stereo Opus, both in one stream (same `a=msid` in each media section), so they share one tile. The audio track is always there while it shares, silent when nothing plays.
- Media is sent `sendonly` per shared track; receivers render whatever arrives.

## Chat (data channel `chat`)

Text frames, JSON: `{"type":"chat","id":"<uuid>","ts":<ms epoch>,"name":"Lucas","text":"..."}`

- `text` ≤ 2000 chars, `name` ≤ 32, `id` ≤ 64. Render as plain text, and only linkify `http(s)://` URLs.
- A reply also carries `"reply":{"id":"<the answered message's id>","name":"Suélen","text":"<its first 100 chars>"}` (`id` ≤ 64, `name` ≤ 32; a file's text is `📎 <file name>`). The quote shows from this even when the answered message isn't in the history anymore; a `reply` that isn't shaped like this is ignored.
- On channel open, each side sends its whole history (last 500 messages) as normal `chat` frames. Receivers drop ids they've already seen and keep the log sorted by `ts`.
- `{"type":"sync"}` asks the other side to send its history again. The native app sends it once its side of the channel is open: GStreamer's webrtcbin sometimes drops the first messages on a channel it's still setting up.
- `{"type":"typing"}`: the sender is typing a message. Sent at most every 3 seconds while the message box isn't empty; the other side shows it for 5 seconds after the last one, or until a message from that person arrives.
- No server storage: history lives only in the clients. Each keeps what it saw on its own disk (the app: `history/<room id>.json` next to its settings; the website: `localStorage["hotaru-history-<room id>"]`), so a room's chat comes back with whoever returns.
- Receivers add `stereo=1;sprop-stereo=1;maxaveragebitrate=256000` to Opus `fmtp` lines of incoming SDP.

## Camera

- A camera is one more video track in a stream of its own, whose id (the msid in the SDP) starts with `hotaru-camera-` (the website renames its stream in the SDP it sends, as for voice). Receivers show it as its own tile ("Name (camera)"), next to that person's screen.
- H.264 like the screen, up to 1280×720 at 30 fps, about 1.5 Mbps.
- `{"cameraOff":true}` (signaling): the sender turned it off; the tile goes away right away (the track itself goes inactive with the next negotiation). `{"stopped":true}` stays about the screen only.

## Calls: screens and cameras only for the people in voice

Being in voice is being in the call, and screens and cameras are part of it:

- A screen or a camera is sent only to peers whose last voice state says `on`, and only while we
  are in voice ourselves: sharing and the camera need voice, and leaving voice ends both.
- When a peer's state turns `on`, our screen and camera start going to them (as on joining: a
  sendonly transceiver, renegotiated); when it turns off, those transceivers go `inactive`. The
  desktop app waits until their own offer (their voice being added) has gone through first.
- The voice state carries `sharing` and `camera`, so people outside the call still see in the
  member list that someone shares, and the empty stage can say "X is sharing: join voice to watch."
- Receivers outside the call keep any screen that still arrives (from versions before this rule)
  out of sight and silent.

## Avatar (on the same `chat` channel)

- `{"type":"avatar","data":"data:image/jpeg;base64,…"}`: the sender's profile picture, a square JPEG (96 px, at most 40000 characters). Sent when the channel opens and again when it changes; `"data":""` takes it away. Anything else (another format, too big) counts as none. Shown by name; without one, apps show the name's first letter on a color picked from the name (31·hash of its code points, mod 8 colors: see `name_color` / `nameColor`).

## Voice

Talking, separate from sharing a screen: each person in voice sends their microphone as one more
audio track (sendonly) on each connection, and plays everyone else's.

- **Marking it:** a voice track's stream id (the `a=msid` stream id, `stream.id` in browsers)
  starts with `hotaru-voice-`. Receivers play it as voice, never as a screen's sound or a tile.
  Browsers can't choose their stream ids, so the website rewrites its microphone stream's id in the
  SDP it sends (`<id>` → `hotaru-voice-<id>`): only the receiving side's label changes. The native
  app sets that msid on its voice input.
- **State:** `{"type":"voice","on":true,"muted":false,"deaf":false,"sharing":false,"camera":false}` on the `chat` channel, sent
  whenever it changes and when the channel opens (with the chat history). `on`: in voice. `muted`:
  their mic is off. `deaf`: they hear nobody (deafened people are also muted).
- **Leaving voice** sets the voice transceivers' direction to inactive (browsers: `removeTrack`) and
  sends `on: false`.
- **Speaking** isn't sent: each side measures the voice it receives (and its own microphone).
- Microphones use echo cancellation, noise suppression and automatic gain where available. Opus,
  mono is fine; receivers don't need to do anything special.

## Phone microphone (on the same `chat` channel)

A phone in the same room can act as another participant's microphone after entering a one-time
6-character security code generated by that participant:

- `{"type":"micRequest","code":"A3F91C"}`: sent directly to the target peer over `chat`.
- `{"type":"micReject"}`: sent back if the target has not enabled phone microphone or the code
  doesn't match.
- `{"type":"micBound","micCid":"<phone's cid>"}`: broadcast to all peers by the target peer once
  the code matches (and sent on channel open / `sync` while bound). The code is invalidated after
  use. Receivers hide the `micCid` peer from the member list while bound; the phone mutes all
  incoming audio and does not send its voice track to the target peer (to avoid echo).
- `{"type":"micUnbound"}`: broadcast by the target peer (or sent by the phone) to end the binding.
- `{"type":"micControl","muted":true|false}`: sent by the target peer to the bound phone whenever
  the target's mute/deaf/push-to-talk state changes.

## Files (on the same `chat` channel)

Files go straight from the person who shares them to each person who downloads them, over the
`chat` channel, so they're end-to-end encrypted like everything else and nothing is stored anywhere.
The sharer has to still be in the room.

- **Offer:** a normal `chat` frame with a `file` field:
  `{"type":"chat","id":"<uuid>","ts":…,"name":"Lucas","text":"📎 song.mp3 (4.2 MB)","file":{"name":"song.mp3","size":4404019,"from":"<sharer's cid>"}}`.
  `text` is for clients that don't know files. `from` is the sharer's `hello.cid`: history reaches
  people through others, so this says whom to ask. `name` ≤ 200 chars, no path.
- **Pictures** (jpg, png, gif, webp, bmp): the offer can carry `"thumb":"data:image/jpeg;base64,…"`
  (at most 320 px, ≤ 60 000 characters; anything else is dropped) and the picture's size `"w"`,
  `"h"`, so everyone sees it right away. It shows at most 320×240. A GIF of up to 8 MB is fetched
  by itself (a normal `file-get`) to play in the chat; it isn't saved unless asked for.
- **Request:** the downloader sends the sharer `{"type":"file-get","id":"<offer id>","tid":"<32 hex chars>"}`.
  `tid` is a new random transfer id per download.
- **Data:** the sharer answers with binary frames: the 16 bytes of `tid`, then up to 16 KiB of the
  file, in order, until `size` bytes have been sent. Chat frames can come in between. The sharer keeps
  the channel's `bufferedAmount` under 1 MiB, so chat stays quick during big transfers.
- **Refused:** `{"type":"file-error","tid":"…","reason":"…"}` (no such file anymore, can't read it).
- **Cancel:** the downloader sends `{"type":"file-cancel","tid":"…"}`; the sharer stops sending.
- A download fails when the sharer's connection closes before all bytes arrive.

## Security notes

- The server sees only `roomId`, peer ids, timing, sizes and IPs. It cannot read names, SDP or candidates, and it can't forge them, so it can't swap DTLS fingerprints to man-in-the-middle the media. Media and data channels are therefore end-to-end encrypted (DTLS-SRTP) between peers.
- Anyone holding the link is a full member. Rotate by creating a new room.

## Reconnect

When the connection between two people fails (or stays disconnected for 10 s) while the server
still reaches both, it's rebuilt without them leaving the room. Both say they can (`hello.reconnect:
true`). The side that notices sends `{"reconnect": true}` and its hello again, keeps the failed
connection as an old one (an orphan, left out of `keep`), and makes a fresh one when the other's
hello comes, with the higher id offering. The other side, on `reconnect`, does the same (unless its
connection is less than 5 s old: that's the fresh one). The fresh hello replaces the old connection
as after a server restart: no "left", no "joined".

## Server restarts

The server only introduces people; once connected, video, sound and chat go directly between them. Free hosts restart servers now and then, so the website and the native app keep every connection when the server goes away, and reconnect in the background (backoff 2, 4, 8, 15, 30 s; new id, as a newcomer):

- Connections made before the drop keep working, but can't be renegotiated (the server no longer knows their ids, and ids start over after a restart). Peers are kept by `"<session>-<id>"`, so a newcomer whose id happens to match an old connection's is never mistaken for it.
- `hello.cid` is a random id per page load / app run, the same across reconnects. `hello.keep` lists the cids of everyone the sender still has a working connection to (old connections included).
- The connection for a server id is only made once that id's hello arrives (hellos go out first, so it's always ahead of their offers). If the hello's cid is someone we still have a working connection to, and its `keep` has our cid, **that connection is kept**: it just goes on with their new id (and the politeness rule recomputed from the new ids), nothing is renegotiated or restarted. Whatever couldn't be negotiated meanwhile is offered then. Both sides decide the same way, from each other's hellos.
- Otherwise (a peer that doesn't send `keep`, or the old connection died) a new connection is made, and it replaces the old one: no "left" or "joined" in the chat.
- An old connection is dropped when it closes (its chat channel ends, or the connection fails): no server is left to say `peer-left` for it. Both sides drop theirs once the other's hello arrives, so one side's old connection can close a moment before the new hello reaches it: "X left" is only said if no new connection with X's cid shows up within 5 s.
- Keepalive: every 4 minutes a `ping` message and an HTTP request to `/ice`, since free hosts count both as activity.

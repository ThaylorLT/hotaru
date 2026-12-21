package app.hotaru

import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.projection.MediaProjection
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONObject
import org.webrtc.AudioSource
import org.webrtc.AudioTrack
import org.webrtc.DataChannel
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.MediaStreamTrack
import org.webrtc.PeerConnection
import org.webrtc.RtpParameters
import org.webrtc.RtpReceiver
import org.webrtc.RtpSender
import org.webrtc.RtpTransceiver
import org.webrtc.ScreenCapturerAndroid
import org.webrtc.SessionDescription
import org.webrtc.SurfaceTextureHelper
import org.webrtc.VideoSource
import org.webrtc.VideoTrack
import java.io.File
import java.nio.ByteBuffer
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

// A room: the server introduces us to everyone in it, and from then on screens, voice and chat go
// straight between us (PROTOCOL.md). Everything here runs on one thread, in order, as the
// website's code does; the screen reads `state`.

data class VoiceState(val on: Boolean = false, val muted: Boolean = false, val deaf: Boolean = false)

data class Member(val key: String, val name: String, val me: Boolean, val voice: VoiceState, val sharing: Boolean, val connected: Boolean)

data class ChatLine(
    val id: String, val ts: Long, val name: String, val text: String,
    val system: Boolean = false, val replyName: String? = null, val replyText: String? = null,
)

/** Someone's screen (or camera): its picture, its sound, whose it is. */
class Tile(val key: String, val peerKey: String, val name: String, val camera: Boolean) {
    var video: VideoTrack? = null
    var audio: AudioTrack? = null
}

data class RoomState(
    val label: String,
    val status: String = "Connecting…",
    val joined: Boolean = false,
    val members: List<Member> = emptyList(),
    val tiles: List<Tile> = emptyList(),
    val chat: List<ChatLine> = emptyList(),
    val voice: VoiceState = VoiceState(),
    val sharing: Boolean = false,
    /** a screen's sound, by tile key: 0–2 (1 is 100%) */
    val volumes: Map<String, Float> = emptyMap(),
    val muted: Set<String> = emptySet(),
    /** profile pictures, by name (ours too) */
    val avatars: Map<String, Bitmap> = emptyMap(),
    /** when acting as another peer's microphone */
    val micForKey: String? = null,
    val micForName: String = "",
    val micError: String = "",
    val version: Int = 0,
)

private const val MAX_AVATAR = 40000

/** A picture as people send it ("data:image/jpeg;base64,…"), or null. */
fun avatarBitmap(data: String): Bitmap? {
    if (!data.startsWith("data:image/jpeg;base64,") || data.length > MAX_AVATAR) return null
    return try {
        val bytes = android.util.Base64.decode(data.substringAfter(','), android.util.Base64.DEFAULT)
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
    } catch (e: Exception) {
        null
    }
}

private const val TAG = "hotaru"
private const val VOICE = "hotaru-voice-"
private const val CAMERA = "hotaru-camera-"
private val RETRY_SECONDS = listOf(2, 4, 8, 15, 30)

class Room(
    private val ctx: Context,
    val link: RoomLink,
    private val myName: String,
    /** our profile picture ("data:image/jpeg;base64,…"), or "" */
    private var myAvatar: String = "",
    private val friendCode: String? = null,
    /** the room's title (a friend's room: their name) */
    label: String = link.label.ifEmpty { "room" },
) {
    private val thread = Executors.newSingleThreadExecutor { Thread(it, "room") }
    private val scope = CoroutineScope(SupervisorJob() + thread.asCoroutineDispatcher())
    private val keys = RoomKeys(link.frag)
    private val cid = UUID.randomUUID().toString()
    private val http = OkHttpClient.Builder().pingInterval(25, TimeUnit.SECONDS).readTimeout(0, TimeUnit.MILLISECONDS).build()

    private val _state = MutableStateFlow(RoomState(label))
    val state: StateFlow<RoomState> = _state

    private var session = 0
    private var myId = ""
    private var ws: WebSocket? = null
    private var joined = false
    private var reconnecting = false
    private var retries = 0
    private var closed = false
    private var iceServers: List<PeerConnection.IceServer> = emptyList()
    private val incoming = Channel<Pair<Int, JSONObject>>(Channel.UNLIMITED)

    private class Pending(val initiator: Boolean, val isNew: Boolean)

    private val pending = HashMap<String, Pending>()

    private inner class Peer(var id: String, val key: String, val pc: PeerConnection, var polite: Boolean) {
        var name = "…"
        var cid: String? = null
        var orphan = false
        var isNew = false
        var dc: DataChannel? = null
        var makingOffer = false
        var ignoreOffer = false
        var deferTracks = false
        var missedOffer = false
        var descriptionSent = false
        val outCandidates = ArrayList<JSONObject>()
        val inCandidates = ArrayList<IceCandidate>()
        var voiceSender: RtpSender? = null
        var screenSender: RtpSender? = null
        var voiceIn: AudioTrack? = null
        var voice = VoiceState()
        val streams = HashSet<String>() // their screen tiles
        val cameras = HashSet<String>()
        var connection = PeerConnection.PeerConnectionState.NEW
    }

    private val peers = LinkedHashMap<String, Peer>()
    private fun byId(id: String) = peers.values.firstOrNull { !it.orphan && it.id == id }
    private fun alive(p: Peer) = p.connection != PeerConnection.PeerConnectionState.FAILED && p.connection != PeerConnection.PeerConnectionState.CLOSED
    private val knownCids = HashSet<String>()

    private val tiles = LinkedHashMap<String, Tile>()
    private val volumes = HashMap<String, Float>()
    private val mutedScreens = HashSet<String>()
    private val chat = ArrayList<ChatLine>()
    private val avatars = HashMap<String, Bitmap>()
    private val seen = HashSet<String>()
    private var me = VoiceState()
    private val voiceSeen = HashMap<String, Boolean>()

    // our microphone, while in voice
    private var micSource: AudioSource? = null
    private var micTrack: AudioTrack? = null
    private var micStream = ""

    // phone-as-microphone pairing
    private var micForKey: String? = null
    private var micForName: String = ""
    private var micError: String = ""
    private val micOwners = HashMap<String, String>() // micCid -> target peer.key
    private var onPhoneMicBound: (() -> Unit)? = null

    // our screen, while sharing
    private var capturer: ScreenCapturerAndroid? = null
    private var screenSource: VideoSource? = null
    private var screenTrack: VideoTrack? = null
    private var screenHelper: SurfaceTextureHelper? = null
    private var screenStream = ""

    // ---------------------------------------------------------------------------------------
    // joining

    fun start() {
        Rtc.init(ctx)
        scope.launch {
            loadHistory()
            iceServers = fetchIce()
            connect()
            for ((s, msg) in incoming) if (s == session) onServerMessage(msg)
        }
    }

    private fun fetchIce(): List<PeerConnection.IceServer> = try {
        val body = http.newCall(Request.Builder().url("${link.server}/ice").build()).execute().use { it.body?.string() ?: "[]" }
        val list = JSONArray(body)
        (0 until list.length()).mapNotNull { i ->
            val o = list.getJSONObject(i)
            val urls = o.opt("urls")
            val all = when (urls) {
                is JSONArray -> (0 until urls.length()).map { urls.getString(it) }
                is String -> listOf(urls)
                else -> return@mapNotNull null
            }
            PeerConnection.IceServer.builder(all)
                .setUsername(o.optString("username", ""))
                .setPassword(o.optString("credential", ""))
                .createIceServer()
        }
    } catch (e: Exception) {
        Log.w(TAG, "no /ice: ${e.message}")
        listOf(PeerConnection.IceServer.builder("stun:stun.cloudflare.com:3478").createIceServer())
    }

    private fun connect() {
        val mine = ++session
        val url = link.server.replaceFirst("http", "ws") + "/"
        var welcomed = false
        ws = http.newWebSocket(Request.Builder().url(url).build(), object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                webSocket.send(JSONObject().put("type", "join").put("room", keys.id).toString())
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                val m = try { JSONObject(text) } catch (e: Exception) { return }
                if (m.optString("type") == "welcome") welcomed = true
                incoming.trySend(mine to m)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = lost()
            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = lost()

            private fun lost() {
                scope.launch {
                    if (mine != session || closed) return@launch
                    if (!joined && !welcomed) {
                        update(status = "Couldn't reach the server. Trying again…")
                    } else if (!reconnecting) {
                        reconnecting = true
                        for (p in peers.values) p.orphan = true
                        system("Lost the server, reconnecting… Everyone already here stays connected.")
                        update(status = "Reconnecting…")
                    }
                    delay(RETRY_SECONDS[minOf(retries++, RETRY_SECONDS.size - 1)] * 1000L)
                    if (!closed) connect()
                }
            }
        })
        // keepalive so free hosts don't take an active room for idle
        scope.launch {
            while (mine == session && !closed) {
                delay(4 * 60 * 1000L)
                if (mine == session) ws?.send("""{"type":"ping"}""")
            }
        }
    }

    private fun hello(): JSONObject {
        val keep = JSONArray()
        peers.values.filter { it.cid != null && alive(it) }.forEach { keep.put(it.cid) }
        return JSONObject().put("hello", JSONObject().put("name", myName).put("cid", cid).put("keep", keep))
    }

    private fun signal(to: String, data: JSONObject) {
        val sealed = keys.seal(data.toString(), myId, to)
        ws?.send(JSONObject().put("type", "signal").put("to", to).put("data", sealed).toString())
    }

    private suspend fun onServerMessage(msg: JSONObject) {
        when (msg.optString("type")) {
            "full" -> update(status = "This room is full.")
            "welcome" -> {
                myId = msg.getString("id")
                retries = 0
                if (!joined) {
                    joined = true
                    system("You joined. Video, audio and messages are end-to-end encrypted.")
                } else if (reconnecting) {
                    reconnecting = false
                    system("Reconnected to the server.")
                }
                pending.clear()
                val ids = msg.optJSONArray("peers") ?: JSONArray()
                for (i in 0 until ids.length()) {
                    val id = ids.getString(i)
                    pending[id] = Pending(initiator = true, isNew = false)
                    signal(id, hello())
                }
                update(status = "")
                onJoined?.invoke()
                onJoined = null
            }
            "peer-joined" -> {
                val id = msg.getString("id")
                pending[id] = Pending(initiator = false, isNew = true)
                signal(id, hello())
            }
            "peer-left" -> {
                val id = msg.getString("id")
                pending.remove(id)
                val p = byId(id) ?: return
                if (p.name != "…") notice("${p.name} left")
                closePeer(p)
            }
            "signal" -> {
                val from = msg.getString("from")
                val text = keys.unseal(msg.getString("data"), from, myId) ?: return
                onSignal(from, JSONObject(text))
            }
        }
    }

    /** Run once we're in (a call: into voice). */
    var onJoined: (() -> Unit)? = null

    // ---------------------------------------------------------------------------------------
    // connections (perfect negotiation, as the website)

    private fun connectionFor(from: String, h: JSONObject): Peer? {
        val p = pending.remove(from) ?: return null
        val theirCid = h.optString("cid", "")
        val keep = h.optJSONArray("keep")
        if (theirCid.isNotEmpty() && keep != null && (0 until keep.length()).any { keep.optString(it) == cid }) {
            adopt(from, theirCid)?.let { return it }
        }
        val peer = createPeer(from, p.initiator)
        peer.isNew = p.isNew
        return peer
    }

    /** A working connection from before a server reconnect, kept on their new server id. */
    private fun adopt(id: String, theirCid: String): Peer? {
        val peer = peers.values.firstOrNull { it.cid == theirCid && alive(it) } ?: return null
        peer.id = id
        peer.orphan = false
        peer.polite = id.toLongOrNull()?.let { myId.toLong() > it } ?: false
        peer.isNew = false
        addVoice(peer)
        addScreen(peer)
        if (peer.missedOffer) {
            peer.missedOffer = false
            scope.launch { negotiate(peer) }
        }
        return peer
    }

    private fun createPeer(id: String, initiator: Boolean): Peer {
        val config = PeerConnection.RTCConfiguration(iceServers).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
        }
        var key = "$session-$id"
        if (peers.containsKey(key)) key += "-${UUID.randomUUID()}"
        lateinit var peer: Peer
        val pc = Rtc.factory.createPeerConnection(config, object : PeerConnection.Observer {
            override fun onIceCandidate(c: IceCandidate) {
                scope.launch {
                    val cand = JSONObject().put("candidate", c.sdp).put("sdpMid", c.sdpMid).put("sdpMLineIndex", c.sdpMLineIndex)
                    // a candidate can't go ahead of the description it belongs to
                    if (peer.descriptionSent) send(peer, JSONObject().put("candidate", cand)) else peer.outCandidates.add(cand)
                }
            }

            override fun onRenegotiationNeeded() {
                scope.launch { negotiate(peer) }
            }

            override fun onConnectionChange(newState: PeerConnection.PeerConnectionState) {
                scope.launch {
                    peer.connection = newState
                    if (newState == PeerConnection.PeerConnectionState.FAILED) {
                        if (peer.orphan) dropOrphan(peer) else peer.pc.restartIce()
                    }
                    publish()
                }
            }

            override fun onAddTrack(receiver: RtpReceiver, streams: Array<out MediaStream>) {
                val track = receiver.track() ?: return
                val streamId = streams.firstOrNull()?.id ?: return
                scope.launch { onTrack(peer, track, streamId) }
            }

            override fun onRemoveTrack(receiver: RtpReceiver) {
                val trackId = try { receiver.track()?.id() } catch (e: Exception) { null } ?: return
                scope.launch { trackGone(peer, trackId) }
            }

            override fun onDataChannel(dc: DataChannel) {
                scope.launch { if (dc.label() == "chat") setupChannel(peer, dc) }
            }

            override fun onSignalingChange(s: PeerConnection.SignalingState) {}
            override fun onIceConnectionChange(s: PeerConnection.IceConnectionState) {}
            override fun onIceConnectionReceivingChange(b: Boolean) {}
            override fun onIceGatheringChange(s: PeerConnection.IceGatheringState) {}
            override fun onIceCandidatesRemoved(c: Array<out IceCandidate>) {}
            override fun onAddStream(s: MediaStream) {}
            override fun onRemoveStream(s: MediaStream) {}
            override fun onTrack(t: RtpTransceiver) {}
        }) ?: throw IllegalStateException("no peer connection")
        val polite = id.toLongOrNull()?.let { (myId.toLongOrNull() ?: 0) > it } ?: false
        peer = Peer(id, key, pc, polite)
        peers[key] = peer
        if (initiator) setupChannel(peer, pc.createDataChannel("chat", DataChannel.Init()))
        peer.deferTracks = !initiator
        if (!peer.deferTracks) {
            addVoice(peer)
            addScreen(peer)
        }
        publish()
        return peer
    }

    private fun send(peer: Peer, data: JSONObject) {
        if (!peer.orphan) signal(peer.id, data)
    }

    private fun sendDescription(peer: Peer) {
        val d = peer.pc.localDescription ?: return
        send(peer, JSONObject().put("description", JSONObject().put("type", d.type.canonicalForm()).put("sdp", d.description)))
        peer.descriptionSent = true
        for (c in peer.outCandidates) send(peer, JSONObject().put("candidate", c))
        peer.outCandidates.clear()
    }

    private suspend fun negotiate(peer: Peer) {
        if (peers[peer.key] !== peer) return
        if (peer.orphan) {
            peer.missedOffer = true // made once it's kept on a new id
            return
        }
        try {
            peer.makingOffer = true
            peer.pc.setLocal()
            sendDescription(peer)
        } catch (e: Exception) {
            Log.w(TAG, "offer: ${e.message}")
        } finally {
            peer.makingOffer = false
        }
    }

    private suspend fun onSignal(from: String, data: JSONObject) {
        val h = data.optJSONObject("hello")
        val peer = byId(from) ?: (if (h != null) connectionFor(from, h) else null) ?: return
        val pc = peer.pc
        try {
            when {
                h != null -> {
                    peer.name = h.optString("name", "anon").ifEmpty { "anon" }.take(32)
                    // the desktop app can't take back an offer: we're the polite one then
                    if (h.has("rollback") && !h.optBoolean("rollback", true)) peer.polite = true
                    val theirCid = h.optString("cid", "")
                    if (theirCid.isNotEmpty()) {
                        peer.cid = theirCid
                        // one connection per person: a newer one replaces an older one
                        for (old in peers.values.toList()) {
                            if (old === peer || old.cid != theirCid) continue
                            if (old.orphan) dropOrphan(old, replaced = true) else closePeer(old)
                        }
                        if (theirCid in knownCids) peer.isNew = false
                        knownCids.add(theirCid)
                    }
                    if (peer.isNew) {
                        notice("${peer.name} joined")
                        peer.isNew = false
                    }
                    for (key in peer.streams + peer.cameras) tiles[key]?.let { t -> tiles[key] = retitle(t, peer) }
                    publish()
                }
                data.optBoolean("cameraOff") -> {
                    peer.cameras.forEach { tiles.remove(it) }
                    peer.cameras.clear()
                    publish()
                }
                data.optBoolean("stopped") -> {
                    peer.streams.forEach { tiles.remove(it) }
                    peer.streams.clear()
                    publish()
                }
                data.has("description") -> {
                    val d = data.getJSONObject("description")
                    val type = d.getString("type")
                    val offerCollision = type == "offer" && (peer.makingOffer || pc.signalingState() != PeerConnection.SignalingState.STABLE)
                    peer.ignoreOffer = !peer.polite && offerCollision
                    if (peer.ignoreOffer) return
                    if (offerCollision) pc.setLocal(SessionDescription(SessionDescription.Type.ROLLBACK, ""))
                    // stereo, high-bitrate Opus for a screen's sound
                    val sdp = d.getString("sdp").replace(Regex("(a=fmtp:\\d+ [^\\r\\n]*useinbandfec=1)"), "$1;stereo=1;sprop-stereo=1;maxaveragebitrate=256000")
                    pc.setRemote(SessionDescription(SessionDescription.Type.fromCanonicalForm(type), sdp))
                    for (c in peer.inCandidates) pc.addIceCandidate(c)
                    peer.inCandidates.clear()
                    if (type == "offer") {
                        pc.setLocal()
                        sendDescription(peer)
                        if (peer.deferTracks) { // first offer answered: now ours can go
                            peer.deferTracks = false
                            addVoice(peer)
                            addScreen(peer)
                        }
                    }
                }
                data.has("candidate") -> {
                    val c = data.getJSONObject("candidate")
                    val cand = IceCandidate(c.optString("sdpMid", ""), c.optInt("sdpMLineIndex", 0), c.optString("candidate", ""))
                    if (cand.sdp.isEmpty()) return
                    if (pc.remoteDescription == null) peer.inCandidates.add(cand) else pc.addIceCandidate(cand)
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "signal from $from: ${e.message}")
        }
    }

    private fun retitle(t: Tile, peer: Peer) = Tile(t.key, t.peerKey, if (t.camera) "${peer.name} (camera)" else peer.name, t.camera).also {
        it.video = t.video
        it.audio = t.audio
    }

    private fun closePeer(p: Peer) {
        if (peers[p.key] !== p) return
        peers.remove(p.key)
        p.cid?.let { micOwners.remove(it) }
        micOwners.entries.removeAll { it.value == p.key }
        if (micForKey == p.key) {
            micForKey = null
            micForName = ""
            leaveVoiceNow()
        }
        (p.streams + p.cameras).forEach { tiles.remove(it) }
        p.voiceIn = null
        try { p.dc?.close() } catch (e: Exception) {}
        p.pc.close()
        publish()
        // the screen may still be drawing its picture: let go of it in a moment
        scope.launch {
            delay(3000)
            try { p.pc.dispose() } catch (e: Exception) {}
        }
    }

    private fun dropOrphan(p: Peer, replaced: Boolean = false) {
        if (peers[p.key] !== p) return
        closePeer(p)
        if (replaced) return
        scope.launch {
            delay(5000)
            val back = p.cid != null && peers.values.any { !it.orphan && it.cid == p.cid }
            if (!back && p.name != "…") notice("${p.name} left")
        }
    }

    // ---------------------------------------------------------------------------------------
    // what arrives: their voice, screens, cameras

    private fun onTrack(peer: Peer, track: MediaStreamTrack, streamId: String) {
        if (peers[peer.key] !== peer) return
        when {
            streamId.startsWith(VOICE) -> {
                if (track is AudioTrack) {
                    peer.voiceIn = track
                    applyVolumes()
                }
            }
            else -> {
                val camera = streamId.startsWith(CAMERA)
                val set = if (camera) peer.cameras else peer.streams
                if (streamId !in set) {
                    set.add(streamId)
                    notice(if (camera) "${peer.name} turned their camera on" else "${peer.name} started sharing")
                }
                val tile = tiles.getOrPut(streamId) { Tile(streamId, peer.key, if (camera) "${peer.name} (camera)" else peer.name, camera) }
                when (track) {
                    is VideoTrack -> tile.video = track
                    is AudioTrack -> tile.audio = track
                }
                applyVolumes()
                publish()
            }
        }
    }

    private fun trackGone(peer: Peer, trackId: String) {
        if (peer.voiceIn?.let { idOf(it) } == trackId) peer.voiceIn = null
        for (t in tiles.values.toList()) {
            if (t.video?.let { idOf(it) } == trackId) t.video = null
            if (t.audio?.let { idOf(it) } == trackId) t.audio = null
            if (t.video == null && t.audio == null && t.peerKey == peer.key) {
                tiles.remove(t.key)
                peer.streams.remove(t.key)
                peer.cameras.remove(t.key)
            }
        }
        publish()
    }

    private fun idOf(t: MediaStreamTrack) = try { t.id() } catch (e: Exception) { null }

    // ---------------------------------------------------------------------------------------
    // volumes

    /** Someone's screen: 0–2 (1 is 100%), like the website's VLC-style wedge. */
    fun setVolume(tileKey: String, level: Float) = scope.launch {
        volumes[tileKey] = level.coerceIn(0f, 2f)
        mutedScreens.remove(tileKey)
        applyVolumes()
        publish()
    }

    fun toggleScreenMute(tileKey: String) = scope.launch {
        if (!mutedScreens.add(tileKey)) mutedScreens.remove(tileKey)
        if ((volumes[tileKey] ?: 1f) == 0f) volumes[tileKey] = 1f
        applyVolumes()
        publish()
    }

    private fun applyVolumes() {
        val silent = micForKey != null
        for (t in tiles.values) {
            val level = if (silent || t.key in mutedScreens) 0f else volumes[t.key] ?: 1f
            // up to 100%: cubic (halfway sounds half as loud); above it, straight up to twice
            val gain = if (level <= 1f) level * level * level else level
            try { t.audio?.setVolume(gain.toDouble()) } catch (e: Exception) {}
        }
        // voices: heard while we're in voice and not deafened (muted when acting as phone mic)
        for (p in peers.values) {
            try { p.voiceIn?.setVolume(if (!silent && me.on && !me.deaf) 1.0 else 0.0) } catch (e: Exception) {}
        }
    }

    // ---------------------------------------------------------------------------------------
    // the chat channel: messages, voice state, who's who

    private fun setupChannel(peer: Peer, dc: DataChannel) {
        peer.dc = dc
        dc.registerObserver(object : DataChannel.Observer {
            override fun onBufferedAmountChange(previous: Long) {}
            override fun onStateChange() {
                val st = dc.state()
                scope.launch {
                    if (st == DataChannel.State.OPEN) syncHistory(peer)
                    if (st == DataChannel.State.CLOSED && peer.orphan) dropOrphan(peer)
                }
            }

            override fun onMessage(buffer: DataChannel.Buffer) {
                if (buffer.binary) return // file data: not on the phone yet
                val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
                val m = try { JSONObject(String(bytes, Charsets.UTF_8)) } catch (e: Exception) { return }
                scope.launch { onChannel(peer, m) }
            }
        })
        if (dc.state() == DataChannel.State.OPEN) syncHistory(peer)
    }

    private fun dcSend(peer: Peer, m: JSONObject) {
        val dc = peer.dc ?: return
        if (dc.state() != DataChannel.State.OPEN) return
        dc.send(DataChannel.Buffer(ByteBuffer.wrap(m.toString().toByteArray(Charsets.UTF_8)), false))
    }

    private fun syncHistory(peer: Peer) {
        for (m in chat) if (!m.system) dcSend(peer, chatJson(m))
        dcSend(peer, voiceJson())
        if (myAvatar.isNotEmpty()) dcSend(peer, JSONObject().put("type", "avatar").put("data", myAvatar))
        friendCode?.let { dcSend(peer, JSONObject().put("type", "id").put("code", it)) }
    }

    private fun voiceJson() = JSONObject().put("type", "voice").put("on", me.on && micForKey == null).put("muted", me.muted).put("deaf", me.deaf)

    private fun onChannel(peer: Peer, m: JSONObject) {
        when (m.optString("type")) {
            "chat" -> addChat(m)
            "sync" -> syncHistory(peer)
            "avatar" -> {
                val bmp = avatarBitmap(m.optString("data"))
                if (peer.name == "…") return
                if (bmp != null) avatars[peer.name] = bmp else avatars.remove(peer.name)
                publish()
            }
            "voice" -> {
                val st = VoiceState(m.optBoolean("on"), m.optBoolean("muted"), m.optBoolean("deaf"))
                val k = peer.cid ?: peer.key
                val was = voiceSeen[k]
                if (was != null && was != st.on) notice("${peer.name} ${if (st.on) "joined" else "left"} voice")
                voiceSeen[k] = st.on
                peer.voice = st
                publish()
            }
            "micReject" -> {
                micError = "Invalid security code."
                publish()
            }
            "micBound" -> {
                val micCid = m.optString("micCid")
                if (micCid.isEmpty()) return
                micOwners[micCid] = peer.key
                if (micCid == cid) {
                    micForKey = peer.key
                    micForName = peer.name
                    micError = ""
                    peer.voiceSender?.let { try { peer.pc.removeTrack(it) } catch (e: Exception) {} }
                    peer.voiceSender = null
                    joinVoiceNow()
                    applyVolumes()
                    announceVoice()
                    onPhoneMicBound?.invoke()
                    system("Acting as ${peer.name}'s microphone.")
                }
                publish()
            }
            "micUnbound" -> {
                peer.cid?.let { micOwners.remove(it) }
                micOwners.entries.removeAll { it.value == peer.key }
                if (micForKey == peer.key) {
                    micForKey = null
                    micForName = ""
                    leaveVoiceNow()
                    system("${peer.name} disconnected your microphone.")
                }
                publish()
            }
            "micControl" -> {
                if (micForKey == peer.key) {
                    val muted = m.optBoolean("muted", false)
                    me = me.copy(muted = muted)
                    micTrack?.setEnabled(!muted)
                    announceVoice()
                }
            }
        }
    }

    private fun chatJson(m: ChatLine): JSONObject {
        val o = JSONObject().put("type", "chat").put("id", m.id).put("ts", m.ts).put("name", m.name).put("text", m.text)
        if (m.replyName != null) o.put("reply", JSONObject().put("id", "").put("name", m.replyName).put("text", m.replyText ?: ""))
        return o
    }

    private fun addChat(m: JSONObject) {
        val id = m.optString("id").take(64)
        if (id.isEmpty() || !seen.add(id)) return
        val reply = m.optJSONObject("reply")
        chat.add(
            ChatLine(
                id, m.optLong("ts", System.currentTimeMillis()), m.optString("name", "anon").take(32), m.optString("text").take(2000),
                replyName = reply?.optString("name")?.take(32), replyText = reply?.optString("text")?.take(100),
            ),
        )
        chat.sortBy { it.ts }
        while (chat.size > 500) chat.removeAt(0)
        saveHistory()
        publish()
    }

    /** Our new picture ("" for none): everyone in the room sees it now. */
    fun setAvatar(data: String) = scope.launch {
        myAvatar = data
        for (p in peers.values) dcSend(p, JSONObject().put("type", "avatar").put("data", data))
        publish()
    }

    fun sendChat(text: String) = scope.launch {
        val t = text.trim().take(2000)
        if (t.isEmpty()) return@launch
        val m = ChatLine(UUID.randomUUID().toString(), System.currentTimeMillis(), myName, t)
        seen.add(m.id)
        chat.add(m)
        saveHistory()
        for (p in peers.values) dcSend(p, chatJson(m))
        publish()
    }

    private fun system(text: String) {
        chat.add(ChatLine(UUID.randomUUID().toString(), System.currentTimeMillis(), "", text, system = true))
        publish()
    }

    private fun notice(text: String) = system(text)

    // this room's chat from before, kept on the phone (as the website and the desktop app do)
    private val historyFile get() = File(File(ctx.filesDir, "history").apply { mkdirs() }, "${keys.id}.json")

    private fun loadHistory() {
        try {
            val list = JSONArray(historyFile.readText())
            for (i in 0 until list.length()) addChat(list.getJSONObject(i).put("type", "chat"))
        } catch (e: Exception) {}
    }

    private fun saveHistory() {
        try {
            val list = JSONArray()
            chat.filter { !it.system }.takeLast(500).forEach { list.put(chatJson(it)) }
            historyFile.writeText(list.toString())
        } catch (e: Exception) {}
    }

    // ---------------------------------------------------------------------------------------
    // voice

    fun joinVoice() = scope.launch { joinVoiceNow() }

    private fun joinVoiceNow() {
        if (me.on || closed) return
        val constraints = MediaConstraints().apply {
            mandatory.add(MediaConstraints.KeyValuePair("googEchoCancellation", "true"))
            mandatory.add(MediaConstraints.KeyValuePair("googNoiseSuppression", "true"))
            mandatory.add(MediaConstraints.KeyValuePair("googAutoGainControl", "true"))
        }
        micSource = Rtc.factory.createAudioSource(constraints)
        micTrack = Rtc.factory.createAudioTrack("mic-${UUID.randomUUID()}", micSource)
        micStream = VOICE + UUID.randomUUID()
        me = me.copy(on = true)
        micTrack?.setEnabled(!(me.muted || me.deaf))
        for (p in peers.values) if (!p.deferTracks) addVoice(p)
        if (micForKey == null) system("You joined voice.")
        announceVoice()
    }

    fun leaveVoice() = scope.launch { leaveVoiceNow() }

    private fun leaveVoiceNow() {
        if (!me.on) return
        for (p in peers.values) {
            p.voiceSender?.let { try { p.pc.removeTrack(it) } catch (e: Exception) {} }
            p.voiceSender = null
        }
        micTrack?.dispose()
        micSource?.dispose()
        micTrack = null
        micSource = null
        me = me.copy(on = false)
        if (micForKey == null) system("You left voice.")
        announceVoice()
    }

    fun requestPhoneMic(peerKey: String, code: String, onBound: () -> Unit = {}) = scope.launch {
        val clean = code.trim().uppercase()
        if (clean.length != 6) {
            micError = "Enter the 6-character security code."
            publish()
            return@launch
        }
        val target = peers[peerKey] ?: run {
            micError = "That person left the room."
            publish()
            return@launch
        }
        micError = ""
        onPhoneMicBound = onBound
        dcSend(target, JSONObject().put("type", "micRequest").put("code", clean))
        publish()
    }

    fun stopPhoneMic(onStopped: () -> Unit = {}) = scope.launch {
        val targetKey = micForKey ?: return@launch
        peers[targetKey]?.let { dcSend(it, JSONObject().put("type", "micUnbound")) }
        micOwners.remove(cid)
        micForKey = null
        micForName = ""
        leaveVoiceNow()
        system("Disconnected phone microphone.")
        onStopped()
        publish()
    }

    fun clearMicError() = scope.launch {
        if (micError.isNotEmpty()) {
            micError = ""
            publish()
        }
    }

    fun setMuted(muted: Boolean) = scope.launch {
        me = me.copy(muted = muted, deaf = if (!muted) false else me.deaf)
        micTrack?.setEnabled(!(me.muted || me.deaf))
        micForKey?.let { key ->
            peers[key]?.let { dcSend(it, JSONObject().put("type", "micControl").put("muted", me.muted)) }
        }
        announceVoice()
    }

    fun setDeaf(deaf: Boolean) = scope.launch {
        me = me.copy(deaf = deaf)
        micTrack?.setEnabled(!(me.muted || me.deaf))
        announceVoice()
    }

    private fun addVoice(p: Peer) {
        val track = micTrack ?: return
        if (p.voiceSender != null || p.orphan || p.key == micForKey) return
        val init = RtpTransceiver.RtpTransceiverInit(RtpTransceiver.RtpTransceiverDirection.SEND_ONLY, listOf(micStream))
        p.voiceSender = p.pc.addTransceiver(track, init).sender
    }

    private fun announceVoice() {
        applyVolumes()
        for (p in peers.values) dcSend(p, voiceJson())
        publish()
    }

    // ---------------------------------------------------------------------------------------
    // sharing our screen

    /** `permission`: what the screen-capture prompt gave back (MediaProjection's result data). */
    fun startShare(permission: Intent, width: Int, height: Int, onStopped: () -> Unit) = scope.launch {
        if (screenTrack != null || closed) return@launch
        val helper = SurfaceTextureHelper.create("screen", Rtc.egl.eglBaseContext)
        val source = Rtc.factory.createVideoSource(true)
        val cap = ScreenCapturerAndroid(permission, object : MediaProjection.Callback() {
            override fun onStop() {
                scope.launch { stopShareNow() }
                onStopped()
            }
        })
        try {
            cap.initialize(helper, ctx, source.capturerObserver)
            cap.startCapture(width, height, 30)
        } catch (e: Exception) {
            Log.w(TAG, "screen: ${e.message}")
            system("Could not share the screen: ${e.message}")
            helper.dispose()
            source.dispose()
            onStopped()
            return@launch
        }
        screenHelper = helper
        screenSource = source
        capturer = cap
        screenStream = UUID.randomUUID().toString()
        screenTrack = Rtc.factory.createVideoTrack("screen-${UUID.randomUUID()}", source)
        for (p in peers.values) if (!p.deferTracks) addScreen(p)
        publish()
    }

    private fun addScreen(p: Peer) {
        val track = screenTrack ?: return
        if (p.screenSender != null || p.orphan) return
        val encoding = RtpParameters.Encoding(null, true, null).apply {
            maxBitrateBps = 6_000_000
            maxFramerate = 30
        }
        val init = RtpTransceiver.RtpTransceiverInit(RtpTransceiver.RtpTransceiverDirection.SEND_ONLY, listOf(screenStream), listOf(encoding))
        p.screenSender = p.pc.addTransceiver(track, init).sender
    }

    fun stopShare() = scope.launch { stopShareNow() }

    private fun stopShareNow() {
        if (screenTrack == null) return
        for (p in peers.values) {
            p.screenSender?.let { try { p.pc.removeTrack(it) } catch (e: Exception) {} }
            p.screenSender = null
            send(p, JSONObject().put("stopped", true))
        }
        try { capturer?.stopCapture() } catch (e: Exception) {}
        capturer?.dispose()
        screenTrack?.dispose()
        screenSource?.dispose()
        screenHelper?.dispose()
        capturer = null
        screenTrack = null
        screenSource = null
        screenHelper = null
        publish()
    }

    // ---------------------------------------------------------------------------------------

    fun leave() {
        scope.launch {
            closed = true
            micForKey?.let { key -> peers[key]?.let { dcSend(it, JSONObject().put("type", "micUnbound")) } }
            stopShareNow()
            if (me.on) {
                micTrack?.dispose()
                micSource?.dispose()
            }
            for (p in peers.values.toList()) {
                try { p.dc?.close() } catch (e: Exception) {}
                p.pc.close()
            }
            ws?.close(1000, "bye")
            delay(500)
            for (p in peers.values) try { p.pc.dispose() } catch (e: Exception) {}
            peers.clear()
            incoming.close()
            scope.cancel()
            thread.shutdown()
        }
    }

    private fun update(status: String? = null) {
        if (status != null) _state.value = _state.value.copy(status = status)
        publish()
    }

    private fun publish() {
        val members = ArrayList<Member>()
        members.add(Member("me", myName, true, me, screenTrack != null, true))
        for (p in peers.values) {
            if (p.name == "…") continue
            if (p.cid != null && p.cid in micOwners) continue
            members.add(
                Member(
                    p.key, p.name, false, p.voice, p.streams.isNotEmpty(),
                    p.connection == PeerConnection.PeerConnectionState.CONNECTED,
                ),
            )
        }
        val s = _state.value
        _state.value = s.copy(
            joined = joined,
            members = members,
            tiles = tiles.values.toList(),
            chat = chat.toList(),
            voice = me,
            sharing = screenTrack != null,
            volumes = HashMap(volumes),
            muted = HashSet(mutedScreens),
            avatars = HashMap(avatars).also { a -> avatarBitmap(myAvatar)?.let { a[myName] = it } ?: a.remove(myName) },
            micForKey = micForKey,
            micForName = micForName,
            micError = micError,
            version = s.version + 1,
        )
    }
}

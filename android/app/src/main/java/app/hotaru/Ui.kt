package app.hotaru

import androidx.annotation.DrawableRes
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.delay
import org.webrtc.RendererCommon
import org.webrtc.SurfaceViewRenderer
import org.webrtc.VideoTrack
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** Buttons as on the desktop: small corners, not pills. */
val Square = RoundedCornerShape(4.dp)

// The look of the desktop app's dark theme.
object C {
    val bg = Color(0xFF1B1B1B)
    val panel = Color(0xFF222222)
    val panel2 = Color(0xFF2A2A2A)
    val line = Color(0xFF363636)
    val text = Color(0xFFDCDCDC)
    val dim = Color(0xFF8E8E8E)
    val accent = Color(0xFFF2B631)
    val onAccent = Color(0xFF1B1B1B)
    val danger = Color(0xFFE05252)
    val ok = Color(0xFF4CAF6A)
    val stage = Color(0xFF111111)
}

@Composable
fun HotaruTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = darkColorScheme(
            primary = C.accent, onPrimary = C.onAccent, background = C.bg, surface = C.bg, onSurface = C.text,
            onBackground = C.text, outline = C.line, error = C.danger,
        ),
    ) {
        Surface(color = C.bg, modifier = Modifier.fillMaxSize()) { content() }
    }
}

@Composable
fun Ic(@DrawableRes id: Int, tint: Color = C.text, size: Int = 20) =
    Icon(painterResource(id), contentDescription = null, tint = tint, modifier = Modifier.size(size.dp))

@Composable
private fun Field(
    value: String, onChange: (String) -> Unit, placeholder: String, modifier: Modifier = Modifier, send: Boolean = false,
    trailing: (@Composable () -> Unit)? = null, onDone: () -> Unit = {},
) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        placeholder = { Text(placeholder, color = C.dim) },
        singleLine = true,
        trailingIcon = trailing,
        keyboardOptions = KeyboardOptions(imeAction = if (send) ImeAction.Send else ImeAction.Done),
        keyboardActions = KeyboardActions(onDone = { onDone() }, onSend = { onDone() }),
        colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = C.accent, unfocusedBorderColor = C.line, cursorColor = C.accent),
        modifier = modifier,
    )
}

// ---------------------------------------------------------------------------------------------
// home: our name (the first time), our rooms, and a new one

@Composable
fun HomeScreen(prefs: Prefs, onJoin: (RoomLink, String?) -> Unit) {
    var name by remember { mutableStateOf(prefs.name) }
    var asking by remember { mutableStateOf(prefs.name.isEmpty()) }
    var rooms by remember { mutableStateOf(prefs.rooms()) }
    var text by remember { mutableStateOf("") }
    var error by remember { mutableStateOf("") }

    Column(Modifier.fillMaxSize().systemBarsPadding().imePadding().padding(16.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("hotaru", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = C.text, modifier = Modifier.weight(1f))
            if (!asking) {
                Avatar(prefs.name, avatarBitmap(App.avatar), 28)
                Spacer(Modifier.width(8.dp))
                Text(prefs.name, color = C.dim)
                IconButton(onClick = { App.settings = true }) { Ic(R.drawable.ic_settings) }
            }
        }
        UpdateBar()
        Spacer(Modifier.height(16.dp))
        if (asking) {
            Text("What should people call you?", color = C.text, fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.height(8.dp))
            val done = {
                if (name.isNotBlank()) {
                    prefs.name = name
                    asking = false
                }
            }
            Field(name, { name = it.take(32) }, "Your name", Modifier.fillMaxWidth(), onDone = done)
            Spacer(Modifier.height(8.dp))
            Button(shape = Square, onClick = done, enabled = name.isNotBlank(), modifier = Modifier.fillMaxWidth()) { Text("Continue") }
            return@Column
        }
        Text("NEW ROOM, OR A LINK A FRIEND SENT", color = C.dim, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
        Spacer(Modifier.height(6.dp))
        val go = {
            val t = text.trim()
            val link = if (t.contains('#') || t.startsWith("http")) parseLink(t) else if (t.isNotEmpty()) newRoom(t) else null
            if (link == null) error = "That's not a room link." else {
                error = ""
                text = ""
                onJoin(link, null)
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Field(text, { text = it; error = "" }, "Room name or link", Modifier.weight(1f), onDone = go)
            Spacer(Modifier.width(8.dp))
            Button(shape = Square, onClick = go, enabled = text.isNotBlank()) { Text("Go") }
        }
        if (error.isNotEmpty()) Text(error, color = C.danger, fontSize = 12.sp)
        Spacer(Modifier.height(20.dp))
        Text("ROOMS", color = C.dim, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
        Spacer(Modifier.height(6.dp))
        if (rooms.isEmpty()) Text("No rooms yet. Type a name above to create one, or paste a link a friend sent you.", color = C.dim, fontSize = 13.sp)
        LazyColumn(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            items(rooms, key = { it.link }) { r ->
                Row(
                    Modifier.fillMaxWidth().clip(RoundedCornerShape(4.dp)).background(C.panel)
                        .clickable { parseLink(r.link)?.let { onJoin(it, null) } }.padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text(r.label.ifEmpty { "room" }, color = C.text)
                        Text(ago(r.at), color = C.dim, fontSize = 11.sp)
                    }
                    IconButton(onClick = { prefs.forget(r.link); rooms = prefs.rooms() }) { Ic(R.drawable.ic_x, C.dim, 16) }
                }
            }
        }
    }
}

private fun ago(at: Long): String {
    val m = ((System.currentTimeMillis() - at) / 60000).coerceAtLeast(0)
    return when {
        m < 1 -> "just now"
        m < 60 -> "$m min ago"
        m < 1440 -> "${m / 60} h ago"
        else -> "${m / 1440} d ago"
    }
}

// ---------------------------------------------------------------------------------------------
// a room

class RoomActions(
    val leave: () -> Unit,
    val joinVoice: () -> Unit,
    val leaveVoice: () -> Unit,
    val share: () -> Unit,
    val stopShare: () -> Unit,
    val copyLink: () -> Unit,
    val useAsMic: (peerKey: String, code: String) -> Unit,
    val stopPhoneMic: () -> Unit,
)

@Composable
fun RoomScreen(room: Room, actions: RoomActions) {
    val s by room.state.collectAsState()
    var full by remember { mutableStateOf<String?>(null) }
    var copied by remember { mutableStateOf(false) }
    var micTarget by remember { mutableStateOf<Member?>(null) }
    var micCode by remember { mutableStateOf("") }
    LaunchedEffect(copied) { if (copied) { delay(1500); copied = false } }
    LaunchedEffect(s.micForKey) {
        if (s.micForKey != null) {
            micTarget = null
            micCode = ""
        }
    }

    Column(Modifier.fillMaxSize().systemBarsPadding().imePadding()) {
        // title bar
        Row(Modifier.fillMaxWidth().background(C.panel).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = actions.leave) { Ic(R.drawable.ic_leave, C.danger) }
            Column(Modifier.weight(1f)) {
                Text(s.label, color = C.text, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                val status = s.status.ifEmpty { "${s.members.size} in room" }
                Text(status, color = C.dim, fontSize = 11.sp)
            }
            IconButton(onClick = { actions.copyLink(); copied = true }) { Ic(if (copied) R.drawable.ic_check else R.drawable.ic_link, if (copied) C.ok else C.text) }
            IconButton(onClick = { App.settings = true }) { Ic(R.drawable.ic_settings) }
        }
        UpdateBar()
        // screens
        Box(Modifier.fillMaxWidth().weight(1.2f).background(C.stage)) {
            if (s.tiles.isEmpty()) {
                Text(
                    if (s.sharing) "You're sharing your screen." else "Nobody is sharing yet.",
                    color = C.dim, modifier = Modifier.align(Alignment.Center),
                )
            } else {
                LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    items(s.tiles, key = { it.key }) { t -> TileView(t, s, room, onFull = { full = t.key }) }
                    if (s.sharing) item { Text("You're sharing your screen.", color = C.dim, modifier = Modifier.padding(8.dp)) }
                }
            }
        }
        // who's here (tap another member to use this phone as their microphone)
        LazyRow(Modifier.fillMaxWidth().background(C.panel).padding(horizontal = 6.dp, vertical = 4.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            items(s.members, key = { it.key }) { m ->
                MemberChip(
                    m, s.avatars[m.name],
                    onClick = if (!m.me && s.micForKey == null) ({
                        room.clearMicError()
                        micCode = ""
                        micTarget = m
                    }) else null,
                )
            }
        }
        // chat
        ChatView(s.chat, s.avatars, Modifier.weight(1f))
        var msg by remember { mutableStateOf("") }
        val send = { room.sendChat(msg); msg = "" }
        Row(Modifier.fillMaxWidth().padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Field(
                msg, { msg = it.take(2000) }, "Message", Modifier.weight(1f), send = true, onDone = send,
                trailing = { IconButton(onClick = send, enabled = msg.isNotBlank()) { Ic(R.drawable.ic_send, if (msg.isNotBlank()) C.accent else C.dim) } },
            )
        }
        // voice and sharing (or active phone-mic bar)
        if (s.micForKey != null) {
            Row(
                Modifier.fillMaxWidth().background(C.panel).padding(6.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val v = s.voice
                ControlButton(if (v.muted) R.drawable.ic_mic_off else R.drawable.ic_mic, on = v.muted) { room.setMuted(!v.muted) }
                Column(Modifier.weight(1f)) {
                    Text("Microphone for ${s.micForName}", color = C.accent, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(if (v.muted) "Muted" else "Live · speaker muted", color = C.dim, fontSize = 11.sp)
                }
                OutlinedButton(
                    shape = Square,
                    onClick = actions.stopPhoneMic,
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = C.danger),
                ) { Text("Disconnect") }
            }
        } else {
            val remoteMembers = s.members.filter { !it.me }
            Row(Modifier.fillMaxWidth().background(C.panel).padding(6.dp), horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                val v = s.voice
                ControlButton(if (v.muted || v.deaf) R.drawable.ic_mic_off else R.drawable.ic_mic, on = v.muted || v.deaf) { room.setMuted(!(v.muted || v.deaf)) }
                ControlButton(if (v.deaf) R.drawable.ic_headphones_off else R.drawable.ic_headphones, on = v.deaf) { room.setDeaf(!v.deaf) }
                ControlButton(R.drawable.ic_screen, on = s.sharing, onColor = C.accent) { if (s.sharing) actions.stopShare() else actions.share() }
                if (remoteMembers.isNotEmpty()) {
                    ControlButton(R.drawable.ic_phone, on = false, onColor = C.accent) {
                        room.clearMicError()
                        micCode = ""
                        micTarget = remoteMembers.first()
                    }
                }
                if (v.on) {
                    OutlinedButton(shape = Square, onClick = actions.leaveVoice, modifier = Modifier.weight(1f).height(44.dp), colors = ButtonDefaults.outlinedButtonColors(contentColor = C.danger)) { Text("Leave voice") }
                } else {
                    Button(shape = Square, onClick = actions.joinVoice, enabled = s.joined, modifier = Modifier.weight(1f).height(44.dp)) { Text("Join voice") }
                }
            }
        }
    }

    // security code pop-up to pair as another member's microphone
    micTarget?.let { target ->
        val remotes = s.members.filter { !it.me }
        Dialog(onDismissRequest = { micTarget = null; room.clearMicError() }) {
            Column(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(8.dp)).background(C.panel).border(1.dp, C.line, RoundedCornerShape(8.dp)).padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text("Use phone as ${target.name}'s microphone", color = C.text, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
                if (remotes.size > 1) {
                    LazyRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        items(remotes, key = { it.key }) { m ->
                            val selected = m.key == target.key
                            Text(
                                m.name,
                                color = if (selected) C.onAccent else C.text,
                                fontSize = 12.sp,
                                modifier = Modifier
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(if (selected) C.accent else C.panel2)
                                    .clickable { micTarget = m; room.clearMicError() }
                                    .padding(horizontal = 10.dp, vertical = 4.dp),
                            )
                        }
                    }
                }
                Text("Enter the 6-character security code shown on ${target.name}'s device.", color = C.dim, fontSize = 12.sp)
                val submit = { actions.useAsMic(target.key, micCode) }
                Field(
                    micCode,
                    { micCode = it.uppercase().filter { c -> c.isLetterOrDigit() }.take(6); room.clearMicError() },
                    "6-character code",
                    Modifier.fillMaxWidth(),
                    onDone = submit,
                )
                if (s.micError.isNotEmpty()) Text(s.micError, color = C.danger, fontSize = 12.sp)
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    OutlinedButton(shape = Square, onClick = { micTarget = null; room.clearMicError() }) { Text("Cancel") }
                    Spacer(Modifier.width(8.dp))
                    Button(shape = Square, onClick = submit, enabled = micCode.length == 6) { Text("Connect") }
                }
            }
        }
    }

    // one screen over everything (turn the phone for a bigger picture)
    full?.let { key ->
        val tile = s.tiles.firstOrNull { it.key == key }
        if (tile == null) full = null else Dialog(onDismissRequest = { full = null }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
            Box(Modifier.fillMaxSize().background(Color.Black).clickable { full = null }) {
                tile.video?.let { VideoView(it, Modifier.fillMaxSize()) }
                Box(Modifier.align(Alignment.BottomCenter).fillMaxWidth()) { TileControls(tile, s, room, onFull = { full = null }) }
            }
        }
    }
}

@Composable
private fun ControlButton(@DrawableRes icon: Int, on: Boolean, onColor: Color = C.danger, onClick: () -> Unit) {
    Box(
        Modifier.size(44.dp).clip(RoundedCornerShape(4.dp)).background(C.panel2).border(1.dp, if (on) onColor else C.line, RoundedCornerShape(4.dp)).clickable { onClick() },
        contentAlignment = Alignment.Center,
    ) { Ic(icon, if (on) onColor else C.text) }
}

@Composable
private fun MemberChip(m: Member, picture: android.graphics.Bitmap?, onClick: (() -> Unit)? = null) {
    val base = Modifier.clip(RoundedCornerShape(14.dp)).background(C.panel2)
    Row(
        (if (onClick != null) base.clickable(onClick = onClick) else base).padding(start = 3.dp, end = 8.dp, top = 3.dp, bottom = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box {
            Avatar(m.name, picture, 22)
            Box(Modifier.align(Alignment.BottomEnd).size(8.dp).clip(CircleShape).background(C.panel2).padding(1.dp).clip(CircleShape).background(if (m.connected) C.ok else C.dim))
        }
        Spacer(Modifier.width(6.dp))
        Text(if (m.me) "${m.name} (you)" else m.name, color = C.text, fontSize = 13.sp)
        if (m.voice.on) {
            Spacer(Modifier.width(4.dp))
            when {
                m.voice.deaf -> Ic(R.drawable.ic_headphones_off, C.danger, 13)
                m.voice.muted -> Ic(R.drawable.ic_mic_off, C.danger, 13)
                else -> Ic(R.drawable.ic_headphones, C.dim, 13)
            }
        }
        if (m.sharing) {
            Spacer(Modifier.width(4.dp))
            Ic(R.drawable.ic_screen, C.dim, 13)
        }
    }
}

@Composable
private fun TileView(t: Tile, s: RoomState, room: Room, onFull: () -> Unit) {
    Box(Modifier.fillMaxWidth().aspectRatio(16f / 9f).background(Color.Black)) {
        t.video?.let { VideoView(it, Modifier.fillMaxSize()) }
        Text(
            t.name, color = Color.White, fontSize = 12.sp,
            modifier = Modifier.padding(6.dp).background(Color(0xAA000000)).padding(horizontal = 6.dp, vertical = 1.dp),
        )
        Box(Modifier.align(Alignment.BottomCenter).fillMaxWidth()) { TileControls(t, s, room, onFull) }
    }
}

@Composable
private fun TileControls(t: Tile, s: RoomState, room: Room, onFull: () -> Unit) {
    val muted = t.key in s.muted
    val level = if (muted) 0f else s.volumes[t.key] ?: 1f
    Row(
        Modifier.fillMaxWidth().background(Brush.verticalGradient(listOf(Color.Transparent, Color(0xBB000000)))).padding(horizontal = 8.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (t.audio != null) {
            IconButton(onClick = { room.toggleScreenMute(t.key) }, modifier = Modifier.size(32.dp)) {
                Ic(if (level == 0f) R.drawable.ic_speaker_off else R.drawable.ic_speaker, Color.White, 18)
            }
            VolumeWedge(level) { room.setVolume(t.key, it) }
            Spacer(Modifier.width(8.dp))
            Text("${(level * 100).toInt()}%", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.clickable { room.setVolume(t.key, 1f) })
        }
        Spacer(Modifier.weight(1f))
        IconButton(onClick = onFull, modifier = Modifier.size(32.dp)) { Ic(R.drawable.ic_maximize, Color.White, 18) }
    }
}

/** Like VLC's: a wedge growing taller to the right, green to yellow to red; 0–200%, 100% in the middle. */
@Composable
fun VolumeWedge(level: Float, onChange: (Float) -> Unit) {
    val stick = { x: Float -> if (kotlin.math.abs(x - 1f) < 0.06f) 1f else x }
    Canvas(
        Modifier.width(90.dp).height(22.dp)
            .pointerInput(Unit) { detectTapGestures { onChange(stick((it.x / size.width).coerceIn(0f, 1f) * 2f)) } }
            .pointerInput(Unit) { detectHorizontalDragGestures { change, _ -> onChange(stick((change.position.x / size.width).coerceIn(0f, 1f) * 2f)) } },
    ) {
        val w = size.width
        val h = size.height
        val wedge = Path().apply {
            moveTo(0f, h)
            lineTo(w, h)
            lineTo(w, 0f)
            close()
        }
        drawPath(wedge, Color(0x33FFFFFF))
        clipRect(0f, 0f, w * (level / 2f).coerceIn(0f, 1f), h) {
            drawPath(
                wedge,
                Brush.horizontalGradient(
                    0f to Color(0xFF3FBF5F), 0.5f to Color(0xFFE6C84A), 0.75f to Color(0xFFE05A3A), 1f to Color(0xFFD8322C),
                    startX = 0f, endX = w,
                ),
            )
        }
    }
}

/** A video track drawn into the layout. */
@Composable
fun VideoView(track: VideoTrack, modifier: Modifier) {
    AndroidView(
        factory = { ctx ->
            SurfaceViewRenderer(ctx).apply {
                init(Rtc.egl.eglBaseContext, null)
                setScalingType(RendererCommon.ScalingType.SCALE_ASPECT_FIT)
                setEnableHardwareScaler(true)
            }
        },
        update = { v ->
            if (v.tag !== track) {
                (v.tag as? VideoTrack)?.let { try { it.removeSink(v) } catch (e: Exception) {} }
                try { track.addSink(v) } catch (e: Exception) {}
                v.tag = track
            }
        },
        onRelease = { v ->
            (v.tag as? VideoTrack)?.let { try { it.removeSink(v) } catch (e: Exception) {} }
            v.release()
        },
        modifier = modifier,
    )
}

@Composable
private fun ChatView(lines: List<ChatLine>, avatars: Map<String, android.graphics.Bitmap>, modifier: Modifier) {
    val list = rememberLazyListState()
    LaunchedEffect(lines.size) { if (lines.isNotEmpty()) list.scrollToItem(lines.size - 1) }
    val time = remember { SimpleDateFormat("HH:mm", Locale.getDefault()) }
    LazyColumn(modifier.fillMaxWidth().padding(horizontal = 8.dp), state = list, verticalArrangement = Arrangement.spacedBy(3.dp)) {
        items(lines, key = { it.id }) { m ->
            Row {
                Text(time.format(Date(m.ts)), color = C.dim, fontSize = 11.sp, modifier = Modifier.padding(top = 2.dp, end = 6.dp))
                if (m.system) {
                    Text(m.text, color = C.dim, fontSize = 13.sp, fontStyle = androidx.compose.ui.text.font.FontStyle.Italic)
                } else {
                    Column {
                        if (m.replyName != null) Text("↪ ${m.replyName}: ${m.replyText}", color = C.dim, fontSize = 11.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Avatar(m.name, avatars[m.name], 16)
                            Spacer(Modifier.width(5.dp))
                            Text(m.name, color = C.accent, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                            Spacer(Modifier.width(6.dp))
                            Text(m.text, color = C.text, fontSize = 13.sp)
                        }
                    }
                }
            }
        }
    }
}

/** Someone's picture, round; without one, their first letter. */
@Composable
fun Avatar(name: String, picture: android.graphics.Bitmap?, size: Int) {
    Box(Modifier.size(size.dp).clip(CircleShape).background(C.line), contentAlignment = Alignment.Center) {
        if (picture != null) {
            androidx.compose.foundation.Image(
                picture.asImageBitmap(), contentDescription = null, modifier = Modifier.fillMaxSize(),
                contentScale = androidx.compose.ui.layout.ContentScale.Crop,
            )
        } else {
            // exactly in the middle: no font padding, the line as tall as the letter
            val fs = (size * 0.45f).sp
            Text(
                name.take(1).uppercase(), color = C.text, fontWeight = FontWeight.SemiBold,
                style = androidx.compose.ui.text.TextStyle(
                    fontSize = fs, lineHeight = fs,
                    platformStyle = androidx.compose.ui.text.PlatformTextStyle(includeFontPadding = false),
                    lineHeightStyle = androidx.compose.ui.text.style.LineHeightStyle(
                        androidx.compose.ui.text.style.LineHeightStyle.Alignment.Center,
                        androidx.compose.ui.text.style.LineHeightStyle.Trim.Both,
                    ),
                ),
            )
        }
    }
}

class SettingsActions(val pickPicture: () -> Unit, val removePicture: () -> Unit, val rename: (String) -> Unit)

// ---------------------------------------------------------------------------------------------
// settings: our name and picture (as the desktop app's Profile)

@Composable
fun SettingsScreen(prefs: Prefs, actions: SettingsActions, onClose: () -> Unit) {
    val context = androidx.compose.ui.platform.LocalContext.current
    var name by remember { mutableStateOf(prefs.name) }
    var saved by remember { mutableStateOf(false) }
    LaunchedEffect(saved) { if (saved) { delay(1500); saved = false } }
    Column(Modifier.fillMaxSize().systemBarsPadding().imePadding().padding(16.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Settings", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = C.text, modifier = Modifier.weight(1f))
            IconButton(onClick = onClose) { Ic(R.drawable.ic_x) }
        }
        Spacer(Modifier.height(16.dp))
        Text("PROFILE PICTURE", color = C.dim, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
        Spacer(Modifier.height(8.dp))
        Row(verticalAlignment = Alignment.CenterVertically) {
            Avatar(prefs.name, avatarBitmap(App.avatar), 64)
            Spacer(Modifier.width(12.dp))
            Column {
                Button(shape = Square, onClick = actions.pickPicture) { Text(if (App.avatar.isEmpty()) "Choose a picture" else "Change picture") }
                if (App.avatar.isNotEmpty()) {
                    OutlinedButton(shape = Square, onClick = actions.removePicture, colors = ButtonDefaults.outlinedButtonColors(contentColor = C.danger)) { Text("Remove") }
                }
            }
        }
        Spacer(Modifier.height(20.dp))
        Text("NAME", color = C.dim, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
        Spacer(Modifier.height(8.dp))
        val save = {
            if (name.isNotBlank() && name.trim() != prefs.name) {
                actions.rename(name.trim())
                saved = true
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Field(name, { name = it.take(32) }, "Your name", Modifier.weight(1f), onDone = save)
            Spacer(Modifier.width(8.dp))
            Button(shape = Square, onClick = save, enabled = name.isNotBlank() && name.trim() != prefs.name) { Text(if (saved) "Saved" else "Save") }
        }
        if (App.room != null) Text("Saving joins the room again, under the new name.", color = C.dim, fontSize = 12.sp)
        Spacer(Modifier.height(20.dp))
        Text("VERSION", color = C.dim, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
        Spacer(Modifier.height(4.dp))
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("hotaru ${BuildConfig.VERSION_NAME}", color = C.text)
                if (Updater.status.isNotEmpty()) Text(Updater.status, color = C.dim, fontSize = 12.sp)
            }
            if (Updater.available != null) {
                Button(shape = Square, onClick = { Updater.install(context) }, enabled = Updater.progress == null) { Text("Update") }
            } else {
                OutlinedButton(shape = Square, onClick = { Updater.check(asked = true) }, enabled = !Updater.checking) { Text("Check for updates") }
            }
        }
        Updater.progress?.let { p ->
            Spacer(Modifier.height(8.dp))
            androidx.compose.material3.LinearProgressIndicator(progress = { p }, modifier = Modifier.fillMaxWidth(), color = C.accent, trackColor = C.line)
        }
    }
}

/** "hotaru 0.17.1 is out" with Update, or the download's progress: on the start screen and in rooms. */
@Composable
fun UpdateBar() {
    val release = Updater.available ?: return
    val context = androidx.compose.ui.platform.LocalContext.current
    Column(Modifier.fillMaxWidth().background(C.panel2).padding(horizontal = 12.dp, vertical = 6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("hotaru ${release.version} is out", color = C.text, fontSize = 14.sp, modifier = Modifier.weight(1f))
            Button(shape = Square, onClick = { Updater.install(context) }, enabled = Updater.progress == null) {
                Text(Updater.progress?.let { "${(it * 100).toInt()}%" } ?: "Update")
            }
        }
        Updater.progress?.let { p ->
            androidx.compose.material3.LinearProgressIndicator(progress = { p }, modifier = Modifier.fillMaxWidth(), color = C.accent, trackColor = C.line)
        }
        if (Updater.status.startsWith("Allow") || Updater.status.startsWith("Couldn't")) Text(Updater.status, color = C.dim, fontSize = 12.sp)
    }
}

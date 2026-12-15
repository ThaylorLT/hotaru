package app.hotaru

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.math.max
import kotlin.math.roundToInt

/** What lives as long as the app does (a room goes on while the screen turns, or the app is hidden). */
object App {
    var room by mutableStateOf<Room?>(null)
}

class MainActivity : ComponentActivity() {
    private lateinit var prefs: Prefs
    private var afterMic: (() -> Unit)? = null

    private val askMic = registerForActivityResult(ActivityResultContracts.RequestPermission()) { ok ->
        if (ok) afterMic?.invoke()
        afterMic = null
    }
    private val askNotifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) { }
    private val askScreen = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        val data = result.data
        val room = App.room
        if (result.resultCode != RESULT_OK || data == null || room == null) return@registerForActivityResult
        val (w, h) = captureSize()
        val inVoice = room.state.value.voice.on
        // the foreground service first (Android 14 refuses screen capture without it)
        CallService.update(this, mic = inVoice, screen = true) {
            room.startShare(data, w, h) {
                CallService.update(applicationContext, mic = room.state.value.voice.on, screen = false)
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        Rtc.init(this)
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        openLink(intent)
        setContent {
            HotaruTheme {
                val room = App.room
                if (room == null) {
                    HomeScreen(prefs, onJoin = { link, label -> join(link, label) })
                } else {
                    // back keeps the room going (as a call app does); leaving is the room's own button
                    BackHandler { moveTaskToBack(true) }
                    RoomScreen(
                        room,
                        actions = RoomActions(
                            leave = { leave() },
                            joinVoice = { joinVoice(room) },
                            leaveVoice = {
                                room.leaveVoice()
                                CallService.update(this, mic = false, screen = room.state.value.sharing)
                            },
                            share = { askScreen.launch(getSystemService(MediaProjectionManager::class.java).createScreenCaptureIntent()) },
                            stopShare = {
                                room.stopShare()
                                CallService.update(this, mic = room.state.value.voice.on, screen = false)
                            },
                            copyLink = {
                                val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                                cm.setPrimaryClip(ClipData.newPlainText("hotaru room", room.link.link))
                            },
                        ),
                    )
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openLink(intent)
    }

    /** A room link opened with hotaru (from a browser, a chat app…). */
    private fun openLink(intent: Intent?) {
        val text = intent?.dataString ?: return
        val link = parseLink(text) ?: return
        if (App.room?.link?.frag == link.frag) return
        join(link)
    }

    private fun join(link: RoomLink, label: String? = null) {
        if (prefs.name.isEmpty()) return // the home screen asks first
        App.room?.let { leave() }
        prefs.remember(link)
        Rtc.callAudio(this, true)
        val room = if (label != null) Room(applicationContext, link, prefs.name, label = label) else Room(applicationContext, link, prefs.name)
        room.start()
        App.room = room
    }

    private fun leave() {
        val room = App.room ?: return
        room.leave()
        App.room = null
        CallService.update(this, mic = false, screen = false)
        Rtc.callAudio(this, false)
    }

    private fun joinVoice(room: Room) {
        val go = {
            CallService.update(this, mic = true, screen = room.state.value.sharing) { room.joinVoice() }
        }
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) go()
        else {
            afterMic = go
            askMic.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    /** The phone's screen, its long side at most 1280 (sharp enough, and easy on the phone). */
    private fun captureSize(): Pair<Int, Int> {
        val m = resources.displayMetrics
        val (w, h) = m.widthPixels to m.heightPixels
        val scale = minOf(1.0, 1280.0 / max(w, h))
        // even sizes: encoders want them
        return ((w * scale / 2).roundToInt() * 2) to ((h * scale / 2).roundToInt() * 2)
    }
}

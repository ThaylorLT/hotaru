package app.hotaru

import android.content.Context
import android.media.AudioManager
import kotlinx.coroutines.suspendCancellableCoroutine
import org.webrtc.DefaultVideoDecoderFactory
import org.webrtc.DefaultVideoEncoderFactory
import org.webrtc.EglBase
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.audio.JavaAudioDeviceModule
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** WebRTC for the whole app: one factory, one EGL context (decoding and drawing video share it). */
object Rtc {
    lateinit var egl: EglBase
        private set
    lateinit var factory: PeerConnectionFactory
        private set
    private var ready = false

    fun init(ctx: Context) {
        if (ready) return
        val app = ctx.applicationContext
        PeerConnectionFactory.initialize(PeerConnectionFactory.InitializationOptions.builder(app).createInitializationOptions())
        egl = EglBase.create()
        val adm = JavaAudioDeviceModule.builder(app)
            .setUseHardwareAcousticEchoCanceler(true)
            .setUseHardwareNoiseSuppressor(true)
            .setUseStereoOutput(true) // a screen's sound is stereo
            .createAudioDeviceModule()
        factory = PeerConnectionFactory.builder()
            .setAudioDeviceModule(adm)
            // H.264 constrained baseline when it's chosen (what Firefox and the desktop app expect), VP8 too
            .setVideoEncoderFactory(DefaultVideoEncoderFactory(egl.eglBaseContext, true, false))
            .setVideoDecoderFactory(DefaultVideoDecoderFactory(egl.eglBaseContext))
            .createPeerConnectionFactory()
        ready = true
    }

    /** Sound as in a call (echo cancelling works), from the loudspeaker, while we're in a room. */
    fun callAudio(ctx: Context, on: Boolean) {
        val am = ctx.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        am.mode = if (on) AudioManager.MODE_IN_COMMUNICATION else AudioManager.MODE_NORMAL
        @Suppress("DEPRECATION")
        am.isSpeakerphoneOn = on
    }
}

private fun sdpObserver(done: (Result<SessionDescription?>) -> Unit) = object : SdpObserver {
    override fun onCreateSuccess(desc: SessionDescription?) = done(Result.success(desc))
    override fun onSetSuccess() = done(Result.success(null))
    override fun onCreateFailure(error: String?) = done(Result.failure(Exception(error)))
    override fun onSetFailure(error: String?) = done(Result.failure(Exception(error)))
}

/** setLocalDescription: the given one, or (null) the offer/answer this moment calls for. */
suspend fun PeerConnection.setLocal(desc: SessionDescription? = null) = suspendCancellableCoroutine { c ->
    val obs = sdpObserver { r -> r.fold({ c.resume(Unit) }, { c.resumeWithException(it) }) }
    if (desc == null) setLocalDescription(obs) else setLocalDescription(obs, desc)
}

suspend fun PeerConnection.setRemote(desc: SessionDescription) = suspendCancellableCoroutine { c ->
    setRemoteDescription(sdpObserver { r -> r.fold({ c.resume(Unit) }, { c.resumeWithException(it) }) }, desc)
}

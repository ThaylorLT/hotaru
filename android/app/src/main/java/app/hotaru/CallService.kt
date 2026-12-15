package app.hotaru

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Keeps hotaru going while it's out of sight: Android only lets an app use the microphone, or
 * capture the screen, from the background while a notification says so. Started for voice and for
 * sharing, with the kinds it needs right now; stopped when neither is on.
 */
class CallService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val mic = intent?.getBooleanExtra("mic", false) ?: false
        val screen = intent?.getBooleanExtra("screen", false) ?: false
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel("call", "In a room", NotificationManager.IMPORTANCE_LOW))
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val text = when {
            screen && mic -> "Sharing your screen, in voice"
            screen -> "Sharing your screen"
            else -> "In voice"
        }
        val n = Notification.Builder(this, "call")
            .setContentTitle("hotaru")
            .setContentText(text)
            .setSmallIcon(R.drawable.ic_mic)
            .setContentIntent(open)
            .setOngoing(true)
            .build()
        var types = 0
        if (mic) types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        if (screen) types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && types != 0) startForeground(1, n, types) else startForeground(1, n)
        // the screen can be captured from now on (Android 14 wants this order)
        started?.invoke()
        started = null
        return START_NOT_STICKY
    }

    companion object {
        private var started: (() -> Unit)? = null

        /** Start (or change) it; `then` runs once it's in the foreground. Neither: it stops. */
        fun update(ctx: Context, mic: Boolean, screen: Boolean, then: (() -> Unit)? = null) {
            val intent = Intent(ctx, CallService::class.java).putExtra("mic", mic).putExtra("screen", screen)
            if (!mic && !screen) {
                ctx.stopService(intent)
                then?.invoke()
                return
            }
            started = then
            ctx.startForegroundService(intent)
        }
    }
}

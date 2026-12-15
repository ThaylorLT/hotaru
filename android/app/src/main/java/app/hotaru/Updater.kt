package app.hotaru

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.FileProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject
import java.io.File

// Updates, from the GitHub release the desktop app updates from too: the newest release's
// hotaru-android-<version>.apk. Android doesn't let an app update itself quietly: we download it
// and hand it to Android's installer, which asks "Update this app?".

data class Release(val version: String, val url: String, val size: Long)

object Updater {
    private const val LATEST = "https://api.github.com/repos/kleemxnn/hotaru/releases/latest"
    private val http = OkHttpClient()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    /** a newer release, once we've seen one */
    var available by mutableStateOf<Release?>(null)
        private set
    /** 0–1 while downloading it */
    var progress by mutableStateOf<Float?>(null)
        private set
    /** how the last check (or download) went, for Settings */
    var status by mutableStateOf("")
        private set
    var checking by mutableStateOf(false)
        private set

    /** Look for a newer release (`asked`: from the button, so say how it went). */
    fun check(asked: Boolean = false) {
        if (checking) return
        checking = true
        if (asked) status = "Looking for a newer release…"
        scope.launch {
            try {
                val release = withContext(Dispatchers.IO) { latest() }
                if (release != null && newer(release.version, BuildConfig.VERSION_NAME)) {
                    available = release
                    status = "hotaru ${release.version} is out."
                } else {
                    available = null
                    status = if (asked) "You have the newest version." else ""
                }
            } catch (e: Exception) {
                status = if (asked) "Couldn't check: ${e.message ?: "no connection"}" else ""
            } finally {
                checking = false
            }
        }
    }

    private fun latest(): Release? {
        val req = Request.Builder().url(LATEST)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "hotaru-android")
            .build()
        http.newCall(req).execute().use { res ->
            if (!res.isSuccessful) throw Exception("GitHub said ${res.code}")
            val j = JSONObject(res.body?.string() ?: "{}")
            val assets = j.optJSONArray("assets") ?: return null
            for (i in 0 until assets.length()) {
                val a = assets.getJSONObject(i)
                val name = a.optString("name")
                if (name.startsWith("hotaru-android-") && name.endsWith(".apk")) {
                    return Release(j.optString("tag_name").removePrefix("v"), a.getString("browser_download_url"), a.optLong("size"))
                }
            }
            return null
        }
    }

    /** "0.17.1" newer than "0.17.0"? (a dev build, "0.0.0-dev", is older than anything) */
    fun newer(a: String, b: String): Boolean {
        fun parts(v: String) = v.substringBefore('-').split('.').map { it.toIntOrNull() ?: 0 }
        val (x, y) = parts(a) to parts(b)
        for (i in 0 until maxOf(x.size, y.size)) {
            val d = x.getOrElse(i) { 0 } - y.getOrElse(i) { 0 }
            if (d != 0) return d > 0
        }
        return false
    }

    /** Download it and open Android's installer (the first time, Android asks to allow hotaru to install apps). */
    fun install(ctx: Context) {
        val release = available ?: return
        if (progress != null) return
        if (!ctx.packageManager.canRequestPackageInstalls()) {
            status = "Allow hotaru to install updates, then tap Update again."
            ctx.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${ctx.packageName}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return
        }
        progress = 0f
        scope.launch {
            try {
                val file = withContext(Dispatchers.IO) { download(ctx, release) }
                val uri = FileProvider.getUriForFile(ctx, "${ctx.packageName}.updates", file)
                ctx.startActivity(
                    Intent(Intent.ACTION_VIEW)
                        .setDataAndType(uri, "application/vnd.android.package-archive")
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK),
                )
                status = ""
            } catch (e: Exception) {
                status = "Couldn't download it: ${e.message ?: "no connection"}"
            } finally {
                progress = null
            }
        }
    }

    private suspend fun download(ctx: Context, release: Release): File {
        val dir = File(ctx.cacheDir, "updates").apply { mkdirs() }
        dir.listFiles()?.forEach { it.delete() }
        val file = File(dir, "hotaru-${release.version}.apk")
        http.newCall(Request.Builder().url(release.url).header("User-Agent", "hotaru-android").build()).execute().use { res ->
            if (!res.isSuccessful) throw Exception("GitHub said ${res.code}")
            val body = res.body ?: throw Exception("empty download")
            val total = body.contentLength().takeIf { it > 0 } ?: release.size
            body.byteStream().use { input ->
                file.outputStream().use { out ->
                    val buf = ByteArray(64 * 1024)
                    var done = 0L
                    var shown = 0f
                    while (true) {
                        val n = input.read(buf)
                        if (n < 0) break
                        out.write(buf, 0, n)
                        done += n
                        if (total > 0) {
                            val p = done.toFloat() / total
                            if (p - shown >= 0.01f) {
                                shown = p
                                withContext(Dispatchers.Main) { progress = p }
                            }
                        }
                    }
                }
            }
        }
        return file
    }
}

package app.hotaru

import java.net.URLDecoder
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

// Room links and the signaling encryption, as in PROTOCOL.md (the website's deriveRoom / seal /
// unseal, the desktop app's room/crypto).

/** A room link, read: the whole part after the # (the room's secret), its label, and its server. */
data class RoomLink(val frag: String, val label: String, val server: String) {
    val link: String get() = "$server/#$frag"
}

const val DEFAULT_SERVER = "https://hotaru-1.onrender.com"

/** A room link as people paste it (a full link, or just what's after the #), or null. */
fun parseLink(text: String): RoomLink? {
    val t = text.trim()
    val hash = t.indexOf('#')
    val server = if (hash > 0 && (t.startsWith("https://") || t.startsWith("http://"))) {
        t.substring(0, hash).trimEnd('/').let { u ->
            // just the origin: "https://host[:port]"
            val start = u.indexOf("://") + 3
            val slash = u.indexOf('/', start)
            if (slash < 0) u else u.substring(0, slash)
        }
    } else DEFAULT_SERVER
    val frag = try {
        URLDecoder.decode(if (hash >= 0) t.substring(hash + 1) else t, "UTF-8")
    } catch (e: Exception) {
        return null
    }
    val dot = frag.lastIndexOf('.')
    val secret = frag.substring(dot + 1)
    if (!Regex("^[A-Za-z0-9_-]{22,}$").matches(secret)) return null
    return RoomLink(frag, if (dot > 0) frag.substring(0, dot) else "", server)
}

/** A new room: "<slug>.<128-bit secret>" (the website's newFragment). */
fun newRoom(label: String, server: String = DEFAULT_SERVER): RoomLink {
    val slug = java.text.Normalizer.normalize(label.lowercase(), java.text.Normalizer.Form.NFD)
        .replace(Regex("\\p{M}"), "")
        .replace(Regex("[^a-z0-9]+"), "-").trim('-').take(32).trim('-')
    val secret = ByteArray(16).also { SecureRandom().nextBytes(it) }
    val s = b64url(secret)
    val frag = if (slug.isEmpty()) s else "$slug.$s"
    return RoomLink(frag, slug, server)
}

fun b64url(bytes: ByteArray): String = Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)
fun unb64url(text: String): ByteArray = Base64.getUrlDecoder().decode(text)

/** HKDF-SHA256 (RFC 5869). */
fun hkdf(ikm: ByteArray, salt: ByteArray, info: ByteArray, length: Int): ByteArray {
    val mac = Mac.getInstance("HmacSHA256")
    mac.init(SecretKeySpec(salt, "HmacSHA256"))
    val prk = mac.doFinal(ikm)
    mac.init(SecretKeySpec(prk, "HmacSHA256"))
    val out = ByteArray(length)
    var t = ByteArray(0)
    var done = 0
    var i = 1
    while (done < length) {
        mac.update(t)
        mac.update(info)
        mac.update(i.toByte())
        t = mac.doFinal()
        val n = minOf(t.size, length - done)
        System.arraycopy(t, 0, out, done, n)
        done += n
        i++
    }
    return out
}

/** The room's id (what the server sees) and the key that seals everything sent through it. */
class RoomKeys(frag: String) {
    val id: String
    private val key: SecretKeySpec

    init {
        val ikm = frag.toByteArray(Charsets.UTF_8)
        val salt = "telinha-v1".toByteArray() // the app's first name: existing links keep working
        id = hkdf(ikm, salt, "room-id".toByteArray(), 16).joinToString("") { "%02x".format(it) }
        key = SecretKeySpec(hkdf(ikm, salt, "signal-key".toByteArray(), 32), "AES")
    }

    private fun aad(from: String, to: String) = "$id|$from|$to".toByteArray()

    /** base64(iv ‖ AES-256-GCM(json)), tied to this room, its sender and its receiver. */
    fun seal(json: String, from: String, to: String, iv: ByteArray = ByteArray(12).also { SecureRandom().nextBytes(it) }): String {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(128, iv))
        c.updateAAD(aad(from, to))
        val ct = c.doFinal(json.toByteArray(Charsets.UTF_8))
        return Base64.getEncoder().encodeToString(iv + ct)
    }

    /** The JSON, or null when it doesn't decrypt (not for us, or tampered with: dropped). */
    fun unseal(sealed: String, from: String, to: String): String? = try {
        val buf = Base64.getDecoder().decode(sealed)
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, buf, 0, 12))
        c.updateAAD(aad(from, to))
        String(c.doFinal(buf, 12, buf.size - 12), Charsets.UTF_8)
    } catch (e: Exception) {
        null
    }
}

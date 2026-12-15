package app.hotaru

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/** A room we were in: the sidebar's list on the desktop, the start screen here. */
data class SavedRoom(val link: String, val label: String, val at: Long)

/** The few things kept on the phone: our name and our rooms. */
class Prefs(ctx: Context) {
    private val p = ctx.getSharedPreferences("hotaru", Context.MODE_PRIVATE)

    var name: String
        get() = p.getString("name", "") ?: ""
        set(v) = p.edit().putString("name", v.trim().take(32)).apply()

    /** our picture: "data:image/jpeg;base64,…" (96 px, as the website makes it), or "" */
    var avatar: String
        get() = p.getString("avatar", "") ?: ""
        set(v) = p.edit().putString("avatar", v).apply()

    fun rooms(): List<SavedRoom> = try {
        val a = JSONArray(p.getString("rooms", "[]"))
        (0 until a.length()).map { a.getJSONObject(it) }.map { SavedRoom(it.getString("link"), it.optString("label"), it.optLong("at")) }
    } catch (e: Exception) {
        emptyList()
    }

    private fun save(list: List<SavedRoom>) {
        val a = JSONArray()
        list.take(20).forEach { a.put(JSONObject().put("link", it.link).put("label", it.label).put("at", it.at)) }
        p.edit().putString("rooms", a.toString()).apply()
    }

    /** The room we just went into: first in the list. */
    fun remember(link: RoomLink) {
        save(listOf(SavedRoom(link.link, link.label, System.currentTimeMillis())) + rooms().filter { parseLink(it.link)?.frag != link.frag })
    }

    fun forget(link: String) = save(rooms().filter { it.link != link })
}

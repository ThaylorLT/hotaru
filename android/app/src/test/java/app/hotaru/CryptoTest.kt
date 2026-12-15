package app.hotaru

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

// The vectors come from Node's crypto, which works out the same as the website (WebCrypto).
class CryptoTest {
    private val frag = "movie-night.AAAAAAAAAAAAAAAAAAAAAA"

    @Test
    fun roomIdLikeTheWebsite() {
        assertEquals("d911a0410b3d681b93220e8effe5b051", RoomKeys(frag).id)
    }

    @Test
    fun opensWhatTheWebsiteSealed() {
        val sealed = "BwcHBwcHBwcHBwcHFbwOgXtfx/HyNtc6wlCPDSfkLT9o9BZpTXhf1VV24o+aUq4lbdT0rWGHf0tAeEBNQWrQ+nLGxvU="
        assertEquals("""{"hello":{"name":"Suélen","cid":"abc"}}""", RoomKeys(frag).unseal(sealed, "3", "5"))
        // sealed for someone else (or by someone else): not opened
        assertNull(RoomKeys(frag).unseal(sealed, "5", "3"))
    }

    @Test
    fun sealsLikeTheWebsite() {
        val keys = RoomKeys(frag)
        val sealed = keys.seal("""{"hello":{"name":"Suélen","cid":"abc"}}""", "3", "5", ByteArray(12) { 7 })
        assertEquals("BwcHBwcHBwcHBwcHFbwOgXtfx/HyNtc6wlCPDSfkLT9o9BZpTXhf1VV24o+aUq4lbdT0rWGHf0tAeEBNQWrQ+nLGxvU=", sealed)
    }

    @Test
    fun links() {
        val l = parseLink("https://hotaru-1.onrender.com/#movie-night.AAAAAAAAAAAAAAAAAAAAAA")!!
        assertEquals(frag, l.frag)
        assertEquals("movie-night", l.label)
        assertEquals("https://hotaru-1.onrender.com", l.server)
        assertEquals("http://localhost:3600", parseLink("http://localhost:3600/#x.AAAAAAAAAAAAAAAAAAAAAA")!!.server)
        assertEquals(DEFAULT_SERVER, parseLink("AAAAAAAAAAAAAAAAAAAAAA")!!.server)
        assertNull(parseLink("not a link"))
        val r = newRoom("Movie Night!")
        assertEquals("movie-night", r.label)
        assertEquals(r.frag, parseLink(r.link)!!.frag)
    }
}

class UpdaterTest {
    @Test
    fun versions() {
        org.junit.Assert.assertTrue(Updater.newer("0.17.1", "0.17.0"))
        org.junit.Assert.assertTrue(Updater.newer("0.18.0", "0.17.9"))
        org.junit.Assert.assertTrue(Updater.newer("1.0.0", "0.99.99"))
        org.junit.Assert.assertTrue(Updater.newer("0.17.0", "0.0.0-dev"))
        org.junit.Assert.assertFalse(Updater.newer("0.17.0", "0.17.0"))
        org.junit.Assert.assertFalse(Updater.newer("0.16.9", "0.17.0"))
    }
}

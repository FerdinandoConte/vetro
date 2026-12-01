package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class DiscoveryTest {
    private val fpHex = "01080f161d242b323940474e555c636a71787f868d949ba2a9b0b7bec5ccd3da"
    private val fp = PairUri.hex(fpHex, 32)!!
    private fun found(name: String, addr: String = "10.0.0.2") =
        BrowseEvent.parse("F\t$name\t$fpHex\t47800\t$addr") as BrowseEvent.Found

    @Test fun foundAddsAndReplacesByName() {
        var l = Discovery.apply(emptyList(), found("A"))
        l = Discovery.apply(l, found("B"))
        l = Discovery.apply(l, found("A", "10.0.0.9"))
        assertEquals(listOf("B", "A"), l.map { it.name })
        assertEquals(listOf("10.0.0.9"), l.last().addresses)
    }

    @Test fun lostRemovesByNameAndUnknownIsIgnored() {
        val l = listOf(found("A"), found("B"))
        assertEquals(listOf("B"), Discovery.apply(l, BrowseEvent.Lost("A")).map { it.name })
        assertEquals(2, Discovery.apply(l, BrowseEvent.Lost("Z")).size)
        assertSame(l, Discovery.apply(l, BrowseEvent.Ended))
    }

    @Test fun hintOnlyAfterTimeoutAndWhileEmpty() {
        assertFalse(Discovery.showNoHostsHint(false, emptyList()))
        assertTrue(Discovery.showNoHostsHint(true, emptyList()))
        assertFalse(Discovery.showNoHostsHint(true, listOf(found("A"))))
    }

    @Test fun savesOnlyAfterTheHandshakeProvedIt() {
        val stored = PairedHost(fp, "10.0.0.2", 47800)
        val moved = PairedHost(fp, "10.0.0.9", 47800)
        val token = ByteArray(16)
        // not proven: never, whatever the token or the address
        assertFalse(Discovery.shouldSave(false, token, moved, listOf(stored)))
        assertFalse(Discovery.shouldSave(false, null, moved, listOf(stored)))
        // first pairing
        assertTrue(Discovery.shouldSave(true, token, moved, emptyList()))
        // stored host seen at a new address, or a new port
        assertTrue(Discovery.shouldSave(true, null, moved, listOf(stored)))
        assertTrue(Discovery.shouldSave(true, null, PairedHost(fp, "10.0.0.2", 47801), listOf(stored)))
        // unchanged, or forgotten meanwhile: nothing to write
        assertFalse(Discovery.shouldSave(true, null, stored, listOf(stored)))
        assertFalse(Discovery.shouldSave(true, null, moved, emptyList()))
    }
}

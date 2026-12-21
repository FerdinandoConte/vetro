package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

class BrowseEventTest {
    // The lines crates/vetro-client/src/browse.rs `encodes_the_documented_lines` produces.
    private val fpHex = "01080f161d242b323940474e555c636a71787f868d949ba2a9b0b7bec5ccd3da"
    private val found = "F\tMy PC\t$fpHex\t47800\t10.0.0.2,192.168.1.9"

    private fun parseFound() = BrowseEvent.parse(found) as BrowseEvent.Found

    @Test fun parsesTheRustLines() {
        val f = parseFound()
        assertEquals("My PC", f.name)
        assertEquals(47800, f.port)
        assertEquals(listOf("10.0.0.2", "192.168.1.9"), f.addresses)
        assertEquals("My PC", (BrowseEvent.parse("L\tMy PC") as BrowseEvent.Lost).name)
        assertSame(BrowseEvent.Ended, BrowseEvent.parse("E"))
    }

    @Test fun rejectsMalformedLines() {
        for (bad in listOf(
            "", "X", "E\t", "L", "L\ta\tb",
            "F\tMy PC\t$fpHex\t47800", // no addresses field
            "F\tMy PC\t${fpHex.drop(2)}\t47800\t10.0.0.2", // short fingerprint
            "F\tMy PC\tzz${fpHex.drop(2)}\t47800\t10.0.0.2",
            "F\tMy PC\t$fpHex\t0\t10.0.0.2",
            "F\tMy PC\t$fpHex\t65536\t10.0.0.2",
            "F\tMy PC\t$fpHex\tx\t10.0.0.2",
            "F\tMy PC\t$fpHex\t47800\t",
            "F\tMy PC\t$fpHex\t47800\t10.0.0.2,",
        )) {
            assertNull(bad, BrowseEvent.parse(bad))
        }
    }

    @Test fun refreshMatchesOnlyAStoredPin() {
        val fp = PairUri.hex(fpHex, 32)!!
        val other = PairedHost(ByteArray(32) { 9 }, "10.0.0.2", 47800)
        assertNull(parseFound().refresh(listOf(other), emptyList()))
        assertNull(parseFound().refresh(emptyList(), emptyList()))

        // Seen at a new address: the stored pin with the advertised address and port.
        val moved = PairedHost(fp, "192.168.0.50", 47801)
        val r = parseFound().refresh(listOf(other, moved), emptyList())!!
        assertEquals(PairedHost(fp, "10.0.0.2", 47800), r)
        assertSame("the pin is the stored array, not the advertised one", moved.fingerprint, r.fingerprint)

        // Still advertised at the stored address: kept, so nothing to save.
        val same = PairedHost(fp, "192.168.1.9", 47800)
        assertEquals(same, parseFound().refresh(listOf(same), emptyList()))
    }

    @Test fun refreshKeepsTheStoredAddressOnlyOnOneOfTheTabletsNetworks() {
        val fp = PairUri.hex(fpHex, 32)!!
        val f = parseFound() // advertised at 10.0.0.2 and 192.168.1.9
        val wifi = "192.168.1.33" to 24
        val usb = "10.0.0.1" to 24
        val atWifi = PairedHost(fp, "192.168.1.9", 47800)
        val atUsb = PairedHost(fp, "10.0.0.2", 47800)
        assertEquals("stored and on-link: kept", atWifi, f.refresh(listOf(atWifi), listOf(wifi, usb)))
        assertEquals("stored and on-link: kept", atUsb, f.refresh(listOf(atUsb), listOf(wifi, usb)))
        // Cable unplugged, its address still advertised (stale record): Wi-Fi, not the dead link.
        assertEquals(atWifi, f.refresh(listOf(atUsb), listOf(wifi)))
        // Stored at an old tethering subnet (Android randomises it): the advertised on-link address.
        val oldUsb = PairedHost(fp, "172.20.5.9", 47800)
        assertEquals(atWifi, f.refresh(listOf(oldUsb), listOf(wifi)))
        // Nothing advertised is on-link (routed LAN): the stored address while advertised, as before.
        assertEquals(atUsb, f.refresh(listOf(atUsb), listOf("172.16.0.2" to 24)))
        assertEquals(atUsb, f.refresh(listOf(oldUsb), emptyList()))
    }
}

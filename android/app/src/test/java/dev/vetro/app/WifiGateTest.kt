package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Test

class WifiGateTest {
    @Test fun aRunningSessionHoldsTheLock() {
        for (s in listOf(VetroCore.STATE_CONNECTING, VetroCore.STATE_STREAMING, VetroCore.STATE_STALLED)) {
            assertEquals("state $s", true, WifiGate.hold(s))
        }
    }

    @Test fun itStaysHeldWhileReconnecting() {
        assertEquals(true, WifiGate.hold(VetroCore.STATE_RECONNECTING))
        assertEquals(true, WifiGate.hold(VetroCore.STATE_NETWORK_LOST))
    }

    @Test fun everyEndedStateReleasesIt() {
        for (s in listOf(VetroCore.STATE_ENDED, VetroCore.STATE_NOT_PAIRED, VetroCore.STATE_FAILED, VetroCore.STATE_HOST_ERROR, VetroCore.STATE_HOST_SETUP)) {
            assertEquals("state $s", false, WifiGate.hold(s))
        }
    }

    @Test fun anUnknownStateReleasesIt() {
        assertEquals(false, WifiGate.hold(99))
        assertEquals(false, WifiGate.hold(-1))
    }
}

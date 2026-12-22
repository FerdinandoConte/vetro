package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Test

class ScreenGateTest {
    private val offline = listOf(
        VetroCore.STATE_CONNECTING, VetroCore.STATE_RECONNECTING, VetroCore.STATE_NETWORK_LOST, VetroCore.STATE_STALLED,
        VetroCore.STATE_ENDED, VetroCore.STATE_NOT_PAIRED, VetroCore.STATE_FAILED, VetroCore.STATE_HOST_ERROR,
        VetroCore.STATE_HOST_SETUP,
    )

    @Test fun aStreamKeepsTheScreenOnHoweverLongItRuns() {
        assertEquals(true, ScreenGate.keepOn(VetroCore.STATE_STREAMING, 0))
        assertEquals(true, ScreenGate.keepOn(VetroCore.STATE_STREAMING, ScreenGate.OFFLINE_LIMIT_MS))
        assertEquals(true, ScreenGate.keepOn(VetroCore.STATE_STREAMING, Long.MAX_VALUE))
    }

    @Test fun withoutAStreamTheScreenStaysOnOnlyUpToTheLimit() {
        for (s in offline) {
            assertEquals("state $s", true, ScreenGate.keepOn(s, 0))
            assertEquals("state $s", true, ScreenGate.keepOn(s, ScreenGate.OFFLINE_LIMIT_MS - 1))
            assertEquals("state $s", false, ScreenGate.keepOn(s, ScreenGate.OFFLINE_LIMIT_MS))
        }
    }

    @Test fun theLimitIsFiveMinutes() {
        assertEquals(300_000L, ScreenGate.OFFLINE_LIMIT_MS)
    }
}

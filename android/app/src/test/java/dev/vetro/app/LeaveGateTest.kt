package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Test

class LeaveGateTest {
    private val notStreaming = listOf(
        VetroCore.STATE_CONNECTING, VetroCore.STATE_RECONNECTING, VetroCore.STATE_NETWORK_LOST, VetroCore.STATE_STALLED,
        VetroCore.STATE_ENDED, VetroCore.STATE_NOT_PAIRED, VetroCore.STATE_FAILED, VetroCore.STATE_HOST_ERROR,
        VetroCore.STATE_HOST_SETUP,
    )

    @Test fun theFirstBackDuringAStreamOnlyAsks() {
        assertEquals(false, LeaveGate.leaves(VetroCore.STATE_STREAMING, 10_000, null))
    }

    @Test fun aSecondBackInTimeLeaves() {
        assertEquals(true, LeaveGate.leaves(VetroCore.STATE_STREAMING, 10_000, 10_000))
        assertEquals(true, LeaveGate.leaves(VetroCore.STATE_STREAMING, 10_000 + LeaveGate.WINDOW_MS - 1, 10_000))
    }

    @Test fun aSecondBackTooLateAsksAgain() {
        assertEquals(false, LeaveGate.leaves(VetroCore.STATE_STREAMING, 10_000 + LeaveGate.WINDOW_MS, 10_000))
    }

    @Test fun withoutAStreamOneBackLeaves() {
        for (s in notStreaming) assertEquals("state $s", true, LeaveGate.leaves(s, 10_000, null))
    }

    @Test fun aSessionThatEndsBetweenTheTwoBacksStillLeaves() {
        for (s in notStreaming) {
            assertEquals("state $s", true, LeaveGate.leaves(s, 11_000, 10_000))
            assertEquals("state $s, late", true, LeaveGate.leaves(s, 60_000, 10_000))
        }
    }
}

package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Test

class PictureGateTest {
    @Test fun liveSessionsShowThePicture() {
        for (s in listOf(VetroCore.STATE_CONNECTING, VetroCore.STATE_STREAMING, VetroCore.STATE_RECONNECTING)) {
            assertEquals("state $s", true, PictureGate.show(s))
        }
    }

    @Test fun everyEndedStateBlanksIt() {
        for (s in listOf(VetroCore.STATE_ENDED, VetroCore.STATE_NOT_PAIRED, VetroCore.STATE_FAILED, VetroCore.STATE_HOST_ERROR, VetroCore.STATE_STALLED, VetroCore.STATE_HOST_SETUP)) {
            assertEquals("state $s", false, PictureGate.show(s))
        }
    }

    @Test fun aLostNetworkBlanksItWhileReconnecting() {
        assertEquals(false, PictureGate.show(VetroCore.STATE_NETWORK_LOST))
    }

    @Test fun anUnknownStateBlanksIt() {
        assertEquals(false, PictureGate.show(99))
        assertEquals(false, PictureGate.show(-1))
    }
}

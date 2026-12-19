package dev.vetro.app

import dev.vetro.app.LocalNetwork.Access
import org.junit.Assert.assertEquals
import org.junit.Test

class LocalNetworkTest {
    @Test fun below37NothingIsAsked() {
        assertEquals(Access.Allowed, LocalNetwork.access(36, granted = false, refused = false))
        assertEquals(Access.Allowed, LocalNetwork.access(30, granted = false, refused = true))
    }

    @Test fun from37AskUntilAnswered() {
        assertEquals(Access.Ask, LocalNetwork.access(37, granted = false, refused = false))
        assertEquals(Access.Denied, LocalNetwork.access(37, granted = false, refused = true))
    }

    @Test fun asksOnlyOnAFreshStart() {
        assertEquals(true, LocalNetwork.askAtStart(Access.Ask, restored = false))
        assertEquals(false, LocalNetwork.askAtStart(Access.Ask, restored = true))
        assertEquals(false, LocalNetwork.askAtStart(Access.Denied, restored = false))
        assertEquals(false, LocalNetwork.askAtStart(Access.Allowed, restored = false))
    }

    @Test fun grantedWinsEvenAfterARefusal() {
        // Granted later in the app settings.
        assertEquals(Access.Allowed, LocalNetwork.access(37, granted = true, refused = true))
        assertEquals(Access.Allowed, LocalNetwork.access(38, granted = true, refused = false))
    }
}

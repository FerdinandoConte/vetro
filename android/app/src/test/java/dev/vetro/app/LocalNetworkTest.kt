package dev.vetro.app

import dev.vetro.app.LocalNetwork.Access
import dev.vetro.app.LocalNetwork.Reply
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

    @Test fun aClosedDialogIsNotARefusal() {
        // First prompt dismissed: not granted, no rationale, nothing refused before. The button stays.
        val r = LocalNetwork.reply(granted = false, rationale = false, refusedBefore = false)
        assertEquals(Reply.Dismissed, r)
        assertEquals(Access.Ask, LocalNetwork.access(37, granted = false, refused = r.refused))
    }

    @Test fun firstRefusalCanBeAskedAgainAndTheSecondIsPermanent() {
        assertEquals(Reply.Refused, LocalNetwork.reply(granted = false, rationale = true, refusedBefore = false))
        // The same "no rationale" that meant "dismissed" above is now the system's "do not ask again" (also after a restart).
        assertEquals(Reply.Permanent, LocalNetwork.reply(granted = false, rationale = false, refusedBefore = true))
        // A dismissed second prompt still shows the rationale.
        assertEquals(Reply.Refused, LocalNetwork.reply(granted = false, rationale = true, refusedBefore = true))
    }

    @Test fun grantedIsNeverARefusal() {
        assertEquals(Reply.Granted, LocalNetwork.reply(granted = true, rationale = false, refusedBefore = true))
        assertEquals(false, Reply.Granted.refused)
        assertEquals(false, Reply.Dismissed.refused)
        assertEquals(true, Reply.Refused.refused)
        assertEquals(true, Reply.Permanent.refused)
    }
}

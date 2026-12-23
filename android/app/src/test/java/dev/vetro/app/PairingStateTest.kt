package dev.vetro.app

import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** #194. The activity itself needs a device (manual step 42c): here only what it keeps in its ViewModelStore. */
class PairingStateTest {
    private val typed = "vetro://pair?fp=12"

    /** Android hands the same store to a recreated activity and clears it when the activity ends for good. */
    private fun activity(store: ViewModelStore) =
        ViewModelProvider(store, ViewModelProvider.NewInstanceFactory())[PairingState::class.java]

    @Test fun aRecreatedActivityFindsThePairingScreenAndTheTypedLink() {
        val store = ViewModelStore()
        activity(store).apply {
            show()
            link = typed
            cameraAsked = true
        }
        activity(store).apply {
            assertTrue(open)
            assertEquals(typed, link)
            assertTrue("a second request would lose the answer of the open dialog", cameraAsked)
        }
        store.clear()
        assertEquals("the token does not outlive the activity", "", activity(store).link)
    }

    @Test fun backKeepsTheLinkAndTheNextOpeningAsksForTheCameraAgain() {
        PairingState().apply {
            show(typed)
            error = "wrong"
            cameraAsked = true
            hide()
            assertFalse(open)
            show()
            assertTrue(open)
            assertEquals(typed, link)
            assertEquals(null, error)
            assertFalse(cameraAsked)
        }
    }
}

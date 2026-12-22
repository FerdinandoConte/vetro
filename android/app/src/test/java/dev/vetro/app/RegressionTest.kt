package dev.vetro.app

import dev.vetro.app.LocalNetwork.Reply
import org.junit.Assert.assertEquals
import org.junit.Test
import java.util.Random

/** Regression properties for fixed bugs (#131); see docs/quality/bug-regressions.md. Seeded, so a failure reproduces. */
class RegressionTest {
    /** Android's runtime-permission rules (API 30+) for one permission, as the app sees them. */
    private class AndroidPermission {
        var granted = false
        var denials = 0 // 2 or more: "don't ask again", the prompt no longer shows
        val rationale get() = !granted && denials == 1

        /** One request; [answer] 0 allow, 1 deny, 2 close the dialog. Returns whether the result is "granted". */
        fun request(answer: Int): Boolean {
            if (granted || denials >= 2) return granted
            when (answer) {
                0 -> granted = true
                1 -> denials++
            }
            return granted
        }

        /** Revoked in the app settings: Android shows the rationale again (USER_SET). */
        fun revoke() {
            granted = false
            denials = 1
        }
    }

    /**
     * #100 (PR #105): whatever the user does (allow, deny, close the dialog, revoke in the settings, restart the app),
     * the app reads an answer as permanent exactly when Android will not show the prompt again, and as granted exactly
     * when it is. Before the fix every "not granted, no rationale" was permanent, so a closed first dialog hid
     * "Allow local network" for good. The persisted flag is LocalNetwork.refusedOnRecord, which MainActivity.refreshNet
     * applies; the answer reads the flag before that refresh, as MainActivity's result callback does.
     */
    @Test fun aLocalNetworkAnswerIsPermanentExactlyWhenAndroidStopsAsking() {
        val rnd = Random(0x100)
        repeat(5_000) {
            val android = AndroidPermission()
            var refusedBefore = false
            val trace = StringBuilder()
            repeat(1 + rnd.nextInt(8)) {
                if (rnd.nextInt(5) == 0) {
                    android.revoke()
                    trace.append("revoke ")
                } else {
                    val answer = rnd.nextInt(3)
                    val granted = android.request(answer)
                    val reply = LocalNetwork.reply(granted, android.rationale, refusedBefore)
                    trace.append("ask:$answer->$reply ")
                    assertEquals(trace.toString(), !granted && android.denials >= 2, reply == Reply.Permanent)
                    assertEquals(trace.toString(), granted, reply == Reply.Granted)
                }
                // MainActivity.refreshNet after each answer and on resume (a revoke in the settings returns to the app).
                refusedBefore = LocalNetwork.refusedOnRecord(android.granted, android.rationale, refusedBefore)
            }
        }
    }
}

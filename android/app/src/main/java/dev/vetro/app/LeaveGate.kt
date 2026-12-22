package dev.vetro.app

/** Whether a Back leaves the stream or only asks for a second one (#147). */
object LeaveGate {
    /** How long the hint counts, as long as a `Toast.LENGTH_LONG` stays on screen. */
    const val WINDOW_MS = 3500L

    /**
     * Only a live stream asks twice, so a stroke that starts at the edge cannot end it; in any other state
     * there is nothing to protect and one Back leaves. [askedAtMs] is when the hint was last shown, if ever.
     */
    fun leaves(state: Int, nowMs: Long, askedAtMs: Long?): Boolean =
        state != VetroCore.STATE_STREAMING || (askedAtMs != null && nowMs - askedAtMs < WINDOW_MS)
}

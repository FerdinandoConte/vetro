package dev.vetro.app

/** Whether the stream window still keeps the tablet's screen on (#144). */
object ScreenGate {
    const val OFFLINE_LIMIT_MS = 5 * 60_000L

    /**
     * Always while streaming. In any other state (connecting, reconnecting, stuck or ended) only until [offlineMs],
     * the time since the session started or last streamed, reaches the limit, so a PC that is off does not drain the battery.
     */
    fun keepOn(state: Int, offlineMs: Long): Boolean = state == VetroCore.STATE_STREAMING || offlineMs < OFFLINE_LIMIT_MS
}

package dev.vetro.app

/** When the stream holds the Wi-Fi low-latency lock (#153). */
object WifiGate {
    /**
     * While the session runs, also while it reconnects by itself (a lost network included) or is stuck, since frames may
     * still come. A session that ended for good, or an unknown state, gives the lock back.
     */
    fun hold(state: Int): Boolean = when (state) {
        VetroCore.STATE_CONNECTING, VetroCore.STATE_STREAMING, VetroCore.STATE_RECONNECTING,
        VetroCore.STATE_NETWORK_LOST, VetroCore.STATE_STALLED,
        -> true
        else -> false
    }
}

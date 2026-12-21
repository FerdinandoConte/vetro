package dev.vetro.app

/** Whether the picture area shows the decoder's last frame or goes black (issue #99). */
object PictureGate {
    /**
     * Only a live session (connecting, streaming, or reconnecting by itself, which brings the picture back)
     * shows the picture; any end state or an unknown one blanks it so a frozen frame is not read as a live app.
     * The secure-desktop banner is not a state: that session is Streaming and holds its last frame on purpose.
     */
    fun show(state: Int): Boolean = when (state) {
        VetroCore.STATE_CONNECTING, VetroCore.STATE_STREAMING, VetroCore.STATE_RECONNECTING -> true
        else -> false
    }
}

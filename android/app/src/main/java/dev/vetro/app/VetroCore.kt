package dev.vetro.app

import android.view.Surface

/** The JNI surface of `vetro-client` (crates/vetro-client/src/android/mod.rs documents each call). */
object VetroCore {
    const val STATE_CONNECTING = 0
    const val STATE_STREAMING = 1
    const val STATE_ENDED = 2
    const val STATE_NOT_PAIRED = 3
    const val STATE_FAILED = 4
    const val STATE_HOST_ERROR = 5
    const val STATE_RECONNECTING = 6
    const val STATE_STALLED = 7
    const val STATE_HOST_SETUP = 8
    const val STATE_NETWORK_LOST = 9

    init {
        System.loadLibrary("vetro_client")
    }

    /**
     * Returns a handle, or 0 when an argument is invalid. [reachedBefore]: [nativePaired] was true for this
     * [host] and [port] in an earlier session, so a PC that does not answer is retried, not a failed connection.
     */
    @JvmStatic
    external fun nativeStart(
        surface: Surface,
        host: String,
        port: Int,
        hostFingerprint: ByteArray,
        pairToken: ByteArray?,
        identityPath: String,
        width: Int,
        height: Int,
        refreshMhz: Int,
        densityDpi: Int,
        reachedBefore: Boolean,
    ): Long

    @JvmStatic external fun nativeState(handle: Long): Int

    @JvmStatic external fun nativePaired(handle: Long): Boolean

    /** Once per handle, before the surface is destroyed. Returns within about 500 ms. */
    @JvmStatic external fun nativeStop(handle: Long)

    /**
     * Queues [count] touch/pen records of [InputMapper.RECORD] longs from [events] (built by
     * [InputMapper]); [nowNanos] is System.nanoTime() read just before. UI thread only; never blocks.
     */
    @JvmStatic external fun nativeInput(handle: Long, nowNanos: Long, events: LongArray, count: Int)

    /** The PC's pointer and the secure-desktop flag, for [OverlayState.parse]. Cheap: poll it once per vsync. */
    @JvmStatic external fun nativeOverlay(handle: Long): Long

    /**
     * The newest pointer shape: width, height, hotspot x, hotspot y, then width × height ARGB colours
     * row by row; null before the first. Call it when [OverlayState.shapeGeneration] changes.
     */
    @JvmStatic external fun nativeCursorShape(handle: Long): IntArray?

    /**
     * Frame rate, lost frames and p50/p99 of each latency stage over the last 5 s, two lines. It is
     * computed here and now: call it only while the HUD shows. Null for handle 0.
     */
    @JvmStatic external fun nativeHud(handle: Long): String?

    // mDNS browse (ARCHITECTURE section 6.2, JNI browse). Hold the WifiManager.MulticastLock
    // from before nativeBrowseStart until after nativeBrowseStop, or nothing is found.

    /** Starts browsing for hosts on its own thread. Returns a handle, or 0 if mDNS could not start. */
    @JvmStatic external fun nativeBrowseStart(): Long

    /**
     * Blocks up to [timeoutMs] (negative counts as 0) for the next event; call it off the main
     * thread. Returns null when nothing happened, else one line for [BrowseEvent.parse]:
     * [BrowseEvent.Found], [BrowseEvent.Lost], or [BrowseEvent.Ended] once the browse is over
     * (stopped, unknown handle, or the daemon died): leave the loop then. The same host can be
     * found again (address change, record refresh); key the list by name.
     */
    @JvmStatic external fun nativeBrowseNext(handle: Long, timeoutMs: Int): String?

    /**
     * Stops the browse. From then on [nativeBrowseNext] returns Ended, also a call blocked in it
     * (it wakes up), even if an event was already queued. Call it
     * once per handle (picker closed, onPause); a second call, 0 or a stale handle do nothing.
     */
    @JvmStatic external fun nativeBrowseStop(handle: Long)
}

package dev.vetro.app

import android.annotation.SuppressLint
import android.os.Build
import android.view.MotionEvent
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.roundToLong
import kotlin.math.sin

/**
 * Turns touch and pen MotionEvents into `VetroCore.nativeInput` records (ARCHITECTURE section 6.1):
 * positions in the picture's rectangle ([picture], the same one [Letterbox.fit] gives the SurfaceView)
 * scaled to 0..65535, Android actions to the protocol's, palm rejection and system cancels to `Cancel`.
 * A pointer that goes down outside the picture is ignored until it lifts; one that went down inside
 * keeps going at the nearest edge, as the tool it went down with: the PC keeps fingers and the pen apart,
 * so an up as another tool would leave the contact pressed there (#134). Mouse and unknown tools are
 * ignored. [sink] gets each full batch
 * (at most [MAX_RECORDS] records of [RECORD] longs); the array is reused, so it must not be kept.
 */
class InputMapper(private val sink: (records: LongArray, count: Int) -> Unit) {
    companion object {
        const val RECORD = 11 // time ns, id, tool, action, x, y, pressure, tilt x, tilt y, rotation, buttons
        const val MAX_RECORDS = 256
        const val FINGER = 0L
        const val PEN = 1L
        const val ERASER = 2L
        const val DOWN = 0
        const val MOVE = 1
        const val UP = 2
        const val CANCEL = 3
        const val HOVER_MOVE = 4
        const val HOVER_EXIT = 5
        const val BARREL = 1L
        const val SECONDARY = 2L

        fun toolOf(toolType: Int): Long? = when (toolType) {
            MotionEvent.TOOL_TYPE_FINGER -> FINGER
            MotionEvent.TOOL_TYPE_STYLUS -> PEN
            MotionEvent.TOOL_TYPE_ERASER -> ERASER
            else -> null
        }

        /** The protocol action for one pointer of an event; null to send nothing for it. */
        fun actionOf(actionMasked: Int, isActionPointer: Boolean, canceled: Boolean): Int? = when (actionMasked) {
            MotionEvent.ACTION_DOWN -> DOWN
            MotionEvent.ACTION_POINTER_DOWN -> if (isActionPointer) DOWN else null
            MotionEvent.ACTION_MOVE -> MOVE
            MotionEvent.ACTION_UP -> if (canceled) CANCEL else UP
            MotionEvent.ACTION_POINTER_UP -> if (!isActionPointer) null else if (canceled) CANCEL else UP
            MotionEvent.ACTION_CANCEL -> CANCEL
            MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE -> HOVER_MOVE
            MotionEvent.ACTION_HOVER_EXIT -> HOVER_EXIT
            else -> null
        }

        /** A position along one axis of the picture, 0 at its first pixel and 65535 at its last. */
        fun norm(v: Float, start: Int, size: Int): Long =
            if (size <= 1 || v.isNaN()) 0 else ((v - start) * 65535f / (size - 1)).roundToLong().coerceIn(0, 65535)

        /**
         * Android's tilt (from the perpendicular) and orientation (0 = the pen leans towards the top,
         * clockwise positive) as Windows' tilt angles: x positive to the right, y positive towards the user.
         */
        fun tilt(tilt: Float, orientation: Float): Pair<Long, Long> {
            if (tilt.isNaN() || orientation.isNaN()) return 0L to 0L
            val t = tilt.toDouble().coerceIn(0.0, Math.PI / 2)
            val o = orientation.toDouble()
            val x = Math.toDegrees(atan2(sin(t) * sin(o), cos(t)))
            val y = Math.toDegrees(atan2(-sin(t) * cos(o), cos(t)))
            return x.roundToLong().coerceIn(-90, 90) to y.roundToLong().coerceIn(-90, 90)
        }
    }

    var picture = PictureRect(0, 0, 0, 0)
    private val tracked = HashMap<Long, Long>() // device and pointer id (a finger and a hovering pen can share an id) to the tool the PC knows it as
    private val records = LongArray(MAX_RECORDS * RECORD)
    private var count = 0

    /** Forgets every pointer (a new session: the host has none). */
    fun reset() {
        tracked.clear()
        count = 0
    }

    /** Queues the samples of one event, history first, and sends them. True if the event was touch or pen. */
    @SuppressLint("InlinedApi") // FLAG_CANCELED, see below
    fun onMotion(ev: MotionEvent): Boolean {
        val am = ev.actionMasked
        // Public from API 33; Android 12 already sets the same bit, Android 11 cancels the whole gesture instead (ACTION_CANCEL).
        val canceled = ev.flags and MotionEvent.FLAG_CANCELED != 0
        val buttons = (if (ev.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY != 0) BARREL else 0L) or
            (if (ev.buttonState and MotionEvent.BUTTON_STYLUS_SECONDARY != 0) SECONDARY else 0L)
        var any = false
        if (am == MotionEvent.ACTION_MOVE || am == MotionEvent.ACTION_HOVER_MOVE) {
            val action = if (am == MotionEvent.ACTION_MOVE) MOVE else HOVER_MOVE
            for (h in 0 until ev.historySize) {
                val time = if (Build.VERSION.SDK_INT >= 34) ev.getHistoricalEventTimeNanos(h) else ev.getHistoricalEventTime(h) * 1_000_000
                for (p in 0 until ev.pointerCount) {
                    sample(
                        time, ev.deviceId, ev.getPointerId(p), toolOf(ev.getToolType(p)), action, ev.getHistoricalX(p, h), ev.getHistoricalY(p, h),
                        ev.getHistoricalPressure(p, h), ev.getHistoricalAxisValue(MotionEvent.AXIS_TILT, p, h),
                        ev.getHistoricalOrientation(p, h), buttons,
                    )
                }
            }
        }
        val time = if (Build.VERSION.SDK_INT >= 34) ev.eventTimeNanos else ev.eventTime * 1_000_000
        for (p in 0 until ev.pointerCount) {
            val tool = toolOf(ev.getToolType(p))
            any = any || tool != null
            val action = actionOf(am, p == ev.actionIndex, canceled) ?: continue
            sample(
                time, ev.deviceId, ev.getPointerId(p), tool, action, ev.getX(p), ev.getY(p), ev.getPressure(p),
                ev.getAxisValue(MotionEvent.AXIS_TILT, p), ev.getOrientation(p), buttons,
            )
        }
        flush()
        return any
    }

    /** One pointer sample, in view coordinates; the part [onMotion] adds to Android's MotionEvent. [toolNow] is null for a mouse or an unknown tool. */
    fun sample(
        timeNs: Long, device: Int, id: Int, toolNow: Long?, action: Int, x: Float, y: Float,
        pressure: Float, tilt: Float, orientation: Float, buttons: Long,
    ) {
        val r = picture
        val key = (device.toLong() shl 32) or id.toLong()
        val inside = x >= r.left && x < r.left + r.width && y >= r.top && y < r.top + r.height
        var act = action
        if (action == HOVER_MOVE && !inside) act = HOVER_EXIT // the pen left the picture over the bars
        val tool = when (act) {
            DOWN, HOVER_MOVE -> if (inside && toolNow != null) toolNow.also { tracked[key] = it } else return
            MOVE -> tracked[key] ?: return
            else -> tracked.remove(key) ?: return // UP, CANCEL, HOVER_EXIT
        }
        if (count == MAX_RECORDS) flush()
        val (tx, ty) = if (tool == FINGER) 0L to 0L else tilt(tilt, orientation)
        val o = count * RECORD
        records[o] = timeNs
        records[o + 1] = id.toLong()
        records[o + 2] = tool
        records[o + 3] = act.toLong()
        records[o + 4] = norm(x, r.left, r.width)
        records[o + 5] = norm(y, r.top, r.height)
        records[o + 6] = if (pressure.isNaN()) 0 else (pressure.coerceIn(0f, 1f) * 65535f).roundToLong()
        records[o + 7] = tx
        records[o + 8] = ty
        records[o + 9] = 0 // Android has no barrel rotation
        records[o + 10] = buttons
        count++
    }

    fun flush() {
        if (count > 0) sink(records, count)
        count = 0
    }
}

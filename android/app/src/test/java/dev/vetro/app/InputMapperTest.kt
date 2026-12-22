package dev.vetro.app

import android.view.MotionEvent
import dev.vetro.app.InputMapper.Companion.CANCEL
import dev.vetro.app.InputMapper.Companion.DOWN
import dev.vetro.app.InputMapper.Companion.ERASER
import dev.vetro.app.InputMapper.Companion.FINGER
import dev.vetro.app.InputMapper.Companion.HOVER_EXIT
import dev.vetro.app.InputMapper.Companion.HOVER_MOVE
import dev.vetro.app.InputMapper.Companion.MOVE
import dev.vetro.app.InputMapper.Companion.PEN
import dev.vetro.app.InputMapper.Companion.RECORD
import dev.vetro.app.InputMapper.Companion.UP
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class InputMapperTest {
    /** Every record sent, as (id, action, x, y). */
    private val sent = mutableListOf<List<Long>>()
    private val mapper = InputMapper { r, n ->
        for (i in 0 until n) sent += r.copyOfRange(i * RECORD, (i + 1) * RECORD).toList()
    }.apply { picture = PictureRect(100, 0, 1001, 501) } // a 1001x501 picture with bars at the sides

    private fun finger(id: Int, action: Int, x: Float, y: Float) =
        mapper.sample(1, 1, id, FINGER, action, x, y, 0.5f, 0f, 0f, 0)

    private fun summary() = sent.map { listOf(it[1], it[3], it[4], it[5]) }

    @Test fun positionsAreScaledToThePicture() {
        finger(1, DOWN, 100f, 0f)
        finger(1, MOVE, 600f, 250f)
        finger(1, UP, 1100f, 500f)
        mapper.flush()
        assertEquals(listOf(listOf(1L, 0L, 0L, 0L), listOf(1L, 1L, 32768L, 32768L), listOf(1L, 2L, 65535L, 65535L)), summary())
        assertEquals(32768L, sent[0][6]) // pressure 0.5
    }

    @Test fun aTouchOnTheBarsIsIgnoredUntilItLifts() {
        finger(1, DOWN, 50f, 10f)
        finger(1, MOVE, 300f, 10f) // moved into the picture: still not ours
        finger(1, UP, 300f, 10f)
        mapper.flush()
        assertTrue(sent.isEmpty())
    }

    @Test fun aTouchThatStartedInsideGoesOnAtTheEdge() {
        finger(2, DOWN, 200f, 10f)
        finger(2, MOVE, 0f, -40f)
        finger(2, CANCEL, 0f, -40f)
        finger(2, MOVE, 300f, 10f) // after the cancel: dropped
        mapper.flush()
        assertEquals(listOf(listOf(2L, 0L, 6554L, 1311L), listOf(2L, 1L, 0L, 0L), listOf(2L, 3L, 0L, 0L)), summary())
    }

    @Test fun aHoveringPenThatLeavesThePictureExits() {
        mapper.sample(1, 1, 9, PEN, HOVER_MOVE, 50f, 10f, 0f, 0f, 0f, 0) // over the bars: nothing
        mapper.sample(2, 1, 9, PEN, HOVER_MOVE, 200f, 10f, 0f, 0f, 0f, 0)
        mapper.sample(3, 1, 9, PEN, HOVER_MOVE, 50f, 10f, 0f, 0f, 0f, 0)
        mapper.sample(4, 1, 9, PEN, HOVER_EXIT, 50f, 10f, 0f, 0f, 0f, 0) // already out
        mapper.flush()
        assertEquals(listOf(HOVER_MOVE.toLong(), HOVER_EXIT.toLong()), sent.map { it[3] })
    }

    @Test fun bigEventsGoOutInBatchesOfAtMost256() {
        val sizes = mutableListOf<Int>()
        val m = InputMapper { _, n -> sizes += n }.apply { picture = PictureRect(0, 0, 10, 10) }
        m.sample(0, 1, 1, FINGER, DOWN, 1f, 1f, 0f, 0f, 0f, 0)
        repeat(300) { m.sample(it.toLong(), 1, 1, FINGER, MOVE, 1f, 1f, 0f, 0f, 0f, 0) }
        m.flush()
        assertEquals(listOf(256, 45), sizes)
    }

    @Test fun badSensorValuesNeverCrash() {
        mapper.sample(1, 1, 3, PEN, DOWN, 200f, 10f, Float.NaN, Float.NaN, Float.NaN, 0)
        mapper.sample(2, 1, 3, PEN, MOVE, Float.NaN, Float.POSITIVE_INFINITY, 7f, 9f, 1f, 0)
        mapper.flush()
        assertEquals(listOf(0L, 0L, 0L), sent[0].subList(6, 9))
        assertEquals(listOf(0L, 65535L, 65535L), sent[1].subList(4, 7))
    }

    @Test fun androidActionsMapToTheProtocol() {
        assertEquals(DOWN, InputMapper.actionOf(MotionEvent.ACTION_POINTER_DOWN, true, false))
        assertNull(InputMapper.actionOf(MotionEvent.ACTION_POINTER_DOWN, false, false))
        assertEquals(UP, InputMapper.actionOf(MotionEvent.ACTION_POINTER_UP, true, false))
        // Palm rejection: the pointer's up carries FLAG_CANCELED.
        assertEquals(CANCEL, InputMapper.actionOf(MotionEvent.ACTION_POINTER_UP, true, true))
        assertEquals(CANCEL, InputMapper.actionOf(MotionEvent.ACTION_UP, true, true))
        assertEquals(CANCEL, InputMapper.actionOf(MotionEvent.ACTION_CANCEL, false, false))
        assertEquals(HOVER_MOVE, InputMapper.actionOf(MotionEvent.ACTION_HOVER_ENTER, true, false))
        assertEquals(HOVER_EXIT, InputMapper.actionOf(MotionEvent.ACTION_HOVER_EXIT, true, false))
        assertNull(InputMapper.actionOf(MotionEvent.ACTION_SCROLL, true, false))
        assertEquals(PEN, InputMapper.toolOf(MotionEvent.TOOL_TYPE_STYLUS))
        assertNull(InputMapper.toolOf(MotionEvent.TOOL_TYPE_MOUSE))
    }

    /** #134: the bit Android 12 sets on a palm's pointer-up, before API 33 made the constant public (AOSP 12 MotionEvent.java). */
    @Test fun theCancelFlagIsTheBitAndroid12Sets() = assertEquals(0x20, MotionEvent.FLAG_CANCELED)

    /** #134: the PC keeps fingers and the pen apart, so a contact ends as the tool it began with, or it stays pressed there. */
    @Test fun aContactThatChangesToolEndsAsTheToolItBeganWith() {
        finger(1, DOWN, 200f, 10f)
        mapper.sample(2, 1, 1, PEN, MOVE, 210f, 10f, 0.5f, 0f, 0f, 0)
        mapper.sample(3, 1, 1, null, UP, 210f, 10f, 0f, 0f, 0f, 0)
        mapper.sample(4, 1, 2, ERASER, DOWN, 200f, 10f, 0.5f, 0f, 0f, 0)
        mapper.sample(5, 1, 2, FINGER, CANCEL, 200f, 10f, 0f, 0f, 0f, 0)
        mapper.sample(6, 1, 3, null, DOWN, 200f, 10f, 0.5f, 0f, 0f, 0) // a mouse: never ours
        mapper.sample(7, 1, 3, FINGER, MOVE, 200f, 10f, 0.5f, 0f, 0f, 0)
        mapper.flush()
        assertEquals(
            listOf(FINGER to DOWN, FINGER to MOVE, FINGER to UP, ERASER to DOWN, ERASER to CANCEL),
            sent.map { it[2] to it[3].toInt() },
        )
    }

    /** #134: ids are per device, so a hovering pen must not take over the finger with the same id: its up would go out as a pen's. */
    @Test fun aHoveringPenDoesNotTakeOverAFingerWithTheSameId() {
        finger(0, DOWN, 200f, 10f)
        mapper.sample(2, 2, 0, PEN, HOVER_MOVE, 300f, 10f, 0f, 0f, 0f, 0)
        finger(0, UP, 200f, 10f)
        mapper.sample(4, 2, 0, PEN, HOVER_EXIT, 300f, 10f, 0f, 0f, 0f, 0)
        mapper.flush()
        assertEquals(listOf(FINGER to DOWN, PEN to HOVER_MOVE, FINGER to UP, PEN to HOVER_EXIT), sent.map { it[2] to it[3].toInt() })
    }

    @Test fun tiltFollowsTheWayThePenLeans() {
        val t = Math.toRadians(30.0).toFloat()
        assertEquals(0L to -30L, InputMapper.tilt(t, 0f)) // towards the top
        assertEquals(30L to 0L, InputMapper.tilt(t, (Math.PI / 2).toFloat())) // towards the right
        assertEquals(0L to 30L, InputMapper.tilt(t, Math.PI.toFloat())) // towards the user
        assertEquals(0L to 0L, InputMapper.tilt(0f, 1f)) // upright
        assertEquals(0L to -90L, InputMapper.tilt(10f, 0f)) // clamped to flat
    }
}

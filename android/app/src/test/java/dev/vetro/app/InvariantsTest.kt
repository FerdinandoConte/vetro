package dev.vetro.app

import android.view.MotionEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Random
import kotlin.random.asKotlinRandom

/** Invariants of the app's pure logic (docs/quality/invariants.md, ids A-*). Exhaustive on the stated domains. */
class InvariantsTest {
    /** A-1: for every window and stream size up to 24 x 24, the picture is inside the window, centred, fills one axis, and keeps the stream's ratio to within one pixel. */
    @Test fun letterboxEverySmallSize() {
        for (ww in 1..24) for (wh in 1..24) for (sw in 1..24) for (sh in 1..24) {
            val r = Letterbox.fit(ww, wh, sw, sh)
            val at = "$ww x $wh, stream $sw x $sh: $r"
            assertTrue(at, r.width in 0..ww && r.height in 0..wh)
            assertEquals(at, (ww - r.width) / 2, r.left)
            assertEquals(at, (wh - r.height) / 2, r.top)
            assertTrue(at, r.width == ww || r.height == wh)
            // The limiting axis is exact; the other is rounded down by less than one pixel.
            val err = r.width.toLong() * sh - r.height.toLong() * sw
            if (r.width == ww) assertTrue(at, err in 0 until sw) else assertTrue(at, -err in 0 until sh)
        }
    }

    /** The host's mapping of a protocol position onto a monitor axis of `size` pixels (vetro-input `axis`, I-1). */
    private fun hostPixel(v: Long, size: Int): Long = ((size - 1).toLong() * v + 32_767) / 65_535

    /**
     * A-2: at native resolution a touch lands on the same pixel on the PC. Every pixel of every picture size up to 64
     * and of the real tablet sizes, through InputMapper.norm and back through the host's mapping; first and last pixel
     * are 0 and 65535, and the mapping never goes backwards.
     */
    @Test fun everyPixelRoundTripsAtNativeResolution() {
        for (size in (1..64) + listOf(1080, 1848, 2960, 16_384)) {
            var prev = -1L
            for (p in 0 until size) {
                val v = InputMapper.norm((100 + p).toFloat(), 100, size)
                assertTrue("$size $p", v in 0..65_535 && v >= prev)
                if (size > 1) assertEquals("$size $p", p.toLong(), hostPixel(v, size))
                prev = v
            }
            if (size > 1) {
                assertEquals(0L, InputMapper.norm(100f, 100, size))
                assertEquals(65_535L, InputMapper.norm((100 + size - 1).toFloat(), 100, size))
            }
            // Outside the picture (a contact that slid over the bars) it stays at the nearest edge.
            assertEquals(0L, InputMapper.norm(-1e9f, 100, size))
            assertEquals(if (size > 1) 65_535L else 0L, InputMapper.norm(1e9f, 100, size))
            assertEquals(0L, InputMapper.norm(Float.NaN, 100, size))
        }
    }

    /**
     * A-4: once a gesture is over nothing stays pressed on the PC, however Android ends each pointer (#134): an ordinary
     * up; one pointer cancelled alone (FLAG_CANCELED, Android 12 and later); the whole gesture cancelled (ACTION_CANCEL, the
     * only cancel of Android 11). Fingers and the pen mixed, on and off the picture, tools that change on the way, a pen hovering with the same ids. The PC
     * side is vetro-input's rule: touch contacts by id, and the pen apart from them. Seeded.
     */
    @Test fun nothingStaysPressedWhenAGestureEnds() {
        val rnd = Random(0x134)
        val tools = listOf(InputMapper.FINGER, InputMapper.PEN, InputMapper.ERASER, null)
        val pressed = HashSet<Pair<Boolean, Long>>() // (finger, id)
        val mapper = InputMapper { r, n ->
            for (i in 0 until n) {
                val o = i * InputMapper.RECORD
                val contact = (r[o + 2] == InputMapper.FINGER) to r[o + 1]
                when (r[o + 3].toInt()) {
                    InputMapper.DOWN -> assertTrue(pressed.add(contact))
                    InputMapper.MOVE -> assertTrue(contact in pressed)
                    InputMapper.UP, InputMapper.CANCEL -> assertTrue(pressed.remove(contact))
                }
            }
        }.apply { picture = PictureRect(20, 0, 60, 100) }
        repeat(5_000) { gesture ->
            val down = mutableListOf<Int>() // Android's pointers, in event order
            val trace = StringBuilder("gesture $gesture:")

            /** What InputMapper.onMotion does with one event. */
            fun event(masked: Int, actionIndex: Int, canceled: Boolean) {
                trace.append(" $masked/$actionIndex/$canceled$down")
                down.forEachIndexed { p, id ->
                    val action = InputMapper.actionOf(masked, p == actionIndex, canceled) ?: return@forEachIndexed
                    mapper.sample(0, 1, id, tools[rnd.nextInt(tools.size)], action, rnd.nextInt(100).toFloat(), 50f, 0.5f, 0f, 0f, 0)
                }
                if (rnd.nextInt(3) == 0) { // the pen, another device with ids of its own, hovers meanwhile
                    val hover = if (rnd.nextBoolean()) InputMapper.HOVER_MOVE else InputMapper.HOVER_EXIT
                    mapper.sample(0, 2, rnd.nextInt(10), InputMapper.PEN, hover, rnd.nextInt(100).toFloat(), 50f, 0f, 0f, 0f, 0)
                }
                mapper.flush()
            }
            down += rnd.nextInt(10)
            event(MotionEvent.ACTION_DOWN, 0, false)
            while (down.isNotEmpty()) {
                val i = rnd.nextInt(down.size)
                when (rnd.nextInt(8)) {
                    0, 1, 2 -> (0..9).filter { it !in down }.randomOrNull(rnd.asKotlinRandom())?.let {
                        down += it
                        event(MotionEvent.ACTION_POINTER_DOWN, down.size - 1, false)
                    }
                    3, 4 -> event(MotionEvent.ACTION_MOVE, 0, false)
                    5, 6 -> {
                        val canceled = rnd.nextBoolean()
                        val masked = if (down.size > 1) MotionEvent.ACTION_POINTER_UP else if (canceled) MotionEvent.ACTION_CANCEL else MotionEvent.ACTION_UP
                        event(masked, i, canceled)
                        down.removeAt(i)
                    }
                    else -> {
                        event(MotionEvent.ACTION_CANCEL, 0, false)
                        down.clear()
                    }
                }
            }
            assertTrue("$trace left $pressed", pressed.isEmpty())
        }
    }
}

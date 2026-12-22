package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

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
}

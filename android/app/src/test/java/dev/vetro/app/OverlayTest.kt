package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Test

class OverlayTest {
    @Test fun nothingYet() {
        assertEquals(OverlayState(0, 0, false, false, false, 0), OverlayState.parse(0))
    }

    @Test fun readsTheSameBitsRustWrites() {
        // The word of crates/vetro-client/tests/session.rs: shape generation 1, secure, known and
        // visible, at (30, -4).
        val word = (1L shl 40) or (1L shl 34) or (3L shl 32) or (0xfffcL shl 16) or 30L
        assertEquals(OverlayState(30, -4, true, true, true, 1), OverlayState.parse(word))
    }

    @Test fun theTopGenerationBitsSurviveTheSignedLong() {
        val word = (0xffffffL shl 40) or (1L shl 33) or 0x7fffL
        val s = OverlayState.parse(word)
        assertEquals(0xffffff, s.shapeGeneration)
        assertEquals(Short.MAX_VALUE.toInt(), s.x)
        assertEquals(false, s.visible)
    }

    @Test fun thePointerFollowsThePictureRectangle() {
        // A 2960x1848 stream in a portrait window: full width 1848, top bar 903 (LetterboxTest).
        val picture = Letterbox.fit(1848, 2960, 2960, 1848)
        val p = CursorMap.place(picture, 2960, 1480, 924, 0, 0)
        assertEquals(924f, p.left, 0.5f)
        assertEquals(903f + 577f, p.top, 1f)
        assertEquals(1848f / 2960f, p.scale, 1e-6f)
        // The hotspot, not the corner, lands on the point.
        val q = CursorMap.place(PictureRect(10, 20, 2960, 1848), 2960, 100, 100, 8, 4)
        assertEquals(CursorPlacement(102f, 116f, 1f), q)
    }
}

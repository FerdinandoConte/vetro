package dev.vetro.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class LetterboxTest {
    @Test fun sameShapeFillsTheWindow() {
        assertEquals(PictureRect(0, 0, 2960, 1848), Letterbox.fit(2960, 1848, 2960, 1848))
    }

    @Test fun portraitWindowGetsBarsAboveAndBelow() {
        // 1848x2960 window, 2960x1848 stream: full width, 1153 high, centred vertically.
        assertEquals(PictureRect(0, 903, 1848, 1153), Letterbox.fit(1848, 2960, 2960, 1848))
    }

    @Test fun wideWindowGetsBarsAtTheSides() {
        // 3000x1000 window, 16:9 stream: height-limited, 1777 wide, centred.
        assertEquals(PictureRect(611, 0, 1777, 1000), Letterbox.fit(3000, 1000, 1920, 1080))
    }

    @Test fun neverLargerThanTheWindowAndKeepsTheRatio() {
        for (ww in listOf(1, 7, 640, 1081, 1848, 2960)) for (wh in listOf(1, 9, 480, 1079, 1848, 2960)) {
            val r = Letterbox.fit(ww, wh, 2960, 1848)
            assertTrue(r.left >= 0 && r.top >= 0 && r.left + r.width <= ww && r.top + r.height <= wh)
            // Ratio error below one pixel of the limiting axis (integer rounding).
            assertTrue(Math.abs(r.width.toLong() * 1848 - r.height.toLong() * 2960) <= 2960L)
        }
    }

    @Test fun degenerateSizesGiveAnEmptyRect() {
        assertEquals(PictureRect(0, 0, 0, 0), Letterbox.fit(0, 100, 1920, 1080))
        assertEquals(PictureRect(0, 0, 0, 0), Letterbox.fit(100, 100, 0, 1080))
    }
}

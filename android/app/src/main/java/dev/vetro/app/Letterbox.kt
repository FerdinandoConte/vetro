package dev.vetro.app

/** Where the picture sits inside a window, in window pixels. Input mapping (M1-10) must use this same rectangle. */
data class PictureRect(val left: Int, val top: Int, val width: Int, val height: Int)

object Letterbox {
    /** The largest rectangle with the stream's aspect ratio that fits the window, centred (black bars on the other axis). */
    fun fit(windowW: Int, windowH: Int, streamW: Int, streamH: Int): PictureRect {
        if (windowW <= 0 || windowH <= 0 || streamW <= 0 || streamH <= 0) return PictureRect(0, 0, 0, 0)
        // Compare by cross-multiplying in Long: no rounding decides which axis is the limit.
        val w: Int
        val h: Int
        if (windowW.toLong() * streamH <= windowH.toLong() * streamW) {
            w = windowW
            h = (windowW.toLong() * streamH / streamW).toInt()
        } else {
            h = windowH
            w = (windowH.toLong() * streamW / streamH).toInt()
        }
        return PictureRect((windowW - w) / 2, (windowH - h) / 2, w, h)
    }
}

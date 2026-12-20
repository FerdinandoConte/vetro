package dev.vetro.app

/**
 * What the app draws over the video (M1-9): the PC's pointer, which the PC sends apart from the
 * picture, and whether the PC shows its secure desktop. Read from `VetroCore.nativeOverlay`; the
 * bit layout is documented in `crates/vetro-client/src/overlay.rs`.
 */
data class OverlayState(
    /** Pointer hotspot in stream pixels. */
    val x: Int,
    val y: Int,
    val visible: Boolean,
    /** A position has arrived. */
    val known: Boolean,
    /** The PC shows its PIN/password prompt or a Windows permission (UAC) prompt, which Vetro cannot capture. */
    val secureDesktop: Boolean,
    /** Changes whenever a new pointer shape arrived; 0 before the first. */
    val shapeGeneration: Int,
) {
    companion object {
        fun parse(word: Long): OverlayState = OverlayState(
            x = (word and 0xffff).toInt().toShort().toInt(),
            y = ((word shr 16) and 0xffff).toInt().toShort().toInt(),
            visible = (word shr 32) and 1L == 1L,
            known = (word shr 33) and 1L == 1L,
            secureDesktop = (word shr 34) and 1L == 1L,
            shapeGeneration = ((word ushr 40) and 0xffffff).toInt(),
        )
    }
}

/** Where the pointer picture goes, in window pixels, and how much it is scaled. */
data class CursorPlacement(val left: Float, val top: Float, val scale: Float)

object CursorMap {
    /**
     * The pointer's top-left corner for a hotspot at ([x], [y]) stream pixels, inside [picture] (the
     * [Letterbox.fit] rectangle, the same one input mapping uses). The pointer is scaled with the picture,
     * so it looks as big as on the PC's monitor.
     */
    fun place(picture: PictureRect, streamW: Int, x: Int, y: Int, hotspotX: Int, hotspotY: Int): CursorPlacement {
        val scale = if (streamW > 0) picture.width.toFloat() / streamW else 0f
        return CursorPlacement(picture.left + (x - hotspotX) * scale, picture.top + (y - hotspotY) * scale, scale)
    }
}

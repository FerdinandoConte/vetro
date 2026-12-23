package dev.vetro.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.ExecutionException

/** What CameraX 1.7.0 throws without a camera, from the documentation of `ProcessCameraProvider` (#194). */
class QrScannerTest {
    @Test fun withoutABackCameraTheScannerIsUnavailable() {
        // Only a front camera: bindToLifecycle cannot resolve DEFAULT_BACK_CAMERA.
        assertFalse(cameraOpens { throw IllegalArgumentException("No available camera can be found.") })
        // No camera at all: the future of getInstance fails.
        assertFalse(cameraOpens { throw ExecutionException(RuntimeException("InitializationException")) })
    }

    @Test fun anOpenCameraIsUsedAndOurOwnMistakesAreNotHidden() {
        var opened = false
        assertTrue(cameraOpens { opened = true })
        assertTrue(opened)
        assertThrows(IllegalStateException::class.java) { cameraOpens { throw IllegalStateException("not on the main thread") } }
    }
}

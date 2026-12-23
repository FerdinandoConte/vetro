package dev.vetro.app

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModel

/**
 * The pairing screen's state. A ViewModel, so it survives a rotation (which recreates the activity) and ends with the
 * process: [link] holds the one-time token and must never go into the saved instance state, which outlives it.
 */
class PairingState : ViewModel() {
    var open by mutableStateOf(false)
        private set
    var link by mutableStateOf("")
    var error by mutableStateOf<String?>(null)

    /** The camera permission is asked for once per opening: a recreated screen must not ask over its own open dialog. */
    var cameraAsked = false

    fun show(newLink: String = link) {
        link = newLink
        error = null
        cameraAsked = false
        open = true
    }

    fun hide() {
        open = false
    }
}

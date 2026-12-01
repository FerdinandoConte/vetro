package dev.vetro.app

/** Pure rules of the discovered-hosts picker (MainActivity does the threading and the lock). */
object Discovery {
    /** How long the picker looks before it says no host was found. */
    const val HINT_AFTER_MS = 8_000L

    /** The list after [event]: keyed by name, so a refreshed record replaces the old one. */
    fun apply(list: List<BrowseEvent.Found>, event: BrowseEvent): List<BrowseEvent.Found> = when (event) {
        is BrowseEvent.Found -> list.filter { it.name != event.name } + event
        is BrowseEvent.Lost -> list.filter { it.name != event.name }
        BrowseEvent.Ended -> list
    }

    fun showNoHostsHint(timedOut: Boolean, list: List<BrowseEvent.Found>) = timedOut && list.isEmpty()

    /**
     * Whether [host] (the address a session just used) goes into the store. Only after
     * `nativePaired()` proved the pinned connection: a first pairing ([token] set), or a stored
     * host reached at a new address or port. Never from the advertisement alone.
     */
    fun shouldSave(paired: Boolean, token: ByteArray?, host: PairedHost, stored: List<PairedHost>): Boolean {
        if (!paired) return false
        if (token != null) return true
        val old = stored.firstOrNull { it.fingerprint.contentEquals(host.fingerprint) } ?: return false
        return old != host
    }
}

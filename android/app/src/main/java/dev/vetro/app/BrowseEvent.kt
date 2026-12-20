package dev.vetro.app

/**
 * What [VetroCore.nativeBrowseNext] reports. Everything comes from an unauthenticated LAN
 * record: show the name, try the addresses, but never pin the advertised fingerprint. It stays
 * private and is only compared with the pins already stored, through [Found.refresh]; a new host
 * is paired from its QR only (ARCHITECTURE section 8).
 */
sealed interface BrowseEvent {
    /** A host appeared or its record changed. [addresses]: IPv4 literals, sorted, never empty. */
    class Found(
        val name: String,
        private val fingerprint: ByteArray,
        val port: Int,
        val addresses: List<String>,
    ) : BrowseEvent {
        /**
         * The stored host this advertisement belongs to, with the address and port it is seen
         * at now; null when no stored pin matches. The stored address is kept while it is
         * advertised and on one of the tablet's own networks ([local], see
         * [PairUri.dialAddress]); otherwise the first advertised address that is, so an unplugged
         * cable or a new tethering subnet (Android 11+ picks one each time) falls back to a live
         * link. When no advertised address is on-link (a routed LAN) the stored one is kept while
         * advertised, else the first. Connect to the result: its fingerprint is the stored pin, which the TLS
         * handshake checks. Save it only once [VetroCore.nativePaired] is true for that session:
         * the address comes from an unauthenticated record, and a forged one must cost one failed
         * attempt, never the stored address.
         */
        fun refresh(paired: List<PairedHost>, local: List<Pair<String, Int>>): PairedHost? {
            val p = paired.firstOrNull { it.fingerprint.contentEquals(fingerprint) } ?: return null
            val onLink = addresses.filter { PairUri.onLink(it, local) }
            val address = when {
                p.address in onLink -> p.address
                onLink.isNotEmpty() -> onLink.first()
                p.address in addresses -> p.address
                else -> addresses.first()
            }
            return PairedHost(p.fingerprint, address, port)
        }
    }

    /** The host named [name] left (goodbye or timeout). */
    class Lost(val name: String) : BrowseEvent

    /** The browse is over: stop calling [VetroCore.nativeBrowseNext] with this handle. */
    object Ended : BrowseEvent

    companion object {
        /** A line from [VetroCore.nativeBrowseNext] (see crates/vetro-client/src/browse.rs), or null if malformed. */
        fun parse(line: String): BrowseEvent? {
            val f = line.split('\t')
            return when {
                f.size == 1 && f[0] == "E" -> Ended
                f.size == 2 && f[0] == "L" -> Lost(f[1])
                f.size == 5 && f[0] == "F" -> {
                    val fp = PairUri.hex(f[2], 32) ?: return null
                    val port = f[3].toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
                    val addresses = f[4].split(',')
                    if (addresses.any { it.isEmpty() }) return null
                    Found(f[1], fp, port, addresses)
                }
                else -> null
            }
        }
    }
}

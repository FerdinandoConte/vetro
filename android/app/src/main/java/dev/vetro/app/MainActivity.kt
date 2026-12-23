package dev.vetro.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException

/** Home (paired PCs) and the pairing screen (QR scan, or the pairing link typed or pasted). */
class MainActivity : ComponentActivity() {
    private companion object {
        const val STATE_NET_REPLY = "net_reply"
        const val STATE_NET_ASKING = "net_asking"
        const val PREF_NET_REFUSED = "net_refused" // the rationale was shown at some point: the next "no rationale" is permanent
    }

    private val main = Handler(Looper.getMainLooper())
    private lateinit var store: HostStore
    private var hosts by mutableStateOf(emptyList<PairedHost>())
    private var discovered by mutableStateOf(emptyList<BrowseEvent.Found>())
    private var timedOut by mutableStateOf(false)
    private val pairing: PairingState by viewModels()

    // The QR is read many times a second: start the stream once.
    private var starting = false

    // Android 17 local-network permission: nothing touches the LAN (browse, connect, pair) unless net is Allowed.
    private var net by mutableStateOf(LocalNetwork.Access.Allowed)
    private var netReply = LocalNetwork.Reply.Dismissed
    private var netAsking by mutableStateOf(false) // the system dialog is open
    private var netCanAsk by mutableStateOf(true) // false after a permanent refusal: only the app settings can grant
    private val askNet = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        netAsking = false
        // Reads the flag before refreshNet updates it from the rationale this answer left.
        netReply = LocalNetwork.reply(granted, shouldShowRequestPermissionRationale(LocalNetwork.PERMISSION), getPreferences(MODE_PRIVATE).getBoolean(PREF_NET_REFUSED, false))
        refreshNet() // onResume follows and starts the browse: starting it here, possibly paused, could leak its lock and thread
    }

    private fun requestNet() {
        netAsking = true
        askNet.launch(LocalNetwork.PERMISSION)
    }

    private fun refreshNet() {
        val granted = ContextCompat.checkSelfPermission(this, LocalNetwork.PERMISSION) == PackageManager.PERMISSION_GRANTED
        // Android shows the rationale after a refusal in the app and after a revoke in the settings: both are on record.
        val prefs = getPreferences(MODE_PRIVATE)
        val refused = LocalNetwork.refusedOnRecord(granted, shouldShowRequestPermissionRationale(LocalNetwork.PERMISSION), prefs.getBoolean(PREF_NET_REFUSED, false))
        prefs.edit().putBoolean(PREF_NET_REFUSED, refused).apply()
        net = LocalNetwork.access(Build.VERSION.SDK_INT, granted, netReply.refused)
        netCanAsk = netReply != LocalNetwork.Reply.Permanent
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_NET_REPLY, netReply.name)
        outState.putBoolean(STATE_NET_ASKING, netAsking)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        store = HostStore(this)
        takeLink(intent)
        netReply = savedInstanceState?.getString(STATE_NET_REPLY)?.let(LocalNetwork.Reply::valueOf) ?: LocalNetwork.Reply.Dismissed
        netAsking = savedInstanceState?.getBoolean(STATE_NET_ASKING) ?: false
        refreshNet()
        if (LocalNetwork.askAtStart(net, restored = savedInstanceState != null)) requestNet()
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()) {
                Surface(Modifier.fillMaxSize()) {
                    if (pairing.open) PairScreen() else HomeScreen()
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        takeLink(intent)
    }

    override fun onResume() {
        super.onResume()
        starting = false
        hosts = store.all()
        refreshNet() // also picks up a grant made in the app settings
        startBrowse()
    }

    override fun onPause() {
        stopBrowse()
        super.onPause()
    }

    /** One browse: its native handle, the multicast lock held around it, and a flag that drops late events. */
    private class Browse(val handle: Long, val lock: WifiManager.MulticastLock) {
        @Volatile var open = true
    }

    private var browse: Browse? = null
    private val hint = Runnable { timedOut = true }

    /** The lock goes first (the Wi-Fi chip drops multicast replies without it) and is released last. */
    private fun startBrowse() {
        if (browse != null || net != LocalNetwork.Access.Allowed) return
        // No Wi-Fi service (no Wi-Fi chip): no browse, the app stays usable.
        val lock = (applicationContext.getSystemService(WifiManager::class.java) ?: return)
            .createMulticastLock("vetro").apply { setReferenceCounted(false); acquire() }
        discovered = emptyList()
        timedOut = false
        val handle = VetroCore.nativeBrowseStart()
        if (handle == 0L) {
            lock.release()
            timedOut = true // nothing can be found: show the hint now
            return
        }
        val b = Browse(handle, lock)
        browse = b
        main.postDelayed(hint, Discovery.HINT_AFTER_MS)
        // nativeBrowseNext blocks: its own thread, like the QR analyser. It ends on Ended or a bad line.
        Thread {
            while (b.open) {
                val line = VetroCore.nativeBrowseNext(handle, 1000) ?: continue
                val event = BrowseEvent.parse(line) ?: break
                if (event == BrowseEvent.Ended) break
                main.post { if (b.open) discovered = Discovery.apply(discovered, event) }
            }
            // Ended or a bad line: free the handle and the lock now, not at onPause.
            main.post { if (browse === b) stopBrowse() }
        }.start()
    }

    private fun stopBrowse() {
        val b = browse ?: return
        browse = null
        b.open = false
        main.removeCallbacks(hint)
        VetroCore.nativeBrowseStop(b.handle)
        b.lock.release()
    }

    /** `vetro://pair?...` opened from outside (adb, a link) only fills the field: the owner confirms. */
    private fun takeLink(intent: Intent) {
        val data = intent.data?.toString() ?: return
        pairing.show(data)
        // Taken once: a recreation must not put it back over what the owner did since, nor the used token after Pair.
        setIntent(Intent(intent).setData(null))
    }

    /** False (and nothing started) while the local-network permission is missing. */
    private fun startStream(host: String, port: Int, fingerprint: ByteArray, token: ByteArray?): Boolean {
        if (net != LocalNetwork.Access.Allowed) return false
        if (starting) return true
        starting = true
        startActivity(
            Intent(this, StreamActivity::class.java)
                .putExtra(StreamActivity.EXTRA_HOST, host)
                .putExtra(StreamActivity.EXTRA_PORT, port)
                .putExtra(StreamActivity.EXTRA_FP, PairUri.toHex(fingerprint))
                .apply { token?.let { putExtra(StreamActivity.EXTRA_TOKEN, PairUri.toHex(it)) } },
        )
        return true
    }

    private fun pair(text: String) {
        val uri = PairUri.parse(text)
        if (uri == null) {
            pairing.error = "This is not a Vetro pairing code."
            return
        }
        // shortcut: one address is tried, the best by PairUri.dialAddress; try the others in turn if it fails.
        if (!startStream(uri.dialAddress(localNetworks()), uri.port, uri.fingerprint, uri.token)) {
            pairing.error = "Allow local network access first (see above), then tap Pair again."
            return
        }
        // The token is single-use: do not keep it in the field.
        pairing.link = ""
        pairing.hide()
    }

    /** The tablet's IPv4 addresses with prefix length, USB tethering included (rndis0, ncm0). */
    private fun localNetworks(): List<Pair<String, Int>> = try {
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty().filter { it.isUp }.flatMap { i ->
            i.interfaceAddresses.mapNotNull { a ->
                (a.address as? Inet4Address)?.hostAddress?.let { it to a.networkPrefixLength.toInt() }
            }
        }
    } catch (e: SocketException) {
        emptyList() // the first address, as before
    }

    /** Shown instead of a silent failure while the local-network permission is missing. */
    @Composable
    private fun NetworkNotice() {
        if (net == LocalNetwork.Access.Allowed) return
        Column(Modifier.semantics { liveRegion = LiveRegionMode.Polite }, verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                "Vetro needs the Local network (Nearby devices) permission to find and reach your PC. " +
                    "Without it nothing can be found or connected." +
                    if (netCanAsk) "" else " Android will not ask again: turn it on in the app settings.",
                color = MaterialTheme.colorScheme.error,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                if (netCanAsk) Button(onClick = { requestNet() }) { Text("Allow local network") }
                TextButton(onClick = {
                    startActivity(
                        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)),
                    )
                }) { Text("Open app settings") }
            }
        }
    }

    @Composable
    private fun HomeScreen() {
        Column(Modifier.safeDrawingPadding().padding(24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Vetro", style = MaterialTheme.typography.headlineMedium)
            NetworkNotice()
            if (hosts.isEmpty()) Text("No PC paired yet.")
            for (h in hosts) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    Column {
                        Text("${h.address}:${h.port}")
                        Text(PairUri.toHex(h.fingerprint).take(16), style = MaterialTheme.typography.bodySmall)
                    }
                    Row {
                        TextButton(onClick = { store.remove(h); hosts = store.all() }) { Text("Forget") }
                        Button(
                            onClick = { startStream(h.address, h.port, h.fingerprint, null) },
                            enabled = net == LocalNetwork.Access.Allowed,
                        ) { Text("Connect") }
                    }
                }
            }
            Text("PCs on this Wi-Fi", style = MaterialTheme.typography.titleMedium)
            if (Discovery.showNoHostsHint(timedOut, discovered)) {
                Text("No PC found. Check that the tablet and the PC are on the same Wi-Fi and that the PC network is set to Private.")
            }
            val local = if (discovered.isEmpty()) emptyList() else localNetworks() // read when the list changes
            for (f in discovered) {
                // A stored pin seen at its current address: connect with the pin. Unknown hosts are for information only.
                val known = f.refresh(hosts, local)
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    Column {
                        Text(f.name)
                        Text(
                            if (known != null) "${known.address}:${known.port}" else "Not paired: use Pair a new PC",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    if (known != null) {
                        Button(
                            onClick = { startStream(known.address, known.port, known.fingerprint, null) },
                            enabled = net == LocalNetwork.Access.Allowed,
                        ) { Text("Connect") }
                    }
                }
            }
            Button(onClick = { pairing.show() }) { Text("Pair a new PC") }
        }
    }

    @Composable
    private fun PairScreen() {
        var granted by remember {
            mutableStateOf(
                ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED,
            )
        }
        var noCamera by remember { mutableStateOf(false) }
        val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted = it }
        // One system dialog at a time: the camera waits for the local-network question.
        LaunchedEffect(netAsking) {
            if (!granted && !netAsking && !pairing.cameraAsked) {
                pairing.cameraAsked = true
                ask.launch(Manifest.permission.CAMERA)
            }
        }
        Column(Modifier.safeDrawingPadding().padding(24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Pair a new PC", style = MaterialTheme.typography.headlineMedium)
            NetworkNotice()
            if (granted && !noCamera) {
                QrScanner(this@MainActivity, Modifier.fillMaxWidth().height(280.dp), onUnavailable = { noCamera = true }) { text ->
                    main.post { pair(text) }
                }
            } else {
                Text((if (granted) "No back camera found." else "The camera is off.") + " Type or paste the pairing link below instead.")
            }
            OutlinedTextField(
                value = pairing.link,
                onValueChange = { pairing.link = it; pairing.error = null },
                label = { Text("Pairing link (vetro://pair?...)") },
                modifier = Modifier.fillMaxWidth(),
            )
            pairing.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = { pair(pairing.link) }) { Text("Pair") }
                TextButton(onClick = { pairing.hide() }) { Text("Back") }
            }
        }
    }
}

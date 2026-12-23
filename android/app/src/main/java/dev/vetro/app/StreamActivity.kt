package dev.vetro.app

import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Choreographer
import android.view.Gravity
import android.view.InputDevice
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.addCallback
import kotlin.math.roundToInt

/**
 * Full-screen stream: an immersive SurfaceView the Rust client decodes into, held at the panel's
 * highest refresh rate, screen kept on (#144: not through minutes without a stream, [ScreenGate]), with a small HUD (state, the vsync rate this window
 * really gets and the latency of each stage, #168). Touch and pen on the
 * picture go to the PC ([InputMapper], unbuffered: every sample as the panel reports it); a
 * three-finger tap also shows or hides the HUD (ARCHITECTURE section 6.1). The PC's pointer is drawn
 * over the picture (it travels apart from the video), and a banner says when the PC shows its secure
 * desktop (M1-9). Back, by gesture or key, ends the session and returns to [MainActivity] (#129); during a
 * live stream only a second Back does, after a hint (#147, [LeaveGate]).
 */
class StreamActivity : ComponentActivity(), SurfaceHolder.Callback {
    companion object {
        const val EXTRA_HOST = "host"
        const val EXTRA_PORT = "port"
        const val EXTRA_FP = "fp"
        const val EXTRA_TOKEN = "token"
        private const val BARS_SHOWN_MS = 3000L
    }

    private val ui = Handler(Looper.getMainLooper())
    private lateinit var hud: TextView
    private lateinit var store: HostStore
    private lateinit var host: PairedHost
    private var token: ByteArray? = null // first connection only; dropped once the pairing is confirmed
    private var addressChecked = false
    private val wifiLock by lazy { // null on a device without Wi-Fi
        applicationContext.getSystemService(WifiManager::class.java)
            ?.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "vetro-stream")
            ?.apply { setReferenceCounted(false) }
    }
    private var handle = 0L
    private var hudVisible = true
    private var vsyncCount = 0
    private var vsyncFps = 0
    private var message = "Connecting..."
    private var latency: String? = null
    private var streamW = 0 // the size sent to the host: the panel mode, landscape; the picture keeps this ratio in any window
    private var streamH = 0
    private lateinit var root: FrameLayout
    private val input = InputMapper { records, count ->
        if (handle != 0L) VetroCore.nativeInput(handle, System.nanoTime(), records, count)
    }
    private lateinit var cursor: ImageView
    private lateinit var blank: View // black cover over the SurfaceView: hiding the SurfaceView itself would destroy its Surface and stop the session
    private var showPicture = true
    private var streamedAt = 0L // elapsedRealtime of the session start or of the last poll that saw it streaming
    private lateinit var banner: TextView
    private var askedToLeaveAt: Long? = null
    private var leaveHint: Toast? = null
    private var shapeGeneration = 0
    private var hotspotX = 0
    private var hotspotY = 0

    private val rehideBars = Runnable { hideSystemBars() }

    // The Rust session thread is the only writer of state; reading it here is cheap, so poll.
    private val poll = object : Runnable {
        override fun run() {
            refresh()
            if (handle != 0L) ui.postDelayed(this, 250)
        }
    }
    private val vsync = object : Choreographer.FrameCallback {
        override fun doFrame(frameTimeNanos: Long) {
            vsyncCount++
            drawOverlay()
            Choreographer.getInstance().postFrameCallback(this)
        }
    }
    private val fpsTick = object : Runnable {
        override fun run() {
            vsyncFps = vsyncCount
            vsyncCount = 0
            showHud()
            ui.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Restored from Recents after the permission was revoked: MainActivity's gate was not passed.
        if (LocalNetwork.access(Build.VERSION.SDK_INT, checkSelfPermission(LocalNetwork.PERMISSION) == PackageManager.PERMISSION_GRANTED, false) != LocalNetwork.Access.Allowed) {
            Toast.makeText(this, "Allow local network access in the Vetro app, then connect again.", Toast.LENGTH_LONG).show()
            finish()
            return
        }
        val fp = PairUri.hex(intent.getStringExtra(EXTRA_FP), 32)
        val addr = intent.getStringExtra(EXTRA_HOST)
        val port = intent.getIntExtra(EXTRA_PORT, 0)
        if (fp == null || addr == null || port !in 1..65535) {
            finish()
            return
        }
        host = PairedHost(fp, addr, port)
        token = PairUri.hex(intent.getStringExtra(EXTRA_TOKEN), 16)
        store = HostStore(this)

        val mode = display?.let { bestMode(it) }
        window.attributes = window.attributes.also {
            it.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            mode?.let { m -> it.preferredDisplayModeId = m.modeId }
        }
        // From API 35 (our target) windows are edge-to-edge already and the call is deprecated.
        if (Build.VERSION.SDK_INT < 35) window.setDecorFitsSystemWindows(false)

        mode?.let { setStreamSize(it) }
        val surfaceView = SurfaceView(this)
        surfaceView.holder.addCallback(this)
        hud = TextView(this).apply {
            setTextColor(Color.WHITE)
            setBackgroundColor(0x99000000.toInt())
            typeface = Typeface.MONOSPACE
            textSize = 14f
            setPadding(24, 12, 24, 12)
        }
        cursor = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_XY
            pivotX = 0f
            pivotY = 0f
            visibility = View.GONE
        }
        blank = View(this).apply {
            setBackgroundColor(Color.BLACK)
            visibility = View.GONE
        }
        banner = TextView(this).apply {
            text = "The PC shows its sign-in prompt or a Windows permission prompt, which Vetro cannot show. The picture comes back when it closes."
            setTextColor(Color.WHITE)
            setBackgroundColor(0xCC202020.toInt())
            textSize = 16f
            gravity = Gravity.CENTER
            setPadding(32, 20, 32, 20)
            visibility = View.GONE
        }
        root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            keepScreenOn = true // the window's FLAG_KEEP_SCREEN_ON while this is set
            addView(surfaceView, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER))
            // Draws nothing, but keeps the whole window composited: Android cuts the pointer out of the SurfaceView's
            // transparent region only at a layout, so a pointer moved between two layouts was clipped away (#127).
            addView(View(this@StreamActivity), FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            addView(blank, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            addView(cursor, FrameLayout.LayoutParams(0, 0, Gravity.TOP or Gravity.START))
            addView(banner, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL))
            addView(hud, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.START))
            // MediaCodec scales to the whole surface, so the surface itself takes the stream's shape.
            addOnLayoutChangeListener { _, l, t, r, b, _, _, _, _ ->
                val p = Letterbox.fit(r - l, b - t, streamW, streamH)
                input.picture = p // the same rectangle the picture is drawn in
                val lp = surfaceView.layoutParams
                if (p.width > 0 && (lp.width != p.width || lp.height != p.height)) {
                    lp.width = p.width
                    lp.height = p.height
                    surfaceView.layoutParams = lp
                }
            }
        }
        // Touches start on the SurfaceView, which does not take them, so they come back to root.
        root.setOnTouchListener { _, ev -> onPointer(ev) }
        root.setOnHoverListener { _, ev -> input.onMotion(ev) }
        // With BEHAVIOR_DEFAULT the bars a swipe reveals stay until we hide them again.
        root.setOnApplyWindowInsetsListener { _, insets ->
            ui.removeCallbacks(rehideBars)
            if (insets.isVisible(WindowInsets.Type.statusBars()) || insets.isVisible(WindowInsets.Type.navigationBars())) {
                ui.postDelayed(rehideBars, BARS_SHOWN_MS)
            }
            insets
        }
        setContentView(root)
        root.requestUnbufferedDispatch(InputDevice.SOURCE_CLASS_POINTER) // once attached to the window
        hideSystemBars() // after setContentView: before it there is no decor view and the platform getter throws (issue #20)
        onBackPressedDispatcher.addCallback(this) { onBack() } // gesture and key, on every Android version
        showHud()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) hideSystemBars()
    }

    override fun onResume() {
        super.onResume()
        if (!::hud.isInitialized) return // bad extras: onCreate finished the activity
        Choreographer.getInstance().postFrameCallback(vsync)
        ui.post(fpsTick)
    }

    override fun onPause() {
        Choreographer.getInstance().removeFrameCallback(vsync)
        ui.removeCallbacks(fpsTick)
        super.onPause()
    }

    private fun onBack() {
        val state = if (handle == 0L) VetroCore.STATE_ENDED else VetroCore.nativeState(handle)
        val now = SystemClock.elapsedRealtime()
        if (LeaveGate.leaves(state, now, askedToLeaveAt)) {
            leaveHint?.cancel() // or it would stay over the home screen
            finish()
        } else {
            askedToLeaveAt = now
            // A Toast: screen readers announce it.
            leaveHint = Toast.makeText(this, "Go back again to leave", Toast.LENGTH_LONG).also { it.show() }
        }
    }

    private fun onPointer(event: MotionEvent): Boolean {
        input.onMotion(event)
        if (event.actionMasked == MotionEvent.ACTION_POINTER_DOWN && event.pointerCount == 3) {
            hudVisible = !hudVisible
            showHud()
        }
        return true
    }

    private fun hideSystemBars() {
        window.insetsController?.let {
            it.hide(WindowInsets.Type.systemBars())
            // Not the transient ("sticky") behaviour: Android turns the Back gesture off while it hides the bars (#129). API 30 has the same value as BEHAVIOR_SHOW_BARS_BY_SWIPE.
            it.systemBarsBehavior = WindowInsetsController.BEHAVIOR_DEFAULT
        }
    }

    /** The stream is the panel mode in landscape, whatever the window's shape. Returns true when the size changed. */
    private fun setStreamSize(m: android.view.Display.Mode): Boolean {
        val w = maxOf(m.physicalWidth, m.physicalHeight)
        val h = minOf(m.physicalWidth, m.physicalHeight)
        val changed = w != streamW || h != streamH
        streamW = w
        streamH = h
        return changed
    }

    /** The highest refresh rate the panel offers at its current resolution. */
    private fun bestMode(d: android.view.Display): android.view.Display.Mode {
        val cur = d.mode
        return d.supportedModes
            .filter { it.physicalWidth == cur.physicalWidth && it.physicalHeight == cur.physicalHeight }
            .maxByOrNull { it.refreshRate } ?: cur
    }

    override fun surfaceCreated(holder: SurfaceHolder) {}

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (handle != 0L) return
        val d = display ?: return
        val mode = bestMode(d)
        if (setStreamSize(mode)) root.requestLayout() // the mode changed while the activity was away
        // Ask the compositor to hold the panel at the stream rate. API 30 has no strategy argument;
        // from API 31 CHANGE_FRAME_RATE_ALWAYS also lets it switch modes (even with a visible seam) to get there.
        if (Build.VERSION.SDK_INT >= 31) {
            holder.surface.setFrameRate(
                mode.refreshRate,
                Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                Surface.CHANGE_FRAME_RATE_ALWAYS,
            )
        } else {
            holder.surface.setFrameRate(mode.refreshRate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
        }
        handle = VetroCore.nativeStart(
            holder.surface,
            host.address,
            host.port,
            host.fingerprint,
            token,
            filesDir.resolve("identity.bin").path,
            streamW,
            streamH,
            (mode.refreshRate * 1000).roundToInt(),
            resources.displayMetrics.densityDpi,
            addressChecked, // the pinned PC already answered at this address in this activity
        )
        input.reset() // the new session's host has no pointers
        showPicture = true
        blank.visibility = View.GONE
        streamedAt = SystemClock.elapsedRealtime()
        root.keepScreenOn = handle != 0L // no handle, no poll to clear it later
        message = if (handle == 0L) "Invalid connection settings." else "Connecting to ${host.address}:${host.port}..."
        if (handle != 0L) ui.post(poll)
        showHud()
    }

    /**
     * Stops the session first, so the Rust decoder normally ends before its Surface does. That waits
     * at most 500 ms; after that the session thread's own window reference keeps the window valid.
     */
    override fun surfaceDestroyed(holder: SurfaceHolder) {
        ui.removeCallbacks(poll)
        if (handle == 0L) return
        cursor.visibility = View.GONE
        banner.visibility = View.GONE
        shapeGeneration = 0 // the next session sends its own shape
        savePairing()
        VetroCore.nativeStop(handle)
        handle = 0L
        wifiLock?.release()
    }

    /**
     * Persist the host only once the pinned connection proved it (`nativePaired`), never before:
     * a first pairing, or a stored host that answered at a new address (see [Discovery.shouldSave]).
     */
    private fun savePairing() {
        if (addressChecked || !VetroCore.nativePaired(handle)) return
        addressChecked = true // decide once per activity
        if (Discovery.shouldSave(token, host, store.all())) store.save(host)
        token = null
        intent.removeExtra(EXTRA_TOKEN)
    }

    private fun refresh() {
        savePairing()
        val state = VetroCore.nativeState(handle)
        if (WifiGate.hold(state)) wifiLock?.acquire() else wifiLock?.release() // repeats do nothing: not reference-counted
        showPicture = PictureGate.show(state)
        blank.visibility = if (showPicture) View.GONE else View.VISIBLE
        message = when (state) {
            VetroCore.STATE_CONNECTING -> "Connecting to ${host.address}:${host.port}..."
            VetroCore.STATE_STREAMING -> "Streaming"
            VetroCore.STATE_ENDED -> "The session ended."
            VetroCore.STATE_NOT_PAIRED -> "Not paired: the code was wrong, used or expired. Go back and pair again."
            VetroCore.STATE_HOST_ERROR -> "PC error: the PC could not start or keep the stream. Open Vetro on the PC to see why, then connect again."
            VetroCore.STATE_RECONNECTING -> "PC error: reconnecting..."
            VetroCore.STATE_NETWORK_LOST -> "Connection lost: reconnecting... Check the Wi-Fi and that the PC engine is running."
            VetroCore.STATE_STALLED -> "No picture: the stream is stuck. Go back and connect again."
            VetroCore.STATE_HOST_SETUP -> "The PC is not ready for this tablet: its virtual monitor is missing or does not offer this screen mode. Look at Vetro on the PC to fix it, then connect again."
            else -> "Connection failed. Check the Wi-Fi, the address and that the PC engine is running."
        }
        // With the HUD off nothing is computed.
        latency = if (hudVisible && state == VetroCore.STATE_STREAMING) VetroCore.nativeHud(handle) else null
        val now = SystemClock.elapsedRealtime()
        if (state == VetroCore.STATE_STREAMING) streamedAt = now
        root.keepScreenOn = ScreenGate.keepOn(state, now - streamedAt)
        showHud()
    }

    /** Once per vsync: the PC's pointer over the picture, and the secure-desktop banner. */
    private fun drawOverlay() {
        if (handle == 0L) return
        val o = OverlayState.parse(VetroCore.nativeOverlay(handle))
        banner.visibility = if (o.secureDesktop && showPicture) View.VISIBLE else View.GONE
        if (o.shapeGeneration != shapeGeneration) {
            shapeGeneration = o.shapeGeneration
            VetroCore.nativeCursorShape(handle)?.let { s ->
                val (w, h) = s[0] to s[1]
                hotspotX = s[2]
                hotspotY = s[3]
                cursor.setImageBitmap(Bitmap.createBitmap(s, 4, w, w, h, Bitmap.Config.ARGB_8888))
                cursor.layoutParams = cursor.layoutParams.also { it.width = w; it.height = h }
            }
        }
        val show = showPicture && o.known && o.visible && shapeGeneration != 0
        cursor.visibility = if (show) View.VISIBLE else View.GONE
        if (!show) return
        val picture = Letterbox.fit(root.width, root.height, streamW, streamH)
        val p = CursorMap.place(picture, streamW, o.x, o.y, hotspotX, hotspotY)
        cursor.translationX = p.left
        cursor.translationY = p.top
        cursor.scaleX = p.scale
        cursor.scaleY = p.scale
    }

    private fun showHud() {
        // Problems stay on screen even with the HUD switched off.
        val problem = message.startsWith("Not paired") || message.startsWith("PC error") || message.startsWith("Connection failed") || message.startsWith("Connection lost") || message.startsWith("No picture") || message.startsWith("Invalid")
        hud.visibility = if (hudVisible || problem) View.VISIBLE else View.GONE
        val rate = display?.refreshRate?.roundToInt() ?: 0
        hud.text = "$message\npanel $rate Hz, vsync $vsyncFps/s" + (latency?.let { "\n$it" } ?: "")
    }
}

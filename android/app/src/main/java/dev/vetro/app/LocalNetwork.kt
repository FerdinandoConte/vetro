package dev.vetro.app

/**
 * Rules of the Android 17 local-network permission (ARCHITECTURE 6.1). The permission exists from
 * API 37 and only binds an app that targets 37 (ours does); on API 36 and lower the INTERNET
 * permission already covers the LAN, so nothing is asked.
 */
object LocalNetwork {
    /** A string, not `Manifest.permission.ACCESS_LOCAL_NETWORK`: the app's minSdk is 30. */
    const val PERMISSION = "android.permission.ACCESS_LOCAL_NETWORK"
    private const val FIRST_API = 37

    enum class Access { Allowed, Ask, Denied }

    /**
     * [granted] is the current `checkSelfPermission`; [refused] is whether the last request this run was
     * refused. Granted wins, so a grant made in the app settings is picked up on return.
     */
    fun access(sdkInt: Int, granted: Boolean, refused: Boolean): Access = when {
        sdkInt < FIRST_API || granted -> Access.Allowed
        refused -> Access.Denied
        else -> Access.Ask
    }
}

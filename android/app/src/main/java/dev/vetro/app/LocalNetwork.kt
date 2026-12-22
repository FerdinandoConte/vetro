package dev.vetro.app

/**
 * Rules of the Android 17 local-network permission (ARCHITECTURE 6.1). The permission exists from
 * API 37 and only binds an app that targets 37 (ours does); on API 36 and lower the INTERNET
 * permission already covers the LAN, so nothing is asked.
 */
object LocalNetwork {
    /** Same value as `Manifest.permission.ACCESS_LOCAL_NETWORK` (compileSdk 37 inlines it; the literal keeps this file free of Android types). */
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

    /** [Dismissed] is also "never asked": Android reports neither as a refusal. */
    enum class Reply(val refused: Boolean) { Granted(false), Dismissed(false), Refused(true), Permanent(true) }

    /**
     * Reads the result of a request. A closed dialog and a permanent refusal both come back as "not granted,
     * no rationale"; they differ only by [refusedBefore] (a persisted flag: an earlier answer was a refusal
     * that still showed the rationale). The first refusal shows the rationale ([rationale] true), so the next
     * "no rationale" after it is the system's "do not ask again", also on a later run of the app.
     */
    fun reply(granted: Boolean, rationale: Boolean, refusedBefore: Boolean) = when {
        granted -> Reply.Granted
        rationale -> Reply.Refused
        refusedBefore -> Reply.Permanent
        else -> Reply.Dismissed
    }

    /**
     * The persisted [reply] flag after Android's current answer: a grant clears it, a rationale on screen (after a
     * refusal in the app, or a revoke in the app settings) sets it, anything else keeps it. MainActivity applies it on
     * every refresh (create, resume, after each answer), so a refusal is on record before the answer that makes it
     * permanent.
     */
    fun refusedOnRecord(granted: Boolean, rationale: Boolean, before: Boolean) = when {
        granted -> false
        rationale -> true
        else -> before
    }

    /**
     * Ask when the screen first opens, not when it is recreated (rotation): a recreated screen would
     * ask again after a refusal, or turn a dialog still open into an empty, fake refusal.
     */
    fun askAtStart(access: Access, restored: Boolean) = access == Access.Ask && !restored
}

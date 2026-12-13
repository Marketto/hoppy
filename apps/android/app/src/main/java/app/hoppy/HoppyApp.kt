package app.hoppy

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import android.provider.Settings
import app.hoppy.audio.Music
import app.hoppy.core.CallbackRequest
import app.hoppy.core.DeviceInfo
import app.hoppy.core.DiscoveryNode
import app.hoppy.core.KnownPeers
import app.hoppy.core.Peer
import app.hoppy.legal.Legal
import app.hoppy.legal.LegalVersion
import app.hoppy.security.Security
import app.hoppy.ui.RecentTarget
import app.hoppy.ui.ShareTargets
import app.hoppy.ui.TextActivity
import app.hoppy.ui.theme.HoppyTheme
import app.hoppy.update.Updater
import java.util.UUID
import java.util.concurrent.CopyOnWriteArraySet
import kotlin.concurrent.thread

class HoppyApp : Application() {
    override fun onCreate() {
        super.onCreate()
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannels(
            listOf(
                NotificationChannel(CH_RECEIVER, getString(R.string.channel_receiver), NotificationManager.IMPORTANCE_LOW),
                NotificationChannel(CH_INCOMING, getString(R.string.channel_incoming), NotificationManager.IMPORTANCE_HIGH),
                // "Received files": default importance = system default sound. The id stays
                // "done" so users keep any per-channel setting they already made.
                NotificationChannel(CH_DONE, getString(R.string.channel_done), NotificationManager.IMPORTANCE_DEFAULT),
                // "Updates": new version available, download progress (silent), errors.
                NotificationChannel(CH_UPDATES, getString(R.string.channel_updates), NotificationManager.IMPORTANCE_DEFAULT),
                // "Security warnings": refused senders (changed key, plaintext from a device that
                // encrypts), possible code guessing (docs/protocol.md §7).
                NotificationChannel(CH_SECURITY, getString(R.string.channel_security), NotificationManager.IMPORTANCE_HIGH),
                // "Messages": text received from linked or other devices (docs/protocol.md §8).
                NotificationChannel(CH_MESSAGES, getString(R.string.channel_messages), NotificationManager.IMPORTANCE_DEFAULT),
            ),
        )
        // Before anything reads the device id: a new key comes with a new id (Security).
        Security.loadKey(this)
        Security.warm(this)
        Music.init(this)
        Updater.init(this)
        // Unsent texts left by a killed process ("Send text"): deleted once, off the main thread.
        val app = this
        thread(name = "hoppy-text-prune") { TextActivity.store(app).pruneOnce() }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        Music.trimMemory()
    }

    companion object {
        const val CH_RECEIVER = "receiver"
        const val CH_INCOMING = "incoming"
        const val CH_DONE = "done"
        const val CH_UPDATES = "updates"
        const val CH_SECURITY = "security"
        const val CH_MESSAGES = "messages"
    }
}

/** Small preference store: identity, theme, auto-accept, music, update check, legal acceptance. */
object Prefs {
    private fun sp(ctx: Context) = ctx.getSharedPreferences("hoppy", Context.MODE_PRIVATE)

    fun device(ctx: Context): DeviceInfo {
        val p = sp(ctx)
        val id = p.getString("device_id", null) ?: UUID.randomUUID().toString().also {
            p.edit().putString("device_id", it).apply()
        }
        return DeviceInfo(id, deviceName(ctx), "android")
    }

    /**
     * A new device key was created (first run, key replaced): a new id goes with it, so peers
     * see a New device instead of a changed key (protocol §7.5). Called by `Security` only.
     */
    fun resetDeviceId(ctx: Context) {
        sp(ctx).edit().putString("device_id", UUID.randomUUID().toString()).commit()
    }

    fun deviceName(ctx: Context): String =
        sp(ctx).getString("device_name", null)
            ?: Settings.Global.getString(ctx.contentResolver, Settings.Global.DEVICE_NAME)
            ?: Build.MODEL

    fun setDeviceName(ctx: Context, name: String) {
        sp(ctx).edit().putString("device_name", name.trim().take(64)).apply()
    }

    /** Stored theme; pre-v2 values KAWAII / PRO migrate to PURIKURA / NIGHT. */
    fun theme(ctx: Context): HoppyTheme =
        HoppyTheme.fromStored(sp(ctx).getString("theme", null)) ?: HoppyTheme.DEFAULT

    fun setTheme(ctx: Context, theme: HoppyTheme) {
        sp(ctx).edit().putString("theme", theme.name).apply()
    }

    /**
     * First-run flag: the theme picker is the "installation-time" choice. Users of the
     * old two-theme app already picked (or saw) a theme, so a stored theme counts.
     */
    fun themeChosen(ctx: Context): Boolean =
        sp(ctx).getBoolean("theme_chosen", false) || sp(ctx).contains("theme")

    fun setThemeChosen(ctx: Context, value: Boolean) {
        sp(ctx).edit().putBoolean("theme_chosen", value).apply()
    }

    /** Off by default: anyone on the network could otherwise push files. */
    fun autoAccept(ctx: Context): Boolean = sp(ctx).getBoolean("auto_accept", false)

    fun setAutoAccept(ctx: Context, value: Boolean) {
        sp(ctx).edit().putBoolean("auto_accept", value).apply()
    }

    /** Theme music on the sender (overflow menu); on by default. */
    fun music(ctx: Context): Boolean = sp(ctx).getBoolean("music", true)

    fun setMusic(ctx: Context, value: Boolean) {
        sp(ctx).edit().putBoolean("music", value).apply()
    }

    /** Devices recently sent to, most recent first (share-sheet shortcuts, `ShareShortcuts`). */
    fun recentTargets(ctx: Context): List<RecentTarget> =
        ShareTargets.decode(sp(ctx).getString("recent_targets", null))

    fun setRecentTargets(ctx: Context, list: List<RecentTarget>) {
        sp(ctx).edit().putString("recent_targets", ShareTargets.encode(list)).apply()
    }

    /** Last update check (epoch ms), see `update/Updater.kt`. */
    fun updateCheckedAt(ctx: Context): Long = sp(ctx).getLong("update_checked_at", 0L)

    fun setUpdateCheckedAt(ctx: Context, value: Long) {
        sp(ctx).edit().putLong("update_checked_at", value).apply()
    }

    /** Newest release version seen on GitHub (without the leading "v"). */
    fun latestVersion(ctx: Context): String? = sp(ctx).getString("update_latest", null)

    /** Release tag of [latestVersion] as published (e.g. "v0.2.0"): the APK is fetched from it. */
    fun latestTag(ctx: Context): String? = sp(ctx).getString("update_latest_tag", null)

    fun setLatestRelease(ctx: Context, version: String, tag: String) {
        sp(ctx).edit().putString("update_latest", version).putString("update_latest_tag", tag).apply()
    }

    /** Version the "update available" notification was posted for (once per version). */
    fun updateNotified(ctx: Context): String? = sp(ctx).getString("update_notified", null)

    fun setUpdateNotified(ctx: Context, value: String) {
        sp(ctx).edit().putString("update_notified", value).apply()
    }

    /**
     * Accepted terms + privacy versions (docs/legal/README.md), null before the first
     * acceptance. Accepted at [legalAcceptedAt] (epoch ms).
     */
    fun legalAccepted(ctx: Context): LegalVersion? {
        val p = sp(ctx)
        if (!p.contains("legal_terms") || !p.contains("legal_privacy")) return null
        return LegalVersion(p.getInt("legal_terms", 0), p.getInt("legal_privacy", 0))
    }

    fun legalAcceptedAt(ctx: Context): Long = sp(ctx).getLong("legal_accepted_at", 0L)

    /** Synchronous (commit): discovery may start right after. */
    fun setLegalAccepted(ctx: Context, version: LegalVersion, at: Long) {
        sp(ctx).edit()
            .putInt("legal_terms", version.terms)
            .putInt("legal_privacy", version.privacy)
            .putLong("legal_accepted_at", at)
            .commit()
    }

    /** Secret carried by our own update notification (MainActivity is exported). */
    fun updateToken(ctx: Context): String {
        val p = sp(ctx)
        return p.getString("update_token", null) ?: UUID.randomUUID().toString().also {
            p.edit().putString("update_token", it).apply()
        }
    }
}

/**
 * Process-wide discovery: one UDP socket on port 47470 shared by screens and the
 * receiver service (reference counted), plus the Wi-Fi multicast lock.
 * Screens subscribe here, not on the DiscoveryNode, so a restart keeps listeners.
 */
object Node {
    @Volatile private var discovery: DiscoveryNode? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var users = 0
    private val listeners = CopyOnWriteArraySet<(List<Peer>) -> Unit>()
    private val forward: (List<Peer>) -> Unit = { peers -> listeners.forEach { it(peers) } }

    /** TCP port of the running receiver, 0 when not receiving (send-only). */
    @Volatile var receivePort: Int = 0
        set(value) {
            field = value
            discovery?.transferPort = value
        }

    /**
     * Answers callback requests (spec §6) while the receiver runs; null otherwise. Kept
     * here so it survives [restart]. Only consulted while [receivePort] != 0.
     */
    @Volatile var callbackHandler: ((CallbackRequest) -> Unit)? = null
        set(value) {
            field = value
            discovery?.callbackHandler = value
        }

    fun addListener(l: (List<Peer>) -> Unit) { listeners += l }
    fun removeListener(l: (List<Peer>) -> Unit) { listeners -= l }
    fun peers(): List<Peer> = discovery?.peers().orEmpty()
    fun refresh() { discovery?.refresh() }

    /**
     * The running node (bound to UDP 47470), for sending with a callback fallback; null
     * when nobody holds it. Callers that block on it must [acquire] it first.
     */
    fun node(): DiscoveryNode? = discovery

    /**
     * Holds the node (starts it for the first user). Returns false, and holds nothing, while
     * the terms are not accepted (`Legal`): no UDP traffic before the first-run modal. Callers
     * [release] only after a `true`.
     */
    @Synchronized
    fun acquire(ctx: Context): Boolean {
        val app = ctx.applicationContext
        if (!Legal.accepted(app)) return false
        users++
        if (discovery != null) return true
        multicastLock = app.getSystemService(WifiManager::class.java)
            ?.createMulticastLock("hoppy-discovery")
            ?.apply { setReferenceCounted(false); acquire() }
        discovery = newNode(app)
        return true
    }

    @Synchronized
    fun release() {
        if (users == 0) return
        users--
        if (users == 0) {
            discovery?.stop()
            discovery = null
            multicastLock?.release()
            multicastLock = null
        }
    }

    /** Restart with the current identity (after a rename). */
    @Synchronized
    fun restart(ctx: Context) {
        val old = discovery ?: return
        old.removeListener(forward)
        old.stop()
        discovery = newNode(ctx.applicationContext)
    }

    private fun newNode(app: Context): DiscoveryNode =
        DiscoveryNode(Prefs.device(app)).also {
            it.transferPort = receivePort
            it.callbackHandler = callbackHandler
            it.links = Security.links // advertises `links`, keeps links alive / ends them (§8.4)
            // Trusted or linked devices stay listed through an id flood (spec §2 rule 7); the
            // trust store is opened lazily, on the discovery thread.
            it.isProtected = KnownPeers({ Security.trust(app) }, Security.links)
            it.addListener(forward)
            it.start()
        }
}

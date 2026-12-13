package app.hoppy.ui

import android.app.Activity
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.util.Log
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.IntentCompat
import androidx.core.view.isVisible
import androidx.lifecycle.Lifecycle
import app.hoppy.Node
import app.hoppy.Prefs
import app.hoppy.R
import app.hoppy.audio.Music
import app.hoppy.core.DiscoveryNode
import app.hoppy.core.KeyChangedException
import app.hoppy.core.LinkAi
import app.hoppy.core.LinkDir
import app.hoppy.core.LinkRules
import app.hoppy.core.LinksUnsupportedException
import app.hoppy.core.Local
import app.hoppy.core.Peer
import app.hoppy.core.PeerKey
import app.hoppy.core.PeerUnreachableException
import app.hoppy.core.ReceiverBusyException
import app.hoppy.core.SendListener
import app.hoppy.core.SendOutcome
import app.hoppy.core.SessionInfo
import app.hoppy.core.TransferClient
import app.hoppy.core.TrustState
import app.hoppy.core.UnencryptedException
import app.hoppy.core.Warning
import app.hoppy.databinding.ActivitySendBinding
import app.hoppy.legal.Legal
import app.hoppy.security.Security
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import app.hoppy.ui.theme.ButtonFx
import app.hoppy.ui.theme.Mood
import app.hoppy.ui.theme.Motion
import app.hoppy.ui.theme.ThemeFonts
import java.net.ConnectException
import java.net.NoRouteToHostException
import java.util.UUID
import kotlin.concurrent.thread

/**
 * "Share → Hoppy" and in-app sending: pick a nearby device, watch progress.
 * Entry points: the share sheet (app grid or a sharing shortcut, which carries
 * `Intent.EXTRA_SHORTCUT_ID`), and the home screen's "Send files" picker.
 * A device shortcut / device tapped on home is only *preselected*: once discovery finds
 * it, it is framed at the top of the list and a primary "Send to <name> <IP>" button
 * appears; nothing is sent without a tap (this activity is exported, any app can start
 * it). Preselection is honoured only for recent targets (devices already sent to) or for
 * our own home screen ([intent] carries a per-process token). After
 * [PRESELECT_TIMEOUT_MS] without it the normal list is left to the user.
 * Every session to a v1 device is encrypted (docs/protocol.md §7): the line under the status
 * says so ("⚠ not encrypted" for old apps); for a New/Known device the code (4 large emoji,
 * the only verification method) shows over the list while waiting for the receiver, with
 * "They match" / "Later". A changed key blocks the send with a dialog
 * offering "Forget device".
 * Shared plain text (ACTION_SEND with EXTRA_TEXT and no stream) is not sent as is: it opens
 * the "Send text" screen ([TextActivity]) prefilled, which comes back here with [noteIntent]
 * (a file of ours, honoured only with the in-process token).
 * Links (docs/protocol.md §8): "Link a device instead" (or [linkIntent], or a long press) turns
 * a tap into "Link to <device>" (direction + AI messages); the session shows the emoji code
 * like a send. Files to a device linked in our direction go on the link: no question there.
 * PoC limitation: the transfer runs in this screen (see docs/roadmap.md).
 */
class SendActivity : ThemedActivity() {
    private lateinit var b: ActivitySendBinding
    private val adapter = PeerAdapter(onLongClick = { askLink(it) }) { if (linkMode) askLink(it) else send(it) }
    /** A tap opens the link options instead of sending (never links without the dialog's tap). */
    private var linkMode = false
    private var sources: List<UriSource>? = null
    /** Peer id the user is offered to confirm with one tap; never sent to automatically. */
    private var preselected: String? = null
    /** The status line shows "Looking for <name>…". */
    private var lookingFor = false
    private val givingUp = Runnable { givePreselectUp() }
    @Volatile private var sending = false
    private lateinit var panel: VerifyPanel
    /** Delivered while the code was still on screen: close once the user is done with it. */
    private var delivered = false

    private val peersListener: (List<Peer>) -> Unit = { peers -> runOnUiThread { showPeers(peers) } }

    /**
     * Terms not accepted yet (first run straight from the share sheet, or updated terms):
     * `LegalActivity` is on top and no discovery or send happens until it answers OK. Launched
     * for a result so this screen keeps the share's URI grants; *Quit* closes it.
     */
    private var gated = false
    /** This screen holds a [Node] reference (released in onStop). */
    private var nodeHeld = false

    private val legalGate = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == Activity.RESULT_OK && Legal.accepted(this)) {
            gated = false
            // onStart already ran (and skipped the node) before this result arrived.
            if (lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) startDiscovery()
        } else {
            finish()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState == null && redirectSharedText(intent)) return
        // A "Send text" note restored after process death: the token is from the old process,
        // so the note cannot be trusted (or is gone). Say so instead of an empty screen.
        if (intent.hasExtra(EXTRA_NOTE) && intent.getStringExtra(EXTRA_TOKEN) != inAppToken) {
            Toast.makeText(this, R.string.text_note_expired, Toast.LENGTH_LONG).show()
            finish()
            return
        }
        b = ActivitySendBinding.inflate(layoutInflater)
        setContentView(b.root)
        if (!Legal.accepted(this)) {
            gated = true
            // After a process restart the pending result is delivered to the new launcher.
            if (savedInstanceState?.getBoolean(STATE_GATED) != true) legalGate.launch(LegalActivity.resultIntent(this))
        }
        b.peers.adapter = adapter
        b.close.setOnClickListener { finish() }
        linkMode = savedInstanceState?.getBoolean(STATE_LINK) ?: intent.getBooleanExtra(EXTRA_LINK, false)
        b.linkModeButton.setOnClickListener { if (!sending) setLinkMode() }
        b.confirm.maxLines = 2
        b.summary.setText(R.string.preparing)
        if (savedInstanceState == null) preselect(intent)
        ThemeFonts.applyDisplay(b.delivered, b.sendToHeader)
        ThemeFonts.applyBodyBold(b.summary)
        panel = VerifyPanel(
            b.verify,
            object : VerifyPanel.Actions {
                override fun onMatch(peer: PeerKey) {
                    VerifyPanel.markVerified(this@SendActivity, peer) { ok, message -> onVerifyResult(ok, message) }
                }
                override fun onLater() = hideVerify()
            },
        )

        if (linkMode) setLinkMode()
        val uris = incomingUris(this, intent)
        // Only our own "Send text" screen may point at one of our files.
        val note = intent.getStringExtra(EXTRA_NOTE)?.takeIf { intent.getStringExtra(EXTRA_TOKEN) == inAppToken }
        val app = applicationContext
        thread(name = "hoppy-resolve") {
            val resolved = runCatching {
                when {
                    note != null -> listOfNotNull(TextActivity.store(app).find(note)?.let { UriSource.fromNote(app, it) })
                    uris.isNotEmpty() -> uris.map { UriSource.resolve(this, it) }
                    else -> emptyList()
                }
            }.getOrElse { emptyList() }
            runOnUiThread { onResolved(resolved) }
        }
    }

    /**
     * Plain text shared by another app (no file): open "Send text" prefilled (subject → file
     * name) instead of sending a fixed-name file. A device shortcut travels along and is
     * checked again when the text comes back. Files shared with a caption keep sending the
     * files only (the caption is dropped, as before).
     */
    private fun redirectSharedText(intent: Intent): Boolean {
        if (intent.action != Intent.ACTION_SEND || intent.hasExtra(Intent.EXTRA_STREAM)) return false
        if (intent.getBooleanExtra(EXTRA_LINK, false) || intent.hasExtra(EXTRA_NOTE)) return false
        val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
        if (text.isNullOrBlank()) return false
        val subject = intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT)?.toString()
        // A text near the binder limit can fail to travel again (TransactionTooLargeException,
        // wrapped in a RuntimeException by startActivity): tell the user instead of crashing.
        runCatching {
            startActivity(TextActivity.sharedIntent(this, text, subject, intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID)))
        }.onFailure {
            Log.w(TAG, "shared text not handed over: ${it.javaClass.simpleName}")
            Toast.makeText(this, R.string.text_too_big_to_share, Toast.LENGTH_LONG).show()
        }
        finish()
        return true
    }

    /** Device chosen before this screen opened: a sharing shortcut or a tapped device. */
    private fun preselect(intent: Intent) {
        val shortcutId = intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID)
        if (shortcutId != null) thread(name = "hoppy-shortcut") { ShareShortcuts.reportUsed(this, shortcutId) }
        val requested = intent.getStringExtra(EXTRA_PEER) ?: ShareTargets.peerIdOf(shortcutId) ?: return
        // The token vouches for EXTRA_PEER only: a shortcut id is always checked against recents.
        val fromHome = intent.hasExtra(EXTRA_PEER) && intent.getStringExtra(EXTRA_TOKEN) == inAppToken
        val peerId = if (fromHome) {
            requested.takeIf(ShareTargets::isValidPeerId)
        } else {
            ShareTargets.recentPeer(requested, Prefs.recentTargets(this))
        } ?: return
        preselected = peerId
        adapter.highlightId = peerId
        val name = Node.peers().firstOrNull { it.device.id == peerId }?.device?.name
            ?: ShareShortcuts.recentName(this, peerId)
        if (name != null) {
            b.status.text = getString(R.string.looking_for, SafeText.label(name))
            b.status.isVisible = true
            lookingFor = true
        }
        b.root.postDelayed(givingUp, PRESELECT_TIMEOUT_MS)
    }

    /** Not found in time: forget it, so a late discovery never reorders the list under the user's finger. */
    private fun givePreselectUp() {
        val id = preselected ?: return
        // Already found: keep offering it (the user still has to tap).
        if (Node.peers().any { it.device.id == id }) return
        preselected = null
        adapter.highlightId = null
        lookingFor = false
        if (!sending) b.status.isVisible = false
    }

    override fun onDestroy() {
        if (::b.isInitialized) b.root.removeCallbacks(givingUp)
        // A running send still needs the cache copies; its thread cleans up when done.
        if (isFinishing && !sending) sources?.let { list -> thread(name = "hoppy-cleanup") { list.forEach { it.cleanup() } } }
        super.onDestroy()
    }

    override fun onStart() {
        super.onStart()
        if (!gated) startDiscovery()
    }

    private fun startDiscovery() {
        if (nodeHeld) return
        Node.addListener(peersListener)
        nodeHeld = Node.acquire(this)
        Node.refresh()
        showPeers(Node.peers())
    }

    override fun onStop() {
        Node.removeListener(peersListener)
        if (nodeHeld) Node.release()
        nodeHeld = false
        super.onStop()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean(STATE_GATED, gated)
        outState.putBoolean(STATE_LINK, linkMode)
    }

    /** "Link a device" instead of sending: titles change, only devices that support links are listed. */
    private fun setLinkMode() {
        linkMode = true
        b.linkModeButton.isVisible = false
        b.summary.setText(R.string.link_mode_summary)
        b.sendToHeader.setText(R.string.link_mode_header)
        showPeers(Node.peers())
    }

    private fun onResolved(list: List<UriSource>) {
        if (linkMode) {
            sources = list
            return
        }
        if (list.isEmpty()) {
            b.summary.setText(R.string.nothing_to_send)
            return
        }
        sources = list
        b.summary.text = resources.getQuantityString(
            R.plurals.send_summary, list.size, list.size, Format.size(list.sumOf { it.size }),
        )
        showPeers(Node.peers())
    }

    private fun showPeers(all: List<Peer>) {
        val peers = if (linkMode) all.filter { LinkRules.supported(it) } else all
        val target = preselected?.let { id -> peers.firstOrNull { it.device.id == id } }
        adapter.submitList(if (target == null) peers else listOf(target) + (peers - target))
        adapter.linked = Security.links.list().map { it.peerId }.toSet()
        b.empty.isVisible = peers.isEmpty() && !sending && !b.verifyScroll.isVisible
        b.empty.setText(if (linkMode && all.isNotEmpty()) R.string.link_mode_none else R.string.searching)
        refreshTrustBadges(this, adapter)
        if (target != null && lookingFor) {
            lookingFor = false
            if (!sending) b.status.isVisible = false
        }
        val offer = target != null && (linkMode || sources != null) && !sending
        if (target != null && offer) {
            val full = SafeText.label(target.device.name)
            val short = SafeText.label(full, CONFIRM_NAME_MAX)
            val name = if (short.length < full.length) "$short…" else short
            if (linkMode) {
                b.confirm.text = getString(R.string.link_title, name)
                b.confirm.setOnClickListener { askLink(target) }
            } else {
                b.confirm.text = getString(R.string.send_to_device, name, target.address.hostAddress ?: "?")
                b.confirm.setOnClickListener { send(target) }
            }
        }
        b.confirm.isVisible = offer
    }

    /** Link options for [peer] (long press, link mode, or the confirm button in link mode). */
    private fun askLink(peer: Peer) {
        if (sending || gated) return
        if (!LinkRules.supported(peer)) {
            b.status.text = getString(R.string.link_unsupported, SafeText.label(peer.device.name))
            b.status.isVisible = true
            return
        }
        LinkUi.askOptions(this, peer, verified = adapter.trusted[peer.device.id] == true) { dir, ai, msg -> openLink(peer, dir, ai, msg) }
    }

    private fun openLink(peer: Peer, dir: LinkDir, ai: LinkAi, msg: LinkDir) {
        if (sending || gated) return
        // A peer without protocol §8.6 (links:1) takes one direction for files and messages.
        if (runCatching { TransferClient.openField(peer, LinkRules.newId(), dir, ai, msg) }.isFailure) {
            b.status.text = getString(R.string.link_split_unsupported, SafeText.label(peer.device.name))
            b.status.isVisible = true
            return
        }
        startSession(peer, Kind.LINK, getString(R.string.link_asking, SafeText.label(peer.device.name))) { local, node, listener ->
            TransferClient.openLink(peer, local, dir, ai, node, listener, msg)
        }
    }

    private fun send(peer: Peer) {
        val list = sources?.takeIf { it.isNotEmpty() } ?: return
        if (sending || gated) return
        // Linked in our direction: the receiver accepts without asking (protocol §8.3).
        val link = if (LinkRules.supported(peer)) Security.links.outgoing(peer.device.id) else null
        val waiting = getString(if (link != null) R.string.sending_linked else R.string.waiting_accept, SafeText.label(peer.device.name))
        startSession(peer, Kind.FILES, waiting) { local, node, listener ->
            TransferClient.sendToPeer(peer, local, list, node, listener, link)
        }
    }

    private enum class Kind { FILES, LINK }

    /** Shared by sending and opening a link: progress, session line + emoji code, result. */
    private fun startSession(
        peer: Peer,
        kind: Kind,
        waiting: String,
        work: (Local, DiscoveryNode?, SendListener) -> SendOutcome,
    ) {
        val list = sources.orEmpty()
        sending = true
        preselected = null
        lookingFor = false
        b.root.removeCallbacks(givingUp)
        b.confirm.isVisible = false
        b.linkModeButton.isVisible = false
        adapter.enabled = false
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (kind == Kind.FILES) Music.transferStarted() // faster loop on the next bar; the receiver stays silent
        // Switch mode while hidden: some Material versions throw when switching a
        // visible indicator to indeterminate.
        b.progress.isIndeterminate = true
        b.progress.isVisible = true
        b.status.isVisible = true
        b.status.text = waiting
        b.security.isVisible = false
        b.mascot.show(Mood.JOY)
        val app = applicationContext
        // Keep the discovery node (UDP 47470) alive for the callback even if this screen stops.
        val held = Node.acquire(app)
        val node = Node.node()
        var lastUi = 0L
        val listener = object : SendListener {
            // Direct TCP failed, asking the peer to connect back (spec §6): say so.
            override fun onFallback() {
                runOnUiThread {
                    if (sending) b.status.text = getString(R.string.send_trying_callback, SafeText.label(peer.device.name))
                }
            }

            override fun onSession(info: SessionInfo) {
                runOnUiThread { showSession(peer, info) }
            }

            override fun onProgress(done: Long, total: Long) {
                val now = System.currentTimeMillis()
                if (now - lastUi > 150 || done == total) {
                    lastUi = now
                    val pct = if (total == 0L) 100 else (done * 100 / total).toInt()
                    runOnUiThread {
                        b.progress.isIndeterminate = false
                        b.progress.setProgressCompat(pct, true)
                        b.status.text = getString(R.string.sending_progress, SafeText.label(peer.device.name), pct)
                    }
                }
            }

            override fun onWarning(warning: Warning) {
                if (warning is Warning.TrustNotSaved) {
                    runOnUiThread {
                        Toast.makeText(app, getString(R.string.trust_not_saved, SafeText.label(warning.message, 200)), Toast.LENGTH_LONG).show()
                    }
                }
            }
        }
        thread(name = "hoppy-send") {
            val result = try {
                // Reads the key / trust store on first use: off the main thread.
                runCatching { work(Security.local(app), node, listener) }
            } finally {
                if (held) Node.release()
            }
            if (kind == Kind.FILES && (result.getOrNull() == SendOutcome.Delivered || isFinishing || isDestroyed)) {
                list.forEach { it.cleanup() }
            }
            runOnUiThread { onSendResult(peer, kind, result) }
        }
    }

    private fun onSendResult(peer: Peer, kind: Kind, result: Result<SendOutcome>) {
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val outcome = result.getOrNull()
        if (kind == Kind.FILES) Music.transferEnded(delivered = outcome == SendOutcome.Delivered)
        if (outcome == SendOutcome.Delivered) {
            val app = applicationContext
            if (kind == Kind.FILES) {
                thread(name = "hoppy-shortcuts") { ShareShortcuts.onDelivered(app, peer.device.id, peer.device.name) }
            }
            b.progress.setProgressCompat(100, true)
            b.status.text = getString(
                if (kind == Kind.LINK) R.string.link_opened else R.string.delivered,
                SafeText.label(peer.device.name),
            )
            b.mascot.celebrate()
            // "Send text" waits for this to close itself too (its text is gone with the file).
            if (kind == Kind.FILES) setResult(Activity.RESULT_OK)
            b.delivered.isVisible = true
            if (Motion.enabled()) ButtonFx.popIn(b.delivered).start()
            delivered = true
            // Leave the code on screen until the user answers it ("Later" or ✓ closes).
            if (!verifyPending()) b.root.postDelayed({ if (!isFinishing) finish() }, 1800)
            return
        }
        hideVerify()
        sending = false
        b.linkModeButton.isVisible = !linkMode
        adapter.enabled = true
        adapter.highlightId = null
        b.progress.isVisible = false
        val error = result.exceptionOrNull()
        if (error != null) Log.w(TAG, "send to ${peer.address.hostAddress}:${peer.port} failed", error)
        val name = SafeText.label(peer.device.name)
        b.mascot.show(if (outcome is SendOutcome.Declined) Mood.SAD else Mood.OOPS)
        b.status.text = when {
            outcome is SendOutcome.Declined && outcome.reason == "busy" && kind == Kind.LINK -> getString(R.string.link_too_many)
            outcome is SendOutcome.Declined && outcome.reason == "link_unknown" -> getString(R.string.link_ended_send, name)
            outcome is SendOutcome.Declined -> getString(R.string.declined, name)
            error is LinksUnsupportedException -> getString(R.string.link_unsupported, name)
            error is KeyChangedException -> {
                showKeyChanged(name, error.peer)
                getString(R.string.key_changed_title)
            }
            // "Busy": the receiver is limiting aborted handshakes (spec §7.3): never plaintext.
            error is ReceiverBusyException -> getString(R.string.send_busy, name)
            error is UnencryptedException -> getString(R.string.send_downgrade, name)
            // Usually the PC firewall or another network: say what to do, keep details in logcat.
            isUnreachable(error) -> getString(R.string.send_unreachable, SafeText.label(peer.device.name))
            else -> getString(R.string.send_failed, error?.message ?: "?")
        }
    }

    /** How the session is protected (before the offer goes out): line + code for unverified devices. */
    private fun showSession(peer: Peer, info: SessionInfo) {
        b.security.isVisible = true
        when {
            !info.encrypted -> b.security.text = getString(R.string.send_not_encrypted, SafeText.label(peer.device.name))
            info.trust == TrustState.VERIFIED -> b.security.text = getString(R.string.send_encrypted_verified)
            else -> {
                b.security.text = getString(R.string.send_encrypted)
                if (info.sas != null && info.peer != null) {
                    b.peers.isVisible = false
                    b.empty.isVisible = false
                    b.verifyScroll.isVisible = true
                    panel.show(info)
                }
            }
        }
    }

    private fun verifyPending(): Boolean = b.verifyScroll.isVisible && b.verify.verifyActions.isVisible

    private fun hideVerify() {
        b.verifyScroll.isVisible = false
        b.peers.isVisible = true
        if (delivered && !isFinishing) finish()
    }

    private fun onVerifyResult(ok: Boolean, message: String) {
        if (!ok) {
            Toast.makeText(this, message, Toast.LENGTH_LONG).show()
            return
        }
        panel.showDone(message)
        b.security.text = getString(R.string.send_encrypted_verified)
        refreshTrustBadges(this, adapter)
        if (delivered) b.root.postDelayed({ if (!isFinishing) finish() }, 1800)
    }

    /** The receiver's key is not the remembered one: nothing was sent (spec §7.5). */
    private fun showKeyChanged(name: String, peer: PeerKey) {
        MaterialAlertDialogBuilder(this)
            .setTitle(R.string.key_changed_title)
            .setMessage(getString(R.string.key_changed_message, name))
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(R.string.forget_device) { _, _ ->
                val app = applicationContext
                thread(name = "hoppy-forget") {
                    Security.links.messageAllow.revoke(peer.id) // "always accept" ends with the device
                    val error = runCatching { Security.trust(app).forget(peer.id) }.exceptionOrNull()
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        b.status.text = if (error == null) {
                            getString(R.string.forgotten, name)
                        } else {
                            getString(R.string.forget_failed, name, error.message ?: "?")
                        }
                        refreshTrustBadges(this, adapter)
                    }
                }
            }
            .show()
    }

    /** Connection never opened: connect timeout / refused / no route (not a mid-transfer timeout). */
    private fun isUnreachable(error: Throwable?): Boolean =
        error is PeerUnreachableException || error is ConnectException || error is NoRouteToHostException

    companion object {
        private const val TAG = "HoppySend"
        private const val EXTRA_PEER = "app.hoppy.PEER_ID"
        private const val EXTRA_TOKEN = "app.hoppy.TOKEN"
        private const val PRESELECT_TIMEOUT_MS = 6_000L
        private const val CONFIRM_NAME_MAX = 24
        private const val STATE_GATED = "app.hoppy.STATE_GATED"
        private const val STATE_LINK = "app.hoppy.STATE_LINK"
        private const val EXTRA_LINK = "app.hoppy.LINK_MODE"
        private const val EXTRA_NOTE = "app.hoppy.NOTE_ID"

        /**
         * Marks intents built by [intent] in this process: other apps cannot know it, so
         * their EXTRA_PEER is honoured only for recent targets. Still only a preselection.
         */
        private val inAppToken = UUID.randomUUID().toString()

        /**
         * In-app sending (home "Send files" picker): the same ACTION_SEND(_MULTIPLE)
         * shape the share sheet uses, with the read grant carried by ClipData.
         * [uris] must not be empty.
         */
        fun intent(ctx: Context, uris: List<Uri>, peerId: String?): Intent {
            val i = Intent(ctx, SendActivity::class.java).setType("*/*")
            if (uris.size == 1) {
                i.action = Intent.ACTION_SEND
                i.putExtra(Intent.EXTRA_STREAM, uris[0])
            } else {
                i.action = Intent.ACTION_SEND_MULTIPLE
                i.putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
            }
            // newRawUri: no ContentResolver query on the main thread.
            val clip = ClipData.newRawUri(null, uris[0])
            uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
            i.clipData = clip
            i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            if (peerId != null) i.putExtra(EXTRA_PEER, peerId).putExtra(EXTRA_TOKEN, inAppToken)
            return i
        }

        /**
         * The link screen (home menu / long press on a device): no files; [peerId] is only a
         * preselection, like [intent], and nothing happens without the dialog's tap.
         */
        fun linkIntent(ctx: Context, peerId: String?): Intent =
            Intent(ctx, SendActivity::class.java).putExtra(EXTRA_LINK, true).apply {
                if (peerId != null) putExtra(EXTRA_PEER, peerId).putExtra(EXTRA_TOKEN, inAppToken)
            }

        /**
         * "Send text" → device picker: [noteId] names a file of [TextActivity.store]; carries the
         * in-process token (this activity is exported). [shortcutId] (a sharing shortcut the
         * text came through) is only a preselection, checked like any other.
         */
        fun noteIntent(ctx: Context, noteId: String, shortcutId: String?): Intent =
            Intent(ctx, SendActivity::class.java)
                .putExtra(EXTRA_NOTE, noteId)
                .putExtra(EXTRA_TOKEN, inAppToken)
                .apply { if (shortcutId != null) putExtra(Intent.EXTRA_SHORTCUT_ID, shortcutId) }

        /** Shared URIs we may read: other apps' `content:` only (no `file:`, none of ours). */
        private fun incomingUris(ctx: Context, intent: Intent): List<Uri> = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
            Intent.ACTION_SEND_MULTIPLE ->
                IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            else -> emptyList()
        }.filter { UriSource.isReadable(ctx, it) }
    }
}

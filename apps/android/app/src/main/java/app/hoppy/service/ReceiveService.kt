package app.hoppy.service

import android.app.DownloadManager
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import app.hoppy.HoppyApp
import app.hoppy.Node
import app.hoppy.Prefs
import app.hoppy.legal.Legal
import app.hoppy.R
import app.hoppy.core.CallbackReceiver
import app.hoppy.core.ConnectionLimit
import app.hoppy.core.InboxMessage
import app.hoppy.core.Link
import app.hoppy.core.LinkAi
import app.hoppy.core.LinkDir
import app.hoppy.core.Message
import app.hoppy.core.Offer
import app.hoppy.core.PeerKey
import app.hoppy.core.Protocol
import app.hoppy.core.ReceiveHandler
import app.hoppy.core.SessionInfo
import app.hoppy.core.TransferServer
import app.hoppy.core.TrustState
import app.hoppy.core.Warning
import app.hoppy.security.PendingVerifications
import app.hoppy.security.Security
import app.hoppy.ui.MainActivity
import app.hoppy.ui.Format
import app.hoppy.ui.LinkUi
import app.hoppy.ui.SafeText
import app.hoppy.ui.VerifyActivity
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread

/**
 * Keeps the device visible and accepts transfers while enabled.
 * PoC uses the dataSync foreground type; see docs/platforms/android.md for limits.
 */
class ReceiveService : Service() {
    private var server: ServerSocket? = null
    private val pool: ExecutorService = Executors.newCachedThreadPool()
    private val limit = ConnectionLimit()
    @Volatile private var lastProgressUpdate = 0L
    /** An Accept/Decline prompt is showing (direct or callback offer). */
    private val deciding = AtomicBoolean(false)
    private val sink by lazy { MediaStoreSink(this) }
    /**
     * Sockets of transfers in progress. Callback transfers run on DiscoveryNode threads,
     * not on [pool], so [onDestroy] closes these to stop every transfer with the service.
     */
    private val sockets: MutableSet<Socket> = ConcurrentHashMap.newKeySet()
    @Volatile private var destroyed = false
    /** Started before the terms were accepted: nothing was set up, nothing to tear down. */
    private var refused = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ServiceCompat.startForeground(
            this, NOTIF_RECEIVER, receiverNotification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
        )
        // Terms not accepted (first-run modal, docs/legal/README.md): never listen. The
        // foreground call above is still required after startForegroundService.
        if (!Node.acquire(this)) {
            refused = true
            stopSelf()
            return
        }
        // Senders that cannot reach our TCP port ask us to connect back (spec §6); the
        // node only honours this while receivePort != 0. Same sink and decision path.
        Node.callbackHandler = { request ->
            var socket: Socket? = null
            try {
                // Encrypted like direct connections (spec §7.2); the Local is read per connection.
                // No usable key: refuse the session (logged; the home screen tells the user).
                val local = localOrNull()
                if (local != null) serve { CallbackReceiver.answer(request, local, sink, it) { s -> socket = s; track(s) } }
            } finally {
                socket?.let { sockets -= it }
            }
        }
        running = true
        notifyState()
        thread(name = "hoppy-receive-accept", isDaemon = true) { acceptLoop() }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) stopSelf()
        // Not sticky: a system restart happens in the background, where starting a
        // dataSync foreground service throws ForegroundServiceStartNotAllowedException.
        return START_NOT_STICKY
    }

    /** Android 15: dataSync services get ~6 h; not stopping here crashes the app. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        stopSelf()
    }

    override fun onDestroy() {
        if (refused) {
            super.onDestroy()
            return
        }
        running = false
        destroyed = true
        runCatching { server?.close() }
        Node.callbackHandler = null
        // Unblocks transfer threads (pool and callback threads alike): their I/O fails and
        // TransferServer.handle aborts any partial file.
        sockets.forEach { runCatching { it.close() } }
        sockets.clear()
        pending.values.forEach { it.complete(Answer.DECLINE) } // an open Accept prompt declines
        Node.receivePort = 0
        Node.release()
        pool.shutdownNow()
        notifyState()
        super.onDestroy()
    }

    private fun acceptLoop() {
        val socket = runCatching { ServerSocket(Protocol.TRANSFER_PORT) }.getOrNull()
            ?: runCatching { ServerSocket(0) }.getOrNull()
            ?: run { stopSelf(); return }
        server = socket
        Node.receivePort = socket.localPort
        while (running) {
            val client = runCatching { socket.accept() }.getOrNull() ?: break
            // Over the connection caps: closed unread (an idle flood cannot pin pool threads).
            val permit = limit.tryAcquire(client.inetAddress)
            if (permit == null) {
                runCatching { client.close() }
                continue
            }
            track(client)
            runCatching {
                pool.execute {
                    try {
                        val local = localOrNull()
                        if (local == null) runCatching { client.close() } else serve { TransferServer.handle(client, sink, it, local) }
                    } finally {
                        sockets -= client
                        permit.close()
                    }
                }
            }.onFailure { sockets -= client; runCatching { client.close() }; permit.close() } // pool shut down
        }
    }

    /** This device for a session, or null if the device key cannot be loaded (never a silent new key). */
    private fun localOrNull(): app.hoppy.core.Local? =
        runCatching { Security.local(this) }.onFailure { android.util.Log.e("HoppyReceive", "no device key", it) }.getOrNull()

    /** Registers a transfer socket; one opened after [onDestroy] began is closed at once. */
    private fun track(s: Socket) {
        sockets += s
        if (destroyed) {
            sockets -= s
            runCatching { s.close() }
        }
    }

    /**
     * One incoming transfer, direct or connected back (callback): same accept prompt,
     * progress, end-of-receive notification and [receiving] flag. Blocks until it ends.
     */
    private fun serve(transfer: (Connection) -> Unit) {
        val connection = Connection()
        try {
            transfer(connection)
        } finally {
            if (connection.accepted) receiveEnded()
        }
    }

    /** One incoming connection; [accepted] marks it as an active receive (music stays off). */
    private inner class Connection : ReceiveHandler {
        @Volatile var accepted = false
        /** Accepted by the auto-accept option, not by a person: the sender's key is not remembered. */
        @Volatile private var auto = false

        override fun decide(offer: Offer, from: InetAddress, session: SessionInfo): Boolean {
            auto = Prefs.autoAccept(this@ReceiveService)
            val ok = auto || askOneAtATime { askFiles(offer, session) }
            if (ok) {
                accepted = true
                receiveStarted()
            }
            return ok
        }

        override fun autoAccepts(): Boolean = auto

        /** Opening a link always asks a person (protocol §8.3), auto-accept or not. */
        override fun decideLink(offer: Offer, from: InetAddress, session: SessionInfo, dir: LinkDir, msg: LinkDir, ai: LinkAi): Boolean {
            auto = false
            val name = SafeText.label(offer.sender.name)
            val text = LinkUi.describe(this@ReceiveService, dir, msg, ai, name)
            return askOneAtATime { askUser(getString(R.string.link_request_title, name), text, session) != Answer.DECLINE }
        }

        /**
         * A message without a link, or on a link whose AI mode is "ask": shows the text, with
         * Decline / Accept / *Always accept (until closed)*. "Always" (memory only, ends with
         * the process): an ask link of this device becomes auto; without a link the device
         * (id + key) goes on the message allowlist. Never offered in plaintext.
         */
        override fun decideMessage(offer: Offer, from: InetAddress, session: SessionInfo, message: Message, link: Link?): Boolean {
            auto = false
            val name = SafeText.label(offer.sender.name)
            val text = SafeText.messagePreview(message.text, 600) + "\n" + getString(R.string.message_untrusted)
            val peer = session.peer?.takeIf { session.encrypted }
            val answer = askOneAtATime(Answer.DECLINE) {
                askUser(
                    getString(R.string.message_request_title, name) + LinkUi.channelSuffix(this@ReceiveService, offer.channel),
                    text, session, offerAlways = peer != null,
                )
            }
            if (answer == Answer.ALWAYS && peer != null) alwaysAcceptMessages(peer, link)
            return answer != Answer.DECLINE
        }

        /** Files on a link: accepted without asking (protocol §8.3), notified when done as usual. */
        override fun onLinkFiles(offer: Offer, from: InetAddress, session: SessionInfo, link: Link) {
            accepted = true
            receiveStarted()
        }

        override fun onMessage(from: InetAddress, message: InboxMessage) {
            notifyMessage(message)
            arrived()
        }

        override fun onBlocked(from: InetAddress, offer: Offer, session: SessionInfo, reason: String) {
            val name = SafeText.label(offer.sender.name)
            if (reason == "key_changed") {
                val open = VerifyActivity.keyChangedIntent(this@ReceiveService, offer.sender.id, offer.sender.name)
                notifySecurity(getString(R.string.blocked_key_changed, name), getString(R.string.blocked_key_changed_detail), open)
            } else {
                notifySecurity(getString(R.string.blocked_plaintext, name), getString(R.string.blocked_plaintext_detail), null)
            }
        }

        override fun onWarning(from: InetAddress, warning: Warning) {
            when (warning) {
                is Warning.HandshakeAborts ->
                    notifySecurity(getString(R.string.aborts_title), getString(R.string.aborts_text, warning.recent), null)
                is Warning.TrustNotSaved ->
                    notifySecurity(getString(R.string.trust_not_saved, SafeText.label(warning.message, 200)), null, null)
            }
        }

        override fun onProgress(from: InetAddress, done: Long, total: Long) {
            val now = System.currentTimeMillis()
            if (now - lastProgressUpdate < 400 && done != total) return
            lastProgressUpdate = now
            val pct = if (total == 0L) 100 else (done * 100 / total).toInt()
            notify(
                NOTIF_RECEIVER,
                base(HoppyApp.CH_RECEIVER)
                    .setContentTitle(getString(R.string.receiving_progress, pct))
                    .setProgress(100, pct, false)
                    .setOngoing(true)
                    .build(),
            )
        }

        override fun onFinished(from: InetAddress, offer: Offer, saved: List<String>, error: String?) {
            notify(NOTIF_RECEIVER, receiverNotification())
            notifyFinished(offer, saved, error)
            if (error == null && saved.isNotEmpty()) arrived()
        }
    }

    /**
     * System notification at the end of every accepted receive ("Received files" channel,
     * default sound), one id per transfer. Tap: the file itself when there is exactly one
     * with a viewable type, otherwise the Downloads app (or Hoppy when nothing was saved).
     */
    private fun notifyFinished(offer: Offer, saved: List<String>, error: String?) {
        val uris = saved.map { sink.takeUri(it) }
        val id = nextId.incrementAndGet()
        val sender = SafeText.label(offer.sender.name)
        val title = if (error == null) {
            resources.getQuantityString(R.plurals.received_files, saved.size, saved.size, sender)
        } else {
            getString(R.string.receive_failed, sender)
        }
        val single = uris.singleOrNull()?.takeIf { error == null }
        val type = single?.let { runCatching { contentResolver.getType(it) }.getOrNull() }
        val open = when {
            single != null && type != null && type != "application/octet-stream" ->
                Intent(Intent.ACTION_VIEW)
                    .setDataAndType(single, type)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            saved.isNotEmpty() ->
                Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            else -> Intent(this, MainActivity::class.java)
        }
        val tap = PendingIntent.getActivity(
            this, id, open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val text = error?.let { SafeText.label(it, 200) }
            ?: saved.joinToString(", ") { SafeText.label(it.substringAfterLast('/'), 200) }
        notify(
            id,
            base(HoppyApp.CH_DONE)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .setCategory(if (error == null) NotificationCompat.CATEGORY_STATUS else NotificationCompat.CATEGORY_ERROR)
                .setContentIntent(tap)
                .setAutoCancel(true)
                .build(),
        )
    }

    /**
     * A security notification (channel "Security warnings"): refused senders, code-guessing
     * warnings (rate-limited by the core). [open] runs on tap.
     */
    private fun notifySecurity(title: String, text: String?, open: Intent?) {
        val id = nextId.incrementAndGet()
        val builder = base(HoppyApp.CH_SECURITY)
            .setContentTitle(title)
            .setCategory(NotificationCompat.CATEGORY_STATUS)
            .setAutoCancel(true)
        if (text != null) builder.setContentText(text).setStyle(NotificationCompat.BigTextStyle().bigText(text))
        if (open != null) {
            builder.setContentIntent(
                PendingIntent.getActivity(this, id, open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT),
            )
        }
        notify(id, builder.build())
    }

    /** The session line of the offer notification: encrypted or not, trust, code (spec §7.6). */
    private fun securityLine(session: SessionInfo, verifiedNow: Boolean): String {
        val sas = session.sas
        return when {
            !session.encrypted || sas == null -> getString(R.string.incoming_plain)
            verifiedNow || session.trust == TrustState.VERIFIED -> getString(R.string.incoming_secure_verified)
            session.trust == TrustState.NEW -> getString(R.string.incoming_secure_new, sas.text)
            else -> getString(R.string.incoming_secure_known, sas.text)
        }
    }

    /** One prompt at a time: an offer arriving while another awaits a decision is declined. */
    private fun askOneAtATime(ask: () -> Boolean): Boolean = askOneAtATime(false, ask)

    private fun <T> askOneAtATime(busy: T, ask: () -> T): T {
        if (!deciding.compareAndSet(false, true)) return busy
        try {
            return ask()
        } finally {
            deciding.set(false)
        }
    }

    /**
     * "Always accept (until closed)" on a message question (ADR 0012), in memory only: an
     * `ask` link of [peer] becomes `auto` here (nothing goes on the wire); a message without a
     * link puts [peer] (id + key) on `Security.links.messageAllow` and also raises its `ask` link, if
     * any. Links with AI off stay off. A different key never matches (core).
     */
    private fun alwaysAcceptMessages(peer: PeerKey, link: Link?) {
        val links = Security.links
        if (link == null) links.messageAllow.allow(peer)
        val mine = link ?: links.forPeer(peer.id)
        if (mine != null && mine.ai == LinkAi.ASK && mine.peerFingerprint == peer.fingerprint) {
            links.setAi(mine.id, LinkAi.AUTO)
        }
    }

    private fun askFiles(offer: Offer, session: SessionInfo): Boolean {
        // Peer-supplied: show names as they would be saved (§4) and without bidi tricks.
        val names = offer.files.take(3).joinToString(", ") { SafeText.offeredFileName(it.name) } +
            if (offer.files.size > 3) " +${offer.files.size - 3}" else ""
        val title = resources.getQuantityString(
            R.plurals.incoming_title, offer.files.size, SafeText.label(offer.sender.name), offer.files.size,
            Format.size(offer.totalSize),
        )
        return askUser(title, names, session) != Answer.DECLINE
    }

    /**
     * A received message (protocol §8.3): own notification on the "Messages" channel, with
     * *Copy* (the text stays in memory, the intent carries only its number); tap opens the
     * list on the home screen.
     */
    private fun notifyMessage(m: InboxMessage) {
        val id = nextId.incrementAndGet()
        val copy = PendingIntent.getBroadcast(
            this, id,
            Intent(this, MessageReceiver::class.java).putExtra(MessageReceiver.EXTRA_SEQ, m.seq),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val open = PendingIntent.getActivity(
            this, id, MainActivity.messagesIntent(this),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val text = SafeText.messagePreview(m.text, 1_000)
        notify(
            id,
            base(HoppyApp.CH_MESSAGES)
                .setContentTitle(LinkUi.title(this, m))
                .setContentText(text)
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setContentIntent(open)
                .addAction(0, getString(R.string.message_copy), copy)
                .setAutoCancel(true)
                .build(),
        )
    }

    /**
     * Shows [title] + the session line + [detail] with Accept/Decline (+ "Verify" for an
     * unverified encrypted sender, which opens the code full screen) and blocks this
     * connection's thread for up to 60 s (then: decline). [offerAlways] (messages only) adds
     * *Always accept (until closed)*; notifications show at most 3 buttons, so then "Verify"
     * moves to a tap on the notification (with a hint line).
     */
    private fun askUser(title: String, detail: String, session: SessionInfo, offerAlways: Boolean = false): Answer {
        if (!NotificationManagerCompat.from(this).areNotificationsEnabled()) return Answer.DECLINE
        val id = nextId.incrementAndGet()
        val future = CompletableFuture<Answer>()
        pending[id] = future
        fun action(accept: Boolean, always: Boolean = false) = PendingIntent.getBroadcast(
            this, id * 4 + when { always -> 2; accept -> 1; else -> 0 },
            Intent(this, DecisionReceiver::class.java)
                .putExtra(DecisionReceiver.EXTRA_ID, id)
                .putExtra(DecisionReceiver.EXTRA_ACCEPT, accept)
                .putExtra(DecisionReceiver.EXTRA_ALWAYS, always),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val canVerify = session.encrypted && session.sas != null && session.peer != null &&
            (session.trust == TrustState.NEW || session.trust == TrustState.KNOWN)
        val postedAt = System.currentTimeMillis()
        fun show(verifiedNow: Boolean) {
            val verifyByTap = offerAlways && canVerify && !verifiedNow
            val text = securityLine(session, verifiedNow) + "\n" + detail +
                (if (session.nameMatchesKnown && !verifiedNow) "\n" + getString(R.string.verify_name_warning) else "") +
                if (verifyByTap) "\n" + getString(R.string.verify_tap_hint) else ""
            val left = DECISION_TIMEOUT_S * 1000 - (System.currentTimeMillis() - postedAt)
            val n = base(HoppyApp.CH_INCOMING)
                .setContentTitle(title)
                .setContentText(securityLine(session, verifiedNow))
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_CALL)
                .setOnlyAlertOnce(true)
                .setTimeoutAfter(left.coerceAtLeast(1_000L))
                .addAction(0, getString(R.string.decline), action(false))
            if (canVerify && !verifiedNow) {
                val verify = PendingIntent.getActivity(
                    this, id, VerifyActivity.pendingIntent(this, id),
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                )
                // At most 3 buttons: with "Always accept" the code opens with a tap instead.
                if (verifyByTap) n.setContentIntent(verify) else n.addAction(0, getString(R.string.verify_action), verify)
            }
            n.addAction(0, getString(R.string.accept), action(true))
            if (offerAlways) n.addAction(0, getString(R.string.accept_always), action(true, always = true))
            notify(id, n.build())
        }
        if (canVerify) PendingVerifications.put(id, PendingVerifications.Entry(session) { show(verifiedNow = true) })
        show(verifiedNow = false)
        return try {
            // "Always" only where it was offered (the receiver is not exported, but be strict).
            future.get(DECISION_TIMEOUT_S, TimeUnit.SECONDS).let { if (it == Answer.ALWAYS && !offerAlways) Answer.ACCEPT else it }
        } catch (e: Exception) {
            Answer.DECLINE
        } finally {
            pending.remove(id)
            PendingVerifications.remove(id)
            getSystemService(NotificationManager::class.java).cancel(id)
        }
    }

    private fun base(channel: String) = NotificationCompat.Builder(this, channel)
        .setSmallIcon(R.drawable.ic_notification)

    private fun receiverNotification(): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, ReceiveService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE,
        )
        return base(HoppyApp.CH_RECEIVER)
            .setContentTitle(getString(R.string.receiver_on, Prefs.deviceName(this)))
            .setContentText(getString(R.string.receiver_on_detail))
            .setContentIntent(open)
            .addAction(0, getString(R.string.stop), stop)
            .setOngoing(true)
            .build()
    }

    private fun notify(id: Int, n: Notification) {
        runCatching { NotificationManagerCompat.from(this).notify(id, n) } // SecurityException if denied
    }

    /** A person's answer to an incoming question ([DecisionReceiver]). */
    enum class Answer { DECLINE, ACCEPT, ALWAYS }

    companion object {
        private const val ACTION_STOP = "app.hoppy.STOP"
        private const val NOTIF_RECEIVER = 1
        private const val DECISION_TIMEOUT_S = 60L
        private val nextId = AtomicInteger(100)
        internal val pending = ConcurrentHashMap<Int, CompletableFuture<Answer>>()

        @Volatile var running = false
            private set

        /** Accepted transfers in progress (offer accepted → connection closed). */
        private val activeReceives = AtomicInteger(0)

        /** True while this device is receiving: theme music stays silent (`Music`). */
        val receiving: Boolean get() = activeReceives.get() > 0

        private fun receiveStarted() {
            activeReceives.incrementAndGet()
            notifyState()
        }

        private fun receiveEnded() {
            activeReceives.decrementAndGet()
            notifyState()
        }
        private val stateListeners = CopyOnWriteArraySet<() -> Unit>()
        fun addStateListener(l: () -> Unit) { stateListeners += l }
        fun removeStateListener(l: () -> Unit) { stateListeners -= l }
        private fun notifyState() = stateListeners.forEach { it() }

        /**
         * `SystemClock.elapsedRealtime()` of the last successful receive (files, also on a
         * link) or received message; 0 = none yet. The home mascot shows WOW for it, live or
         * when the home opens within 30 s (`MoodClock`).
         */
        @Volatile var lastArrival = 0L
            private set
        private val arrivalListeners = CopyOnWriteArraySet<() -> Unit>()

        /** Called on the receiving thread: listeners hop to the main thread themselves. */
        fun addArrivalListener(l: () -> Unit) { arrivalListeners += l }
        fun removeArrivalListener(l: () -> Unit) { arrivalListeners -= l }
        private fun arrived() {
            lastArrival = SystemClock.elapsedRealtime()
            arrivalListeners.forEach { it() }
        }

        /** No-op until the terms are accepted (`Legal`); the service checks again itself. */
        fun start(ctx: Context) {
            if (!Legal.accepted(ctx)) return
            ContextCompat.startForegroundService(ctx, Intent(ctx, ReceiveService::class.java))
        }
        fun stop(ctx: Context) { ctx.stopService(Intent(ctx, ReceiveService::class.java)) }
    }
}

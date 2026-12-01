package app.hoppy.core

import java.util.concurrent.CopyOnWriteArraySet

/**
 * Links and messages (spec §8, ADR 0012): the Offer's `link` / `message` members, their
 * validation, the in-memory link table and the message inbox. Nothing here is ever written
 * to disk. Keep in lockstep with crates/hoppy-core and tools/hoppy_ref.py.
 */

/**
 * Directions of a link, for files (`link.dir`) or messages (`link.msg`, spec §8.6). On the
 * wire (an `open`) it is seen **from the opener**; a [Link] stores it **from this device's
 * view**: [SEND] = this device → peer only, [RECV] = peer → this device only, [NONE] = neither.
 */
enum class LinkDir(val wire: String) {
    SEND("send"), RECV("recv"), BOTH("both"), NONE("none");

    /** The same link seen from the other end (opener's `send` is the receiver's `recv`). */
    fun flipped(): LinkDir = when (this) {
        SEND -> RECV
        RECV -> SEND
        BOTH -> BOTH
        NONE -> NONE
    }

    /** This device may send to the peer. */
    val allowsOut: Boolean get() = this == SEND || this == BOTH

    /** The peer may send to this device. */
    val allowsIn: Boolean get() = this == RECV || this == BOTH

    companion object {
        fun fromWire(s: String?): LinkDir? = entries.firstOrNull { it.wire == s }
    }
}

/** Messages on a link (spec §8.2): refused / each one confirmed by the receiving user / delivered without asking. */
enum class LinkAi(val wire: String) {
    OFF("off"), ASK("ask"), AUTO("auto");

    companion object {
        fun fromWire(s: String?): LinkAi? = entries.firstOrNull { it.wire == s }
    }
}

enum class LinkOp(val wire: String) {
    OPEN("open"), CLOSE("close"), USE("use");

    companion object {
        fun fromWire(s: String?): LinkOp? = entries.firstOrNull { it.wire == s }
    }
}

/**
 * The Offer's `link` member. [dir] (files, opener's view), [ai] and the optional [msg]
 * (messages, opener's view, spec §8.6; null = same as [dir]) only on [LinkOp.OPEN].
 * Serialized in the order op, id, dir, ai, msg.
 */
data class LinkField(
    val op: LinkOp,
    val id: String,
    val dir: LinkDir? = null,
    val ai: LinkAi? = null,
    val msg: LinkDir? = null,
) {
    /** Messages direction from the opener's view: [msg], or [dir] when absent (spec §8.6). */
    val msgDir: LinkDir? get() = msg ?: dir

    fun toMap(): Map<String, Any?> = linkedMapOf<String, Any?>("op" to op.wire, "id" to id).apply {
        if (dir != null) put("dir", dir.wire)
        if (ai != null) put("ai", ai.wire)
        if (msg != null) put("msg", msg.wire)
    }
}

/** The Offer's `message` member. [kind] is `text` or `prompt` (an unknown kind reads as `text`). */
data class Message(val kind: String, val text: String) {
    fun toMap(): Map<String, Any?> = linkedMapOf("kind" to kind, "text" to text)

    companion object {
        const val TEXT = "text"
        const val PROMPT = "prompt"
    }
}

/** A malformed `link` / `message` member: the receiver answers `invalid_offer` (spec §8.2). */
class InvalidOfferException(message: String) : ProtocolException(message)

/** A link was requested toward a peer that did not advertise `links ≥ 1` and `crypto ≥ 1`. */
class LinksUnsupportedException(name: String, message: String = "$name does not support links (needs a newer Hoppy)") :
    java.io.IOException(message)

object LinkRules {
    /** Links per node (spec §8.4); one per peer device. */
    const val MAX_LINKS = 8
    /** A link ends after this long without any datagram from the peer (spec §8.4). */
    const val IDLE_MS = 60_000L
    const val MAX_TEXT_BYTES = 65_536
    const val INBOX_MAX_MESSAGES = 256
    const val INBOX_MAX_BYTES = 4L * 1024 * 1024
    /** `links` value advertised by this node: 2 = §8 with channels (§8.5) and split directions (§8.6). */
    const val LINKS_VERSION = 2
    /** Lowest `links` value a peer must advertise to take `dir:"none"` or `msg` in an `open` (spec §8.6). */
    const val LINKS_SPLIT_MIN = 2
    /** Lowest `links` value a peer must advertise to take `link` / `message` / `channel` (spec §8.1, §8.5). */
    const val LINKS_MIN = 1
    /** Channel label (spec §8.5): 1–64 of `A–Z a–z 0–9 . _ -`. */
    const val MAX_CHANNEL_LEN = 64
    /** The default channel in [InboxMessage.channel] (an offer without `channel`). */
    const val DEFAULT_CHANNEL = ""

    /** 128 bits from a CSPRNG as 32 lowercase hex chars (same shape as a callback token). */
    fun newId(): String = Protocol.newToken()

    fun isValidId(id: String?): Boolean = Protocol.isValidToken(id)

    /** `links` in datagrams and callback hellos: same lenient rule as `crypto` (spec §7.1). */
    fun lenient(v: Any?): Int? = Protocol.lenientCrypto(v)

    /** The peer can take `link` / `message` (spec §8.1). */
    fun supported(peer: Peer): Boolean = (peer.links ?: 0) >= LINKS_MIN && peer.encrypts

    /** A valid `channel` value (spec §8.5). */
    fun isValidChannel(c: String?): Boolean =
        c != null && c.length in 1..MAX_CHANNEL_LEN &&
            c.all { it in 'A'..'Z' || it in 'a'..'z' || it in '0'..'9' || it == '.' || it == '_' || it == '-' }

    /** The Offer's `channel` (spec §8.5): absent / `null` → null; anything malformed → [InvalidOfferException]. */
    internal fun parseChannel(v: Any?): String? {
        if (v == null) return null
        val c = v as? String ?: throw InvalidOfferException("channel is not a string")
        if (!isValidChannel(c)) throw InvalidOfferException("malformed channel")
        return c
    }

    @Suppress("UNCHECKED_CAST")
    internal fun parseLink(v: Any?): LinkField? {
        if (v == null) return null
        val m = v as? Map<String, Any?> ?: throw InvalidOfferException("link is not an object")
        val op = LinkOp.fromWire(m["op"] as? String) ?: throw InvalidOfferException("unknown link op")
        val id = m["id"] as? String
        if (!isValidId(id)) throw InvalidOfferException("malformed link id")
        val rawDir = m["dir"]
        val rawAi = m["ai"]
        val rawMsg = m["msg"]
        if (op != LinkOp.OPEN) {
            if (rawDir != null || rawAi != null || rawMsg != null) throw InvalidOfferException("dir/ai/msg only on open")
            return LinkField(op, id!!)
        }
        val dir = LinkDir.fromWire(rawDir as? String) ?: throw InvalidOfferException("unknown link dir")
        val ai = LinkAi.fromWire(rawAi as? String) ?: throw InvalidOfferException("unknown link ai")
        val msg = if (rawMsg == null) null else LinkDir.fromWire(rawMsg as? String) ?: throw InvalidOfferException("unknown link msg")
        openProblem(dir, ai, msg)?.let { throw InvalidOfferException(it) }
        return LinkField(op, id!!, dir, ai, msg)
    }

    /**
     * Why an `open` with files direction [dir], AI mode [ai] and messages direction [msg]
     * (null = same as [dir]) is invalid (spec §8.6), or null: `dir:"none"` needs `msg`; a link
     * must allow something (files, or messages with `ai` not `off`).
     */
    fun openProblem(dir: LinkDir, ai: LinkAi, msg: LinkDir?): String? = when {
        dir == LinkDir.NONE && msg == null -> "dir none without msg"
        dir == LinkDir.NONE && (msg == LinkDir.NONE || ai == LinkAi.OFF) -> "a link that allows nothing"
        else -> null
    }

    @Suppress("UNCHECKED_CAST")
    internal fun parseMessage(v: Any?): Message? {
        if (v == null) return null
        val m = v as? Map<String, Any?> ?: throw InvalidOfferException("message is not an object")
        val text = m["text"] as? String ?: throw InvalidOfferException("message without text")
        // A lone surrogate is not UTF-8 (Rust's JSON parser refuses it; Python cannot encode it).
        if (hasLoneSurrogate(text)) throw InvalidOfferException("message text is not UTF-8")
        val bytes = text.toByteArray(Charsets.UTF_8).size
        if (bytes < 1 || bytes > MAX_TEXT_BYTES) throw InvalidOfferException("message text of $bytes bytes")
        val kind = if (m["kind"] == Message.PROMPT) Message.PROMPT else Message.TEXT
        return Message(kind, text)
    }

    /** A UTF-16 string with an unpaired surrogate (no UTF-8 form). */
    internal fun hasLoneSurrogate(s: String): Boolean {
        var i = 0
        while (i < s.length) {
            val c = s[i]
            if (Character.isHighSurrogate(c)) {
                if (i + 1 >= s.length || !Character.isLowSurrogate(s[i + 1])) return true
                i += 2
                continue
            }
            if (Character.isLowSurrogate(c)) return true
            i++
        }
        return false
    }

    /**
     * The receiver's checks in the order of spec §8.3, before anyone is asked: shape (the
     * sender must be the handshake's id; [check]), KeyChanged (or a linked id with another
     * key), no link table → `declined`, `open` room → `busy`, link lookup → `link_unknown`,
     * direction → `link_direction`, file names → `invalid_offer`, then `ai` / asking. Same
     * table as Rust `links::judge` and Python `judge` (the `receiver_cases` vectors).
     * [peer]/[trust]: the v1 session (null for v0); [links]: null when this node does not
     * take part in links. Pure: changes nothing.
     */
    fun judge(offer: Offer, peer: PeerKey?, trust: TrustState?, links: Links?): Verdict {
        if (peer != null && offer.sender.id != peer.id) return Verdict.Reject("invalid_offer")
        check(offer, encrypted = peer != null)?.let { return Verdict.Reject(it) }
        val names = offer.files.map { FileNames.sanitize(it.name) }
        fun named(): Verdict =
            if (names.any { it == null }) Verdict.Reject("invalid_offer") else Verdict.AskFiles(names.map { it!! })
        if (peer == null) return named() // v0: [check] refused any link or message
        val linked = links?.forPeer(peer.id)
        if (trust == TrustState.KEY_CHANGED || (linked != null && linked.peerFingerprint != peer.fingerprint)) {
            return Verdict.Blocked
        }
        val link = offer.link
        val message = offer.message
        if (link == null && message == null) return named()
        if (links == null) return Verdict.Reject("declined") // this node does not take part in links
        if (link == null) return Verdict.AskMessage(null) // a message without a link always asks
        return when (link.op) {
            LinkOp.OPEN ->
                if (!links.canAdd(peer.id, link.id)) {
                    Verdict.Reject("busy")
                } else {
                    Verdict.AskLink(link.dir!!.flipped(), link.msgDir!!.flipped(), link.ai!!)
                }
            LinkOp.CLOSE -> Verdict.Close
            LinkOp.USE -> {
                val l = links.find(link.id, peer.id, peer.fingerprint) ?: return Verdict.Reject("link_unknown")
                // Spec §8.6: files check the files direction, messages the messages direction.
                val allowed = if (message != null) l.msgDir else l.filesDir
                if (!allowed.allowsIn) return Verdict.Reject("link_direction")
                if (message != null) {
                    when (l.ai) {
                        LinkAi.OFF -> Verdict.Reject("declined")
                        LinkAi.ASK -> Verdict.AskMessage(l)
                        LinkAi.AUTO -> Verdict.DeliverMessage(l)
                    }
                } else if (names.any { it == null }) {
                    Verdict.Reject("invalid_offer")
                } else {
                    Verdict.LinkFiles(l, names.map { it!! })
                }
            }
        }
    }

    /**
     * The Decision reason for an offer that is not valid (spec §3 + §8.2), or null.
     * [encrypted]: the offer arrived in a v1 session (`link` / `message` are invalid in v0).
     * File names are checked by the caller (§4).
     */
    fun check(offer: Offer, encrypted: Boolean): String? {
        val link = offer.link
        val message = offer.message
        val empty = offer.files.isEmpty()
        return when {
            (link != null || message != null || offer.channel != null) && !encrypted -> "invalid_offer"
            // Shape of link / message first (same order as the Rust core); no channel on open/close (§8.5).
            link?.op == LinkOp.OPEN || link?.op == LinkOp.CLOSE ->
                if (!empty || message != null || offer.channel != null) "invalid_offer" else null
            message != null -> if (!empty) "invalid_offer" else null
            empty -> "invalid_offer"
            offer.files.size > Protocol.MAX_FILES -> "too_many_files"
            !offer.sizesFit -> "invalid_offer" // spec §3, after the file count (like Rust)
            else -> null
        }
    }

    /**
     * Parses and checks an Offer JSON object: null if valid, else the Decision reason
     * (`invalid_offer`, `too_many_files`). For tests and tools.
     */
    fun checkJson(m: Map<String, Any?>, encrypted: Boolean = true): String? {
        val offer = try {
            Offer.from(m)
        } catch (e: ProtocolException) {
            return "invalid_offer"
        }
        if (offer.files.any { FileNames.sanitize(it.name) == null }) return "invalid_offer"
        return check(offer, encrypted)
    }
}

/** What a receiver does with an offer ([LinkRules.judge]), decided before anyone is asked. */
sealed class Verdict {
    /** Decision `{"accept":false,"reason":…}` without asking. */
    data class Reject(val reason: String) : Verdict()

    /**
     * KeyChanged (spec §7.5) or a session claiming a linked device's id with another key
     * (§8.4): wire `declined` without asking, the user is warned (`key_changed`). Any link stays.
     */
    object Blocked : Verdict()

    /** Plain files: ask the user. [names] are sanitized (spec §4). */
    data class AskFiles(val names: List<String>) : Verdict()

    /** `open`: ask the user; [filesDir] and [msgDir] from this device's view. */
    data class AskLink(val filesDir: LinkDir, val msgDir: LinkDir, val ai: LinkAi) : Verdict()

    /** A message without a link ([link] null), or on a link with `ai: ask`: ask the user. */
    data class AskMessage(val link: Link?) : Verdict()

    /** `close`: accept + Result ok without asking (removed only if the key matches). */
    object Close : Verdict()

    /** Files on [link]: accepted without asking. */
    data class LinkFiles(val link: Link, val names: List<String>) : Verdict()

    /** A message on a link with `ai: auto`: delivered without asking. */
    data class DeliverMessage(val link: Link) : Verdict()

    /** `accept`, `ask` or the wire reason: the `expect` of the `receiver_cases` vectors. */
    val summary: String
        get() = when (this) {
            is Reject -> reason
            Blocked -> "declined"
            is AskFiles, is AskLink, is AskMessage -> "ask"
            Close, is LinkFiles, is DeliverMessage -> "accept"
        }
}

/**
 * One active link (spec §8.3): bound to the peer's device id **and** static key
 * ([peerFingerprint], derived from it). [filesDir] and [msgDir] (spec §8.6) are from this
 * device's view. In memory only.
 */
data class Link(
    val id: String,
    val peerId: String,
    val peerName: String,
    val peerFingerprint: String,
    val filesDir: LinkDir,
    val ai: LinkAi,
    /** This device sent the `open`. */
    val openedHere: Boolean,
    val createdMs: Long,
    val msgDir: LinkDir = filesDir,
) {
    /** This device may send files on the link. */
    val sendsFiles: Boolean get() = filesDir.allowsOut

    /** This device may send messages on the link (the peer refuses them anyway when its `ai` is `off`). */
    val sendsMessages: Boolean get() = msgDir.allowsOut
}

/**
 * A delivered message (spec §8.3), or a delivered files offer that carried a channel (§8.5:
 * [kind] [FILES], [files] = the published names, [text] = them one per line; no contents).
 * [linkId] null: sent without a link. [channel]: [LinkRules.DEFAULT_CHANNEL] when absent.
 */
data class InboxMessage(
    val seq: Long,
    val peerId: String,
    val peerName: String,
    val kind: String,
    val text: String,
    val linkId: String?,
    /** Wall clock, ms (display only). */
    val receivedAt: Long,
    val channel: String = LinkRules.DEFAULT_CHANNEL,
    val files: List<String> = emptyList(),
) {
    val bytes: Int get() = text.toByteArray(Charsets.UTF_8).size

    val isFiles: Boolean get() = kind == FILES

    companion object {
        /** [kind] of a files entry (local only, never on the wire). */
        const val FILES = "files"
    }
}

/**
 * Messages delivered to this device: ≤ 256, ≤ 4 MiB of text, oldest dropped first. Never on
 * disk. Entries are filed per channel (spec §8.5): [take] consumes one channel's entries (an
 * AI reader), [messages] shows everything without consuming (the app's list).
 */
class Inbox {
    private val list = ArrayDeque<InboxMessage>()
    private var bytes = 0L
    private var nextSeq = 1L
    private val listeners = CopyOnWriteArraySet<() -> Unit>()

    fun addListener(l: () -> Unit) { listeners += l }
    fun removeListener(l: () -> Unit) { listeners -= l }

    fun add(peer: DeviceInfo, message: Message, linkId: String?, channel: String? = null): InboxMessage =
        add(peer.id, peer.name, message, linkId, channel)

    /** [peerId]/[peerName]: from the session's handshake, never from the offer. [channel] null = default. */
    fun add(peerId: String, peerName: String, message: Message, linkId: String?, channel: String? = null): InboxMessage =
        push(peerId, peerName, message.kind, message.text, linkId, channel, emptyList())

    /** A delivered files offer that carried [channel] (spec §8.5): the published [names] only. */
    fun addFiles(peerId: String, peerName: String, names: List<String>, linkId: String?, channel: String): InboxMessage =
        push(peerId, peerName, InboxMessage.FILES, names.joinToString("\n"), linkId, channel, names.toList())

    private fun push(
        peerId: String,
        peerName: String,
        kind: String,
        text: String,
        linkId: String?,
        channel: String?,
        files: List<String>,
    ): InboxMessage {
        val m = synchronized(this) {
            val m = InboxMessage(
                nextSeq++, peerId, peerName, kind, text, linkId, System.currentTimeMillis(),
                channel ?: LinkRules.DEFAULT_CHANNEL, files,
            )
            list.addLast(m)
            bytes += m.bytes
            while (list.size > LinkRules.INBOX_MAX_MESSAGES || bytes > LinkRules.INBOX_MAX_BYTES) {
                bytes -= list.removeFirst().bytes
            }
            m
        }
        notifyListeners()
        return m
    }

    /** Oldest first. */
    @Synchronized
    fun messages(): List<InboxMessage> = list.toList()

    @Synchronized
    fun get(seq: Long): InboxMessage? = list.firstOrNull { it.seq == seq }

    /**
     * Consuming read of one channel (spec §8.5): returns its entries, oldest first, and removes
     * them, so another reader of that channel never gets them. [channel] null or "" = default.
     */
    fun take(channel: String? = null): List<InboxMessage> {
        val c = channel ?: LinkRules.DEFAULT_CHANNEL
        val taken = synchronized(this) {
            val out = list.filter { it.channel == c }
            if (out.isNotEmpty()) {
                list.removeAll { it.channel == c }
                bytes -= out.sumOf { it.bytes.toLong() }
            }
            out
        }
        if (taken.isNotEmpty()) notifyListeners()
        return taken
    }

    @Synchronized
    fun totalBytes(): Long = bytes

    fun clear() {
        synchronized(this) {
            list.clear()
            bytes = 0
        }
        notifyListeners()
    }

    private fun notifyListeners() = listeners.forEach { runCatching { it() } }
}

/** A device whose link-less messages are delivered without asking ([MessageAllowlist]). */
data class AllowedSender(val peerId: String, val peerName: String, val peerFingerprint: String)

/**
 * "Don't ask again until Hoppy closes" for messages (ADR 0012): devices whose messages
 * **without a link** are delivered without asking. Keyed by device id **and** static key
 * fingerprint: a session from that id with another key never matches (and is refused as
 * KeyChanged before this is consulted). Never applies to link `open` (always asked, spec
 * §8.3), to files, or to messages on a link (the link's `ai` decides). In memory only:
 * never written to disk, so it ends with the process. Not wire protocol. Thread-safe.
 */
class MessageAllowlist {
    private val byPeer = LinkedHashMap<String, AllowedSender>()
    private val listeners = CopyOnWriteArraySet<() -> Unit>()

    fun addListener(l: () -> Unit) { listeners += l }
    fun removeListener(l: () -> Unit) { listeners -= l }

    /** Allows [peer] (its id and key, from the session's handshake). Replaces an older entry for that id. */
    fun allow(peer: PeerKey) = allow(peer.id, peer.name, peer.fingerprint)

    fun allow(peerId: String, peerName: String, fingerprint: String) {
        synchronized(this) { byPeer[peerId] = AllowedSender(peerId, peerName, fingerprint) }
        notifyListeners()
    }

    /** True only for the same device id **and** key that were allowed. */
    @Synchronized
    fun allows(peerId: String, fingerprint: String): Boolean =
        peerId.isNotEmpty() && fingerprint.isNotEmpty() && byPeer[peerId]?.peerFingerprint == fingerprint

    /** Asks again for [peerId]'s messages. */
    fun revoke(peerId: String): Boolean {
        val removed = synchronized(this) { byPeer.remove(peerId) != null }
        if (removed) notifyListeners()
        return removed
    }

    /** Oldest first. */
    @Synchronized
    fun list(): List<AllowedSender> = byPeer.values.toList()

    fun clear() {
        val changed = synchronized(this) { byPeer.isNotEmpty().also { byPeer.clear() } }
        if (changed) notifyListeners()
    }

    private fun notifyListeners() = listeners.forEach { runCatching { it() } }
}

/**
 * The link table of a node (spec §8.3–8.4) plus its [inbox] and [messageAllow]. One per process, shared by the
 * sender, the receiver and discovery (which reports datagrams with [seen] / [peerGone]).
 * A link stays alive while its peer shows signs of life: any valid announce, query or
 * callback datagram from its id, or an accepted session on the link ([seen] for both). A
 * session with another key never ends a link ([LinkRules.judge] refuses it): `bye` and the
 * idle rule are unauthenticated, so a LAN attacker can end a link early but never use it.
 * Thread-safe; listeners run on the calling thread. [clock] is monotonic ms.
 */
class Links(private val clock: () -> Long = HandshakeGuard::nowMs) {
    private val byId = LinkedHashMap<String, Link>()
    private val lastSeen = HashMap<String, Long>()
    private val listeners = CopyOnWriteArraySet<() -> Unit>()
    val inbox = Inbox()
    /** Devices whose link-less messages go without asking until the process ends ([MessageAllowlist]). */
    val messageAllow = MessageAllowlist()

    fun addListener(l: () -> Unit) { listeners += l }
    fun removeListener(l: () -> Unit) { listeners -= l }

    /** Active links (oldest first), after dropping idle ones. */
    fun list(): List<Link> {
        expire()
        return synchronized(this) { byId.values.toList() }
    }

    fun forPeer(peerId: String): Link? = list().firstOrNull { it.peerId == peerId }

    /** The link of [peerId] if it lets this device send files to it. */
    fun outgoing(peerId: String): Link? = forPeer(peerId)?.takeIf { it.sendsFiles }

    /** The link of [peerId] if it lets this device send messages to it (spec §8.6). */
    fun outgoingMessages(peerId: String): Link? = forPeer(peerId)?.takeIf { it.sendsMessages }

    fun get(id: String): Link? = list().firstOrNull { it.id == id }

    /**
     * An `open` from [peerId] could be recorded now: at most 8 (one per peer, replaced), and
     * [id], if given, not held by another peer's link.
     */
    @Synchronized
    fun canAdd(peerId: String, id: String? = null): Boolean {
        val clash = id?.let { byId[it] }
        if (clash != null && clash.peerId != peerId) return false
        return byId.values.any { it.peerId == peerId } || byId.size < LinkRules.MAX_LINKS
    }

    /**
     * Records [link], replacing an older one with the same peer. False (nothing changed) at
     * the limit of 8 or if its id is taken by another peer's link.
     */
    fun add(link: Link): Boolean {
        expire()
        synchronized(this) {
            val clash = byId[link.id]
            if (clash != null && clash.peerId != link.peerId) return false
            if (!canAdd(link.peerId)) return false
            byId.values.removeIf { it.peerId == link.peerId }
            byId[link.id] = link
            lastSeen[link.peerId] = clock()
        }
        notifyListeners()
        return true
    }

    /** A `close` (spec §8.3): removes the link only if [fingerprint] is its peer's key. */
    fun close(id: String, fingerprint: String): Boolean = removeIf { it.id == id && it.peerFingerprint == fingerprint }

    /**
     * Changes the AI mode of link [id] on this side only (memory only, nothing goes on the
     * wire: the peer still sends `use` the same way). Used for "always accept until Hoppy
     * closes" (`ask` → `auto`). Returns the updated link, or null if there is none.
     */
    fun setAi(id: String, ai: LinkAi): Link? {
        expire()
        val updated: Link
        synchronized(this) {
            val old = byId[id] ?: return null
            if (old.ai == ai) return old
            updated = old.copy(ai = ai)
            byId[id] = updated
        }
        notifyListeners()
        return updated
    }

    /** Local close (the user, or `link_unknown` from the peer). */
    fun remove(id: String): Link? {
        var removed: Link? = null
        synchronized(this) { removed = byId.remove(id) }
        if (removed != null) notifyListeners()
        return removed
    }

    /** The link `use` may refer to: same id, peer id and key (spec §8.3), else null. */
    fun find(id: String, peerId: String, fingerprint: String): Link? =
        get(id)?.takeIf { it.peerId == peerId && it.peerFingerprint == fingerprint }

    /**
     * A sign of life of [peerId]: a valid announce, query or callback datagram from its id, or
     * an accepted session on its link (spec §8.4). Remembered only for linked peers.
     */
    @Synchronized
    fun seen(peerId: String) {
        if (byId.values.any { it.peerId == peerId }) lastSeen[peerId] = clock()
    }

    /** The peer said `bye`: its links end. */
    fun peerGone(peerId: String) {
        removeIf { it.peerId == peerId }
    }

    /** Drops links whose peer sent no datagram for [LinkRules.IDLE_MS]. */
    fun expire() {
        val now = clock()
        removeIf { now - (lastSeen[it.peerId] ?: it.createdMs) >= LinkRules.IDLE_MS }
    }

    /** Forgets everything, the message allowlist included (process exit / tests). */
    fun clear() {
        removeIf { true }
        messageAllow.clear()
    }

    /** [filesMine] / [msgMine]: from this device's view. */
    fun newLink(
        peer: PeerKey,
        filesMine: LinkDir,
        ai: LinkAi,
        openedHere: Boolean,
        id: String = LinkRules.newId(),
        msgMine: LinkDir = filesMine,
    ) = Link(id, peer.id, peer.name, peer.fingerprint, filesMine, ai, openedHere, clock(), msgMine)

    private fun removeIf(pred: (Link) -> Boolean): Boolean {
        val changed: Boolean
        synchronized(this) {
            changed = byId.values.removeIf(pred)
            if (changed) lastSeen.keys.retainAll(byId.values.map { it.peerId }.toSet())
        }
        if (changed) notifyListeners()
        return changed
    }

    private fun notifyListeners() = listeners.forEach { runCatching { it() } }
}

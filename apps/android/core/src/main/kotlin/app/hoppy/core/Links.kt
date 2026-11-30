package app.hoppy.core

import java.util.concurrent.CopyOnWriteArraySet

/**
 * Links and messages (spec §8, ADR 0012): the Offer's `link` / `message` members, their
 * validation, the in-memory link table and the message inbox. Nothing here is ever written
 * to disk. Keep in lockstep with crates/hoppy-core and tools/hoppy_ref.py.
 */

/**
 * Directions of a link. On the wire (`link.dir` of an `open`) it is seen **from the opener**;
 * a [Link] stores it **from this device's view**: [SEND] = this device → peer only,
 * [RECV] = peer → this device only.
 */
enum class LinkDir(val wire: String) {
    SEND("send"), RECV("recv"), BOTH("both");

    /** The same link seen from the other end (opener's `send` is the receiver's `recv`). */
    fun flipped(): LinkDir = when (this) {
        SEND -> RECV
        RECV -> SEND
        BOTH -> BOTH
    }

    /** This device may send to the peer. */
    val allowsOut: Boolean get() = this != RECV

    /** The peer may send to this device. */
    val allowsIn: Boolean get() = this != SEND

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

/** The Offer's `link` member. [dir] (opener's view) and [ai] only on [LinkOp.OPEN]. */
data class LinkField(val op: LinkOp, val id: String, val dir: LinkDir? = null, val ai: LinkAi? = null) {
    fun toMap(): Map<String, Any?> = linkedMapOf<String, Any?>("op" to op.wire, "id" to id).apply {
        if (dir != null) put("dir", dir.wire)
        if (ai != null) put("ai", ai.wire)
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
class LinksUnsupportedException(name: String) : java.io.IOException("$name does not support links (needs a newer Hoppy)")

object LinkRules {
    /** Links per node (spec §8.4); one per peer device. */
    const val MAX_LINKS = 8
    /** A link ends after this long without any datagram from the peer (spec §8.4). */
    const val IDLE_MS = 60_000L
    const val MAX_TEXT_BYTES = 65_536
    const val INBOX_MAX_MESSAGES = 256
    const val INBOX_MAX_BYTES = 4L * 1024 * 1024
    /** `links` value advertised by nodes implementing §8. */
    const val LINKS_VERSION = 1

    /** 128 bits from a CSPRNG as 32 lowercase hex chars (same shape as a callback token). */
    fun newId(): String = Protocol.newToken()

    fun isValidId(id: String?): Boolean = Protocol.isValidToken(id)

    /** `links` in datagrams and callback hellos: same lenient rule as `crypto` (spec §7.1). */
    fun lenient(v: Any?): Int? = Protocol.lenientCrypto(v)

    /** The peer can take `link` / `message` (spec §8.1). */
    fun supported(peer: Peer): Boolean = (peer.links ?: 0) >= LINKS_VERSION && peer.encrypts

    @Suppress("UNCHECKED_CAST")
    internal fun parseLink(v: Any?): LinkField? {
        if (v == null) return null
        val m = v as? Map<String, Any?> ?: throw InvalidOfferException("link is not an object")
        val op = LinkOp.fromWire(m["op"] as? String) ?: throw InvalidOfferException("unknown link op")
        val id = m["id"] as? String
        if (!isValidId(id)) throw InvalidOfferException("malformed link id")
        val rawDir = m["dir"]
        val rawAi = m["ai"]
        if (op != LinkOp.OPEN) {
            if (rawDir != null || rawAi != null) throw InvalidOfferException("dir/ai only on open")
            return LinkField(op, id!!)
        }
        val dir = LinkDir.fromWire(rawDir as? String) ?: throw InvalidOfferException("unknown link dir")
        val ai = LinkAi.fromWire(rawAi as? String) ?: throw InvalidOfferException("unknown link ai")
        return LinkField(op, id!!, dir, ai)
    }

    @Suppress("UNCHECKED_CAST")
    internal fun parseMessage(v: Any?): Message? {
        if (v == null) return null
        val m = v as? Map<String, Any?> ?: throw InvalidOfferException("message is not an object")
        val text = m["text"] as? String ?: throw InvalidOfferException("message without text")
        val bytes = text.toByteArray(Charsets.UTF_8).size
        if (bytes < 1 || bytes > MAX_TEXT_BYTES) throw InvalidOfferException("message text of $bytes bytes")
        val kind = if (m["kind"] == Message.PROMPT) Message.PROMPT else Message.TEXT
        return Message(kind, text)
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
            (link != null || message != null) && !encrypted -> "invalid_offer"
            // Shape of link / message first (same order as the Rust core).
            link?.op == LinkOp.OPEN || link?.op == LinkOp.CLOSE -> if (!empty || message != null) "invalid_offer" else null
            message != null -> if (!empty) "invalid_offer" else null
            empty -> "invalid_offer"
            offer.files.size > Protocol.MAX_FILES -> "too_many_files"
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

/**
 * One active link (spec §8.3): bound to the peer's device id **and** static key
 * ([peerFingerprint], derived from it). [dir] is from this device's view. In memory only.
 */
data class Link(
    val id: String,
    val peerId: String,
    val peerName: String,
    val peerFingerprint: String,
    val dir: LinkDir,
    val ai: LinkAi,
    /** This device sent the `open`. */
    val openedHere: Boolean,
    val createdMs: Long,
)

/** A delivered message (spec §8.3). [linkId] null: sent without a link (the user was asked). */
data class InboxMessage(
    val seq: Long,
    val peerId: String,
    val peerName: String,
    val kind: String,
    val text: String,
    val linkId: String?,
    /** Wall clock, ms (display only). */
    val receivedAt: Long,
) {
    val bytes: Int get() = text.toByteArray(Charsets.UTF_8).size
}

/** Messages delivered to this device: ≤ 256, ≤ 4 MiB of text, oldest dropped first. Never on disk. */
class Inbox {
    private val list = ArrayDeque<InboxMessage>()
    private var bytes = 0L
    private var nextSeq = 1L
    private val listeners = CopyOnWriteArraySet<() -> Unit>()

    fun addListener(l: () -> Unit) { listeners += l }
    fun removeListener(l: () -> Unit) { listeners -= l }

    fun add(peer: DeviceInfo, message: Message, linkId: String?): InboxMessage {
        val m = synchronized(this) {
            val m = InboxMessage(nextSeq++, peer.id, peer.name, message.kind, message.text, linkId, System.currentTimeMillis())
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

/**
 * The link table of a node (spec §8.3–8.4) plus its [inbox]. One per process, shared by the
 * sender, the receiver and discovery (which reports datagrams with [seen] / [peerGone]).
 * Thread-safe; listeners run on the calling thread. [clock] is monotonic ms.
 */
class Links(private val clock: () -> Long = HandshakeGuard::nowMs) {
    private val byId = LinkedHashMap<String, Link>()
    private val lastSeen = HashMap<String, Long>()
    private val listeners = CopyOnWriteArraySet<() -> Unit>()
    val inbox = Inbox()

    fun addListener(l: () -> Unit) { listeners += l }
    fun removeListener(l: () -> Unit) { listeners -= l }

    /** Active links (oldest first), after dropping idle ones. */
    fun list(): List<Link> {
        expire()
        return synchronized(this) { byId.values.toList() }
    }

    fun forPeer(peerId: String): Link? = list().firstOrNull { it.peerId == peerId }

    /** The link of [peerId] if it lets this device send to it. */
    fun outgoing(peerId: String): Link? = forPeer(peerId)?.takeIf { it.dir.allowsOut }

    fun get(id: String): Link? = list().firstOrNull { it.id == id }

    /** An `open` from [peerId] could be recorded now (at most 8; one per peer is replaced). */
    @Synchronized
    fun canAdd(peerId: String): Boolean =
        byId.values.any { it.peerId == peerId } || byId.size < LinkRules.MAX_LINKS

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

    /** A session showed [peerId] with [fingerprint]: links pinned to another key end (spec §8.4). */
    fun observeKey(peerId: String, fingerprint: String) {
        removeIf { it.peerId == peerId && it.peerFingerprint != fingerprint }
    }

    /** A discovery datagram from [peerId] (announce / query). Remembered only for linked peers. */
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

    /** Forgets everything (process exit / tests). */
    fun clear() = removeIf { true }

    fun newLink(peer: PeerKey, dirMine: LinkDir, ai: LinkAi, openedHere: Boolean, id: String = LinkRules.newId()) =
        Link(id, peer.id, peer.name, peer.fingerprint, dirMine, ai, openedHere, clock())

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

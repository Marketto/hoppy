package app.hoppy.core

import java.io.File
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import kotlin.system.exitProcess

/**
 * Tiny CLI over the Kotlin core, used by tools/interop.sh to test the Android networking
 * and v1 encryption code against the Rust CLI and the Python reference.
 *
 *   send HOST PORT FILE...                    receive DIR PORT [UDP_PORT]
 *   send-peer UDP_PORT [--no-direct] FILE...  (discovers 127.0.0.1:UDP_PORT; callback, spec §6)
 *   peers SEED_PORT
 *   link UDP_PORT DIR AI [--msg DIR] [--channel NAME] [FILE...]
 *                                    (spec §8: open a link (DIR = files send|recv|both|none, AI, and
 *                                     `--msg` = messages direction, §8.6, from this side), send FILEs
 *                                     on it, a `prompt` message if AI != off and messages may go out,
 *                                     close, then use the closed link once more (must be
 *                                     `link_unknown`); prints each step)
 *   msg UDP_PORT TEXT [--channel NAME]  (a message without a link: the receiver asks)
 *
 * `--channel NAME` (spec §8.5) puts `channel` on the files and the messages sent.
 *
 * `receive` implements §8 like `hoppy receive --yes`: it accepts link requests and messages
 * without asking and prints "link open dir=<its view> ai=<ai>[ msg=<its view>]" (msg only when it
 * differs from dir, spec §8.6), "message <kind> <text>".
 * Every inbox entry is also printed as one JSON line (spec §8.5), e.g.
 * {"event":"inbox","channel":"a","kind":"prompt","link":true,"text":"hi"} or
 * {"event":"inbox","channel":"a","kind":"files","link":true,"files":["x.bin"]}
 * (`channel` is "" for the default channel).
 *
 * Identity: with HOPPY_KT_DIR set, the key and trust store live there (identity.key,
 * trust.json) and are shared by every process, like Android's filesDir; else in memory.
 * HOPPY_KT_ID overrides the device id (default `kotlin-interop`).
 * Output: sessions print "🔒 encrypted · <trust> · <4 emoji>" or "NOT encrypted".
 */
fun main(argv: Array<String>) {
    // `--channel NAME` may appear anywhere after the command (spec §8.5).
    val channelAt = argv.indexOf("--channel")
    val channel = if (channelAt >= 0) argv.getOrNull(channelAt + 1) ?: error("--channel needs a NAME") else null
    // `--msg DIR` (spec §8.6) likewise, for `link`.
    val msgAt = argv.indexOf("--msg")
    val msgArg = if (msgAt >= 0) argv.getOrNull(msgAt + 1) ?: error("--msg needs a DIR") else null
    val args = argv.filterIndexed { i, _ ->
        !((channelAt >= 0 && (i == channelAt || i == channelAt + 1)) || (msgAt >= 0 && (i == msgAt || i == msgAt + 1)))
    }.toTypedArray()
    // HOPPY_KT_ID: a second Kotlin node on the same machine (Kotlin ↔ Kotlin link tests).
    val me = System.getenv("HOPPY_KT_ID")?.let { DeviceInfo(it, "InteropKotlin-$it", "android") }
        ?: DeviceInfo("kotlin-interop", "InteropKotlin", "android")
    val local = System.getenv("HOPPY_KT_DIR")?.let { dir ->
        Local(me, DeviceKey.loadOrCreate(File(dir, "identity.key")), Trust.open(File(dir, "trust.json")))
    }?.let { Local(it.device, it.key, it.trust, links = Links()) } ?: Local.ephemeral(me, Links())
    fun describe(s: SessionInfo) =
        if (!s.encrypted) "NOT encrypted" else "🔒 encrypted · ${s.trust?.wire} · ${s.sas?.text}"
    val printer = object : SendListener {
        override fun onSession(info: SessionInfo) = println("session ${describe(info)}")
        override fun onWarning(warning: Warning) = println("warning $warning")
    }
    fun finish(outcome: Result<SendOutcome>): Nothing {
        outcome.onSuccess { println(it) }.onFailure { println("error ${it::class.simpleName}: ${it.message}") }
        exitProcess(if (outcome.getOrNull() == SendOutcome.Delivered) 0 else 1)
    }
    when (args.firstOrNull()) {
        "send" -> finish(
            runCatching {
                TransferClient.send(
                    InetAddress.getByName(args[1]), args[2].toInt(), local, args.drop(3).map { FileSource(File(it)) }, printer,
                )
            },
        )
        "receive" -> {
            val rest = args.drop(1)
            val dir = File(rest[0])
            val server = ServerSocket(rest[1].toInt())
            val node = (rest.getOrNull(2)?.let { DiscoveryNode(me, bindPort = it.toInt(), useMulticast = false) } ?: DiscoveryNode(me))
                .apply { transferPort = server.localPort; links = local.links; start() }
            val inbox = local.links!!.inbox
            var printed = 0L
            inbox.addListener {
                synchronized(inbox) {
                    for (e in inbox.messages().filter { it.seq > printed }) {
                        printed = e.seq
                        val event = linkedMapOf<String, Any?>("event" to "inbox", "channel" to e.channel, "kind" to e.kind, "link" to (e.linkId != null))
                        if (e.isFiles) event["files"] = e.files else event["text"] = e.text
                        println(Json.encode(event))
                    }
                }
                System.out.flush()
            }
            println("receiving on ${server.localPort} fingerprint ${local.fingerprint}")
            System.out.flush()
            val handler = object : ReceiveHandler {
                override fun decide(offer: Offer, from: InetAddress, session: SessionInfo): Boolean {
                    println("offer from ${offer.sender.name}: ${describe(session)}")
                    return true
                }
                override fun autoAccepts() = true // like `hoppy receive --yes`: never pins
                override fun decideLink(offer: Offer, from: InetAddress, session: SessionInfo, dir: LinkDir, msg: LinkDir, ai: LinkAi): Boolean {
                    // `msg=` only when it differs from dir (spec §8.6), so older log patterns still match.
                    val split = if (msg != dir) " msg=${msg.wire}" else ""
                    println("link open dir=${dir.wire} ai=${ai.wire}$split from ${offer.sender.name}: ${describe(session)}")
                    return true
                }
                override fun decideMessage(offer: Offer, from: InetAddress, session: SessionInfo, message: Message, link: Link?) = true
                override fun onLinkFiles(offer: Offer, from: InetAddress, session: SessionInfo, link: Link) =
                    println("link files ${offer.files.size} (not asked)")
                override fun onMessage(from: InetAddress, message: InboxMessage) =
                    println("message ${message.kind} ${if (message.linkId != null) "link" else "nolink"} ${message.text}")
                override fun onFinished(from: InetAddress, offer: Offer, saved: List<String>, error: String?) =
                    println("finished ${saved.size} error=$error" + (offer.channel?.let { " channel=$it" } ?: ""))
                override fun onBlocked(from: InetAddress, offer: Offer, session: SessionInfo, reason: String) =
                    println("blocked ${offer.sender.name}: $reason")
                override fun onWarning(from: InetAddress, warning: Warning) = when (warning) {
                    is Warning.HandshakeAborts ->
                        println("WARNING: ${warning.recent} encrypted connections broken off right after the handshake")
                    is Warning.TrustNotSaved -> println("WARNING: ${warning.message}")
                }
            }
            CallbackReceiver.install(node, DirectorySink(dir), handler, local)
            while (true) {
                val client = server.accept()
                Thread { TransferServer.handle(client, DirectorySink(dir), handler, local) }.start()
            }
        }
        "send-peer" -> {
            val direct = args[2] != "--no-direct"
            val files = args.drop(if (direct) 2 else 3).map { FileSource(File(it)) }
            val node = DiscoveryNode(
                me, bindPort = 0, useMulticast = false,
                seeds = listOf(InetSocketAddress(InetAddress.getLoopbackAddress(), args[1].toInt())),
            )
            node.start()
            val deadline = System.currentTimeMillis() + 5_000
            while (node.peers().isEmpty() && System.currentTimeMillis() < deadline) Thread.sleep(50)
            val peer = node.peers().firstOrNull() ?: run { System.err.println("no peer"); exitProcess(1) }
            val outcome = runCatching {
                if (direct) TransferClient.sendToPeer(peer, local, files, node, printer)
                else TransferClient.sendViaCallback(peer, local, files, node, printer)
            }
            node.stop()
            finish(outcome)
        }
        "link", "msg" -> {
            val node = DiscoveryNode(
                me, bindPort = 0, useMulticast = false,
                seeds = listOf(InetSocketAddress(InetAddress.getLoopbackAddress(), args[1].toInt())),
            )
            node.links = local.links
            node.start()
            val deadline = System.currentTimeMillis() + 5_000
            while (node.peers().isEmpty() && System.currentTimeMillis() < deadline) Thread.sleep(50)
            val peer = node.peers().firstOrNull() ?: run { System.err.println("no peer"); exitProcess(1) }
            val outcome = runCatching {
                if (args[0] == "msg") {
                    TransferClient.sendMessage(peer, local, Message(Message.TEXT, args[2]), node, printer, channel = channel)
                } else {
                    val dir = LinkDir.fromWire(args[2]) ?: error("DIR: send|recv|both|none")
                    val ai = LinkAi.fromWire(args[3]) ?: error("AI: off|ask|auto")
                    val msg = msgArg?.let { LinkDir.fromWire(it) ?: error("--msg DIR: send|recv|both|none") }
                    val opened = TransferClient.openLink(peer, local, dir, ai, node, printer, msg)
                    println("open $opened")
                    if (opened != SendOutcome.Delivered) return@runCatching opened
                    val link = local.links!!.forPeer(peer.device.id)!!
                    val files = args.drop(4).map { FileSource(File(it)) }
                    var last: SendOutcome = opened
                    if (files.isNotEmpty()) {
                        last = TransferClient.sendToPeer(peer, local, files, node, printer, link, channel)
                        println("files $last")
                    }
                    if (last == SendOutcome.Delivered && ai != LinkAi.OFF && link.sendsMessages) {
                        last = TransferClient.sendMessage(peer, local, Message(Message.PROMPT, "hello from kotlin"), node, printer, link, channel)
                        println("message $last")
                    }
                    println("close ${TransferClient.closeLink(peer, local, link, node)}")
                    // A stale copy of the closed link: the receiver must answer link_unknown,
                    // and this side forgets it again.
                    local.links!!.add(link)
                    val stale = TransferClient.sendMessage(peer, local, Message(Message.TEXT, "after close"), node, printer, link)
                    val dropped = local.links!!.get(link.id) == null
                    println("stale $stale dropped=$dropped")
                    if (stale != SendOutcome.Declined("link_unknown") || !dropped) return@runCatching stale
                    last
                }
            }
            node.stop()
            finish(outcome)
        }
        "peers" -> {
            val node = DiscoveryNode(
                me, bindPort = 0,
                seeds = listOf(InetSocketAddress(InetAddress.getLoopbackAddress(), args[1].toInt())),
            )
            node.start()
            Thread.sleep(2_000)
            node.peers().forEach {
                val links = if (LinkRules.supported(it)) " links" else ""
                println("${it.device.name} ${it.device.platform} ${if (it.encrypts) "v1" else "v0"}$links ${it.address.hostAddress}:${it.port}")
            }
            node.stop()
        }
        else -> {
            System.err.println(
                "usage: send HOST PORT FILE... | receive DIR PORT [UDP_PORT] | " +
                    "send-peer UDP_PORT [--no-direct] FILE... | peers SEED_PORT | link UDP_PORT DIR AI [--msg DIR] [--channel NAME] [FILE...] | " +
                    "msg UDP_PORT TEXT [--channel NAME]",
            )
            exitProcess(2)
        }
    }
}

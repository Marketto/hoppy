package app.hoppy.core

import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.file.Files
import kotlin.concurrent.thread
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Links and messages (spec §8): the `links` vectors of docs/test-vectors.json, the table, sessions. */
@Suppress("UNCHECKED_CAST")
class LinksTest {
    // ------------------------------------------------------------------ vectors

    private fun vectors(): Map<String, Any?> {
        var dir: File? = File("").absoluteFile
        while (dir != null && !File(dir, "docs/test-vectors.json").exists()) dir = dir.parentFile
        return Json.decodeObject(File(dir!!, "docs/test-vectors.json").readText())
    }

    /** The `links` block (top level, or inside `v1`); the vector tests skip only while it is absent. */
    private val linkVectors: Map<String, Any?>? by lazy {
        val all = vectors()
        (all["links"] ?: (all["v1"] as? Map<String, Any?>)?.get("links")) as? Map<String, Any?>
    }

    private fun lv(): Map<String, Any?> {
        val v = linkVectors
        assumeTrue("docs/test-vectors.json has no `links` block yet", v != null)
        return v!!
    }

    @Test
    fun announceVector() {
        val text = lv()["announce_json"] as String
        val msg = DiscoveryMessage.decode(text.toByteArray())
        assertNotNull(msg)
        assertTrue((msg.links ?: 0) >= LinkRules.LINKS_MIN)
        assertEquals(1, msg.crypto)
        assertEquals(text, String(msg.encode()))
    }

    @Test
    fun callbackHelloVector() {
        val text = lv()["callback_hello_json"] as String
        val m = Json.decodeObject(text)
        val out = ByteArrayOutputStream()
        Protocol.writeCallbackHello(out, m["id"] as String, m["token"] as String, crypto = true, links = true)
        val bytes = out.toByteArray()
        // This node advertises links:2 (§8.5); vectors generated before channels still say 1.
        val want = text.replace(""""links":${m["links"]}""", """"links":${LinkRules.LINKS_VERSION}""")
        assertEquals(want, String(bytes, 9, bytes.size - 9, Charsets.UTF_8))
        val hello = Protocol.readCallbackHello(ByteArrayInputStream(bytes))
        assertEquals(LinkRules.LINKS_VERSION, hello.links)
        assertEquals(1, hello.crypto)
    }

    @Test
    fun validOffersVector() {
        val list = lv()["valid_offers"] as List<Any?>
        assertTrue(list.isNotEmpty())
        for (item in list) {
            val text = item as? String ?: Json.encode(item)
            val m = Json.decodeObject(text)
            assertNull(LinkRules.checkJson(m), text)
            // Re-serializes to the same bytes (field order is part of the vectors).
            val offer = Offer.from(m)
            assertEquals(text, Json.encode(offer.toMap()), text)
            // Never valid in a plaintext (v0) session.
            if (offer.link != null || offer.message != null) assertEquals("invalid_offer", LinkRules.checkJson(m, encrypted = false), text)
        }
    }

    /** Spec §8.5: `channel_valid_offers` parse, check and re-serialize byte-exact. */
    @Test
    fun channelValidOffersVector() {
        val list = lv()["channel_valid_offers"] as? List<Any?>
        assumeTrue("docs/test-vectors.json has no `links.channel_valid_offers` yet", list != null)
        assertTrue(list!!.isNotEmpty())
        for (item in list) {
            val text = item as? String ?: Json.encode(item)
            val m = Json.decodeObject(text)
            assertNull(LinkRules.checkJson(m), text)
            val offer = Offer.from(m)
            assertEquals(text, Json.encode(offer.toMap()), text)
            if (m["channel"] != null) assertEquals(m["channel"], offer.channel, text)
        }
    }

    @Test
    fun channelInvalidOffersVector() {
        val list = lv()["channel_invalid_offers"] as? List<Map<String, Any?>>
        assumeTrue("docs/test-vectors.json has no `links.channel_invalid_offers` yet", list != null)
        assertTrue(list!!.isNotEmpty())
        for (case in list) {
            val raw = case["json"]
            val text = raw as? String ?: Json.encode(raw)
            val m = Json.decodeObject(text)
            assertEquals(case["reason"] as? String ?: "invalid_offer", LinkRules.checkJson(m), text)
        }
    }

    @Test
    fun lenientOffersVector() {
        val list = lv()["lenient_offers"] as? List<Map<String, Any?>> ?: return
        assertTrue(list.isNotEmpty())
        for (case in list) {
            val text = case["json"] as String
            val m = Json.decodeObject(text)
            assertNull(LinkRules.checkJson(m), text)
            assertEquals(case["message_kind"] as String?, Offer.from(m).message?.kind, text)
        }
    }

    @Test
    fun invalidInV0Vector() {
        val list = lv()["invalid_in_v0"] as? List<Any?> ?: return
        assertTrue(list.isNotEmpty())
        for (item in list) {
            val m = Json.decodeObject(item as String)
            assertNull(LinkRules.checkJson(m, encrypted = true), item)
            assertEquals("invalid_offer", LinkRules.checkJson(m, encrypted = false), item)
        }
    }

    @Test
    fun invalidOffersVector() {
        val list = lv()["invalid_offers"] as List<Map<String, Any?>>
        assertTrue(list.isNotEmpty())
        for (case in list) {
            val raw = case["json"]
            val text = raw as? String ?: Json.encode(raw)
            val encrypted = case["encrypted"] != false && case["session"] != "v0"
            val m = try {
                Json.decodeObject(text)
            } catch (e: JsonException) {
                continue // not even JSON: closes the connection
            }
            assertEquals(case["reason"] as? String ?: "invalid_offer", LinkRules.checkJson(m, encrypted), text)
        }
    }

    @Test
    fun callbackJsonVector() {
        val text = lv()["callback_json"] as String
        val msg = DiscoveryMessage.decode(text.toByteArray())
        assertNotNull(msg)
        assertEquals(DiscoveryMessage.CALLBACK, msg.type)
        assertEquals(LinkRules.LINKS_VERSION, msg.links)
        assertEquals(1, msg.crypto)
        assertEquals(text, String(msg.encode()))
    }

    /** Spec §8.3 decision table, shared with Rust (`links::judge`) and Python (`judge`). */
    @Test
    fun receiverCasesVector() {
        val cases = lv()["receiver_cases"] as List<Map<String, Any?>>
        assertTrue(cases.size >= 30)
        fun hex(s: String) = ByteArray(s.length / 2) { s.substring(2 * it, 2 * it + 2).toInt(16).toByte() }
        for (case in cases) {
            val name = case["name"] as String
            val table = (case["link_table"] as List<Map<String, Any?>>?)?.let { entries ->
                Links().also { t ->
                    for (e in entries) {
                        // `dir` (files) and the optional `msg` (§8.6, absent = `dir`), this receiver's view.
                        val files = LinkDir.fromWire((e["files"] ?: e["dir"]) as String)!!
                        val msg = (e["msg"] as String?)?.let { LinkDir.fromWire(it)!! } ?: files
                        val link = Link(
                            e["id"] as String, e["peer_id"] as String, "P", Crypto.fingerprint(hex(e["peer_key"] as String)),
                            files, LinkAi.fromWire(e["ai"] as String)!!, false, HandshakeGuard.nowMs(), msg,
                        )
                        assertTrue(t.add(link), name)
                    }
                }
            }
            val trust = when (case["session_trust"]) {
                "new" -> TrustState.NEW
                "known" -> TrustState.KNOWN
                "verified" -> TrustState.VERIFIED
                "key_changed" -> TrustState.KEY_CHANGED
                else -> error("$name: trust ${case["session_trust"]}")
            }
            val peer = PeerKey(case["session_id"] as String, "P", "linux", Crypto.fingerprint(hex(case["session_key"] as String)))
            val got = try {
                LinkRules.judge(Offer.from(Json.decodeObject(case["offer_json"] as String)), peer, trust, table).summary
            } catch (e: ProtocolException) {
                "invalid_offer"
            }
            assertEquals(case["expect"], got, name)
        }
    }

    @Test
    fun loneSurrogatesAreInvalid() {
        val s = """"sender":{"id":"a","name":"A","platform":"linux"},"files":[]"""
        for (text in listOf("\\ud800", "\\udc00", "a\\ud83d", "\\udc00\\ud800")) {
            assertEquals("invalid_offer", LinkRules.checkJson(Json.decodeObject("""{$s,"message":{"kind":"text","text":"$text"}}""")), text)
        }
        assertNull(LinkRules.checkJson(Json.decodeObject("""{$s,"message":{"kind":"text","text":"\ud83d\udc30"}}""")), "a pair is fine")
    }

    @Test
    fun lenientLinksVector() {
        val list = lv()["lenient_links"] as List<Map<String, Any?>>
        for (case in list) {
            val want = ((case["links"] ?: case["expected"]) as Long?)?.toInt()
            val text = """{"hoppy":0,"type":"announce","id":"x","name":"n","platform":"linux","port":1,"crypto":1,"links":${Json.encode(case["value"])}}"""
            val msg = DiscoveryMessage.decode(text.toByteArray())
            assertNotNull(msg, text)
            assertEquals(want, msg.links, text)
            assertEquals(want, LinkRules.lenient(case["value"]), text)
        }
    }

    private fun viewOf(s: String): LinkDir = LinkDir.fromWire(s) ?: when (s.lowercase().replace('-', '_')) {
        "receive", "receive_only", "recv_only", "only_receive" -> LinkDir.RECV
        "send_only", "only_send" -> LinkDir.SEND
        else -> error("unknown direction '$s' in dir_views")
    }

    @Test
    fun dirViewsVector() {
        val raw = lv()["dir_views"]
        val pairs: List<Pair<String, String>> = when (raw) {
            is Map<*, *> -> raw.entries.map { it.key as String to it.value as String }
            is List<*> -> raw.map { e ->
                when (e) {
                    is List<*> -> e[0] as String to e[1] as String
                    is Map<*, *> -> {
                        val opener = (e["opener"] ?: e["dir"] ?: e["from"] ?: e["wire"]) as String
                        val view = (e["receiver"] ?: e["view"] ?: e["to"] ?: e["receiver_view"]) as String
                        opener to view
                    }
                    else -> error("bad dir_views entry $e")
                }
            }
            else -> error("bad dir_views")
        }
        assertTrue(pairs.size >= 3)
        for ((opener, view) in pairs) assertEquals(viewOf(view), LinkDir.fromWire(opener)!!.flipped(), "$opener → $view")
    }

    // ------------------------------------------------------------------ wire shapes

    @Test
    fun offerFieldsRoundTripAndValidity() {
        val me = DeviceInfo("a", "A", "linux")
        val id = LinkRules.newId()
        assertTrue(LinkRules.isValidId(id))
        val open = Offer(me, emptyList(), LinkField(LinkOp.OPEN, id, LinkDir.BOTH, LinkAi.ASK))
        assertEquals(
            """{"sender":{"id":"a","name":"A","platform":"linux"},"files":[],"link":{"op":"open","id":"$id","dir":"both","ai":"ask"}}""",
            Json.encode(open.toMap()),
        )
        assertEquals(open, Offer.from(Json.decodeObject(Json.encode(open.toMap()))))
        assertNull(LinkRules.check(open, true))
        assertEquals("invalid_offer", LinkRules.check(open, false))

        fun reason(json: String) = LinkRules.checkJson(Json.decodeObject(json))
        val s = """"sender":{"id":"a","name":"A","platform":"linux"}"""
        val f = """"files":[{"name":"x.txt","size":1}]"""
        assertNull(reason("""{$s,"files":[],"link":{"op":"close","id":"$id"}}"""))
        assertNull(reason("""{$s,$f,"link":{"op":"use","id":"$id"}}"""))
        assertNull(reason("""{$s,"files":[],"link":{"op":"use","id":"$id"},"message":{"kind":"prompt","text":"hi"}}"""))
        assertNull(reason("""{$s,"files":[],"message":{"kind":"text","text":"hi"}}"""))
        assertNull(reason("""{$s,"files":[],"message":{"kind":"other","text":"hi"}}"""), "unknown kind reads as text")
        assertEquals(Message.TEXT, Offer.from(Json.decodeObject("""{$s,"files":[],"message":{"kind":"x","text":"hi"}}""")).message!!.kind)
        for (bad in listOf(
            """{$s,"files":[]}""",
            """{$s,$f,"link":{"op":"open","id":"$id","dir":"both","ai":"ask"}}""",
            """{$s,"files":[],"link":{"op":"open","id":"$id","dir":"both","ai":"ask"},"message":{"kind":"text","text":"x"}}""",
            """{$s,"files":[],"link":{"op":"open","id":"$id","dir":"sideways","ai":"ask"}}""",
            """{$s,"files":[],"link":{"op":"open","id":"$id","dir":"both","ai":"maybe"}}""",
            """{$s,"files":[],"link":{"op":"open","id":"$id"}}""",
            """{$s,"files":[],"link":{"op":"close","id":"$id","dir":"both"}}""",
            """{$s,$f,"link":{"op":"use","id":"$id","ai":"auto"}}""",
            """{$s,"files":[],"link":{"op":"use","id":"$id"}}""",
            """{$s,"files":[],"link":{"op":"jump","id":"$id"}}""",
            """{$s,"files":[],"link":{"op":"close","id":"${id.uppercase()}"}}""",
            """{$s,"files":[],"link":{"op":"close","id":"abc"}}""",
            """{$s,"files":[],"link":"open"}""",
            """{$s,$f,"message":{"kind":"text","text":"x"}}""",
            """{$s,"files":[],"message":{"kind":"text","text":""}}""",
            """{$s,"files":[],"message":{"kind":"text"}}""",
            """{$s,"files":[],"message":{"kind":"text","text":"${"x".repeat(LinkRules.MAX_TEXT_BYTES + 1)}"}}""",
        )) {
            assertEquals("invalid_offer", reason(bad), bad.take(160))
        }
        assertNull(reason("""{$s,"files":[],"message":{"kind":"text","text":"${"é".repeat(LinkRules.MAX_TEXT_BYTES / 2)}"}}"""))
        assertEquals("invalid_offer", reason("""{$s,"files":[],"message":{"kind":"text","text":"${"é".repeat(LinkRules.MAX_TEXT_BYTES / 2)}x"}}"""))
    }

    @Test
    fun discoveryAdvertisesLinksLeniently() {
        val me = DeviceInfo("x", "n", "linux")
        val msg = DiscoveryMessage(DiscoveryMessage.ANNOUNCE, me, 1, crypto = 1, links = 1)
        assertEquals("""{"hoppy":0,"type":"announce","id":"x","name":"n","platform":"linux","port":1,"crypto":1,"links":1}""", String(msg.encode()))
        val base = """{"hoppy":0,"type":"announce","id":"x","name":"n","platform":"linux","port":1,"crypto":1,"""
        for ((raw, want) in listOf(
            "\"links\":\"1\"" to null, "\"links\":-1" to null, "\"links\":1.5" to null, "\"links\":true" to null,
            "\"links\":null" to null, "\"links\":300" to 255, "\"links\":0" to 0, "\"links\":2" to 2,
        )) {
            assertEquals(want, DiscoveryMessage.decode("$base$raw}".toByteArray())!!.links, raw)
        }
        val out = ByteArrayOutputStream()
        Protocol.writeCallbackHello(out, "id", "00112233445566778899aabbccddeeff", crypto = true, links = true)
        assertEquals(2, Protocol.readCallbackHello(ByteArrayInputStream(out.toByteArray())).links)
        // A links:1 peer (no channels) still takes links, messages and channels (spec §8.5).
        assertTrue(LinkRules.supported(peerAt(1, links = 1)))
        assertFalse(LinkRules.supported(peerAt(1, links = 0)))
    }

    @Test
    fun channelFieldShapeAndOrder() {
        val s = """"sender":{"id":"a","name":"A","platform":"linux"}"""
        val f = """"files":[{"name":"x.txt","size":1}]"""
        val id = LinkRules.newId()
        fun reason(json: String) = LinkRules.checkJson(Json.decodeObject(json))
        val msg = Offer(DeviceInfo("a", "A", "linux"), emptyList(), LinkField(LinkOp.USE, id), Message(Message.PROMPT, "hi"), "hoppy-website")
        assertEquals(
            """{$s,"files":[],"link":{"op":"use","id":"$id"},"channel":"hoppy-website","message":{"kind":"prompt","text":"hi"}}""",
            Json.encode(msg.toMap()),
        )
        assertEquals(msg, Offer.from(Json.decodeObject(Json.encode(msg.toMap()))))
        for (ok in listOf(
            """{$s,"files":[],"channel":"a","message":{"kind":"text","text":"hi"}}""",
            """{$s,$f,"channel":"A.b_c-9"}""",
            """{$s,$f,"link":{"op":"use","id":"$id"},"channel":"${"x".repeat(64)}"}""",
            """{$s,$f,"channel":null}""",
        )) assertNull(reason(ok), ok)
        assertNull(Offer.from(Json.decodeObject("""{$s,$f,"channel":null}""")).channel, "null = absent")
        for (bad in listOf(
            """{$s,$f,"channel":""}""",
            """{$s,$f,"channel":"${"x".repeat(65)}"}""",
            """{$s,$f,"channel":"a b"}""",
            """{$s,$f,"channel":"a/b"}""",
            """{$s,$f,"channel":"è"}""",
            """{$s,$f,"channel":1}""",
            """{$s,$f,"channel":["a"]}""",
            """{$s,"files":[],"channel":"a"}""",
            """{$s,"files":[],"link":{"op":"open","id":"$id","dir":"both","ai":"ask"},"channel":"a"}""",
            """{$s,"files":[],"link":{"op":"close","id":"$id"},"channel":"a"}""",
        )) assertEquals("invalid_offer", reason(bad), bad)
        // Never in a plaintext (v0) session.
        assertEquals("invalid_offer", LinkRules.checkJson(Json.decodeObject("""{$s,$f,"channel":"a"}"""), encrypted = false))
    }

    // ------------------------------------------------------------------ table and inbox

    private class Clock(var now: Long = 1_000_000L)

    private fun key(id: String, fp: String = "fp-$id") = PeerKey(id, "name-$id", "linux", fp)

    @Test
    fun tableLimitsReplaceAndKeys() {
        val clock = Clock()
        val links = Links { clock.now }
        repeat(LinkRules.MAX_LINKS) { assertTrue(links.add(links.newLink(key("p$it"), LinkDir.BOTH, LinkAi.OFF, false))) }
        assertFalse(links.canAdd("p-new"))
        assertFalse(links.add(links.newLink(key("p-new"), LinkDir.BOTH, LinkAi.OFF, false)), "at the limit")
        // One per peer: a new one replaces the older link with the same device.
        assertTrue(links.canAdd("p0"))
        val again = links.newLink(key("p0"), LinkDir.RECV, LinkAi.AUTO, false)
        assertTrue(links.add(again))
        assertEquals(LinkRules.MAX_LINKS, links.list().size)
        assertEquals(again, links.forPeer("p0"))
        assertNull(links.outgoing("p0"), "RECV: this device does not send")
        // close needs the same key; it is idempotent.
        assertFalse(links.close(again.id, "other"))
        assertTrue(links.close(again.id, again.peerFingerprint))
        assertFalse(links.close(again.id, again.peerFingerprint))
        // `use` must match id, peer and key.
        val l1 = links.forPeer("p1")!!
        assertNotNull(links.find(l1.id, "p1", "fp-p1"))
        assertNull(links.find(l1.id, "p2", "fp-p1"))
        assertNull(links.find(l1.id, "p1", "fp-other"))
        // An id held by another device is never replaced (busy).
        assertFalse(links.canAdd("p9", l1.id))
        assertFalse(links.add(links.newLink(key("p9"), LinkDir.BOTH, LinkAi.OFF, false, id = l1.id)))
        assertEquals("p1", links.get(l1.id)!!.peerId)
        assertTrue(links.canAdd("p1", l1.id), "the same device may reopen it")
        // bye
        links.peerGone("p2")
        assertNull(links.forPeer("p2"))
    }

    @Test
    fun idleLinksEndAfter60s() {
        val clock = Clock()
        val links = Links { clock.now }
        var changes = 0
        links.addListener { changes++ }
        links.add(links.newLink(key("a"), LinkDir.BOTH, LinkAi.ASK, true))
        links.add(links.newLink(key("b"), LinkDir.SEND, LinkAi.OFF, true))
        clock.now += 50_000
        links.seen("a")
        clock.now += 20_000 // b: 70 s silent, a: 20 s
        assertEquals(listOf("a"), links.list().map { it.peerId })
        clock.now += LinkRules.IDLE_MS
        links.expire()
        assertTrue(links.list().isEmpty())
        assertEquals(4, changes)
    }

    @Test
    fun inboxDropsOldestFirst() {
        val inbox = Inbox()
        val dev = DeviceInfo("p", "P", "linux")
        repeat(LinkRules.INBOX_MAX_MESSAGES + 5) { inbox.add(dev, Message(Message.TEXT, "m$it"), null) }
        val list = inbox.messages()
        assertEquals(LinkRules.INBOX_MAX_MESSAGES, list.size)
        assertEquals("m5", list.first().text)
        inbox.clear()
        val big = "x".repeat(LinkRules.MAX_TEXT_BYTES)
        repeat(70) { inbox.add(dev, Message(Message.PROMPT, big), "id") }
        assertTrue(inbox.totalBytes() <= LinkRules.INBOX_MAX_BYTES)
        assertEquals((LinkRules.INBOX_MAX_BYTES / LinkRules.MAX_TEXT_BYTES).toInt(), inbox.messages().size)
    }

    @Test
    fun inboxTakeIsPerChannelAndConsumes() {
        val inbox = Inbox()
        val dev = DeviceInfo("p", "P", "linux")
        var changes = 0
        inbox.addListener { changes++ }
        inbox.add(dev, Message(Message.TEXT, "default 1"), null)
        inbox.add(dev, Message(Message.PROMPT, "web 1"), "id", "web")
        inbox.add(dev, Message(Message.TEXT, "app 1"), null, "app")
        inbox.addFiles("p", "P", listOf("a.txt", "b.png"), "id", "web")
        inbox.add(dev, Message(Message.TEXT, "default 2"), null, null)
        assertEquals(5, inbox.messages().size, "the app's list sees everything")
        val before = inbox.totalBytes()

        val web = inbox.take("web")
        assertEquals(listOf("web 1", "a.txt\nb.png"), web.map { it.text })
        assertEquals(listOf(Message.PROMPT, InboxMessage.FILES), web.map { it.kind })
        assertEquals(listOf("a.txt", "b.png"), web[1].files)
        assertTrue(web[1].isFiles)
        assertTrue(inbox.take("web").isEmpty(), "a message read from a channel is not given again")
        assertEquals(before - web.sumOf { it.bytes.toLong() }, inbox.totalBytes())

        assertEquals(listOf("default 1", "default 2"), inbox.take().map { it.text })
        assertEquals(listOf("app 1"), inbox.messages().map { it.text })
        assertEquals("app", inbox.messages().single().channel)
        assertTrue(inbox.take("").isEmpty())
        assertEquals(listOf("app 1"), inbox.take("app").map { it.text })
        assertEquals(0L, inbox.totalBytes())
        assertEquals(5 + 3, changes, "one change per add and per non-empty take")
    }

    // ------------------------------------------------------------------ sessions over TCP

    private val me = DeviceInfo("tx-id", "Phone", "android")
    private val rxDev = DeviceInfo("rx-id", "PC", "linux")

    private class Rec(
        @Volatile var acceptLinks: Boolean = true,
        @Volatile var acceptMessages: Boolean = true,
        @Volatile var acceptFiles: Boolean = false,
    ) : ReceiveHandler {
        val asked = java.util.concurrent.CopyOnWriteArrayList<String>()
        val messages = java.util.concurrent.CopyOnWriteArrayList<InboxMessage>()
        @Volatile var linkDir: LinkDir? = null
        @Volatile var linkMsg: LinkDir? = null
        @Volatile var finished = 0
        override fun decide(offer: Offer, from: InetAddress, session: SessionInfo): Boolean {
            asked += "files"
            return acceptFiles
        }
        override fun decideLink(offer: Offer, from: InetAddress, session: SessionInfo, dir: LinkDir, msg: LinkDir, ai: LinkAi): Boolean {
            asked += "link"
            linkDir = dir
            linkMsg = msg
            return acceptLinks
        }
        override fun decideMessage(offer: Offer, from: InetAddress, session: SessionInfo, message: Message, link: Link?): Boolean {
            asked += "message"
            return acceptMessages
        }
        override fun onMessage(from: InetAddress, message: InboxMessage) { messages += message }
        override fun onFinished(from: InetAddress, offer: Offer, saved: List<String>, error: String?) { finished++ }
    }

    private fun server(rx: Local, handler: ReceiveHandler, dir: File = Files.createTempDirectory("dst").toFile()): Int {
        val ss = ServerSocket(0, 50, InetAddress.getLoopbackAddress())
        thread(isDaemon = true) {
            while (true) {
                val c = runCatching { ss.accept() }.getOrNull() ?: break
                thread(isDaemon = true) { TransferServer.handle(c, DirectorySink(dir), handler, rx) }
            }
        }
        return ss.localPort
    }

    private fun peerAt(port: Int, links: Int? = 1, crypto: Int? = 1, id: String = rxDev.id) =
        Peer(DeviceInfo(id, rxDev.name, rxDev.platform), InetAddress.getLoopbackAddress(), port, crypto, links)

    private fun file(text: String = "hello"): FileSource {
        val f = File(Files.createTempDirectory("src").toFile(), "a.txt")
        f.writeText(text)
        return FileSource(f)
    }

    /** Spec §8.5 end to end: messages and files filed per channel; channels never mix. */
    @Test
    fun channelsOverSessions() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec(acceptFiles = true)
        val dir = Files.createTempDirectory("dst").toFile()
        val peer = peerAt(server(rx, rec, dir))
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.AUTO, null))
        val link = tx.links!!.forPeer(rxDev.id)!!

        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.PROMPT, "to a"), null, link = link, channel = "a"))
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.PROMPT, "to b"), null, link = link, channel = "b"))
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "plain"), null))
        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file("x")), null, link = link, channel = "b"))
        // A files offer without a channel adds no inbox entry.
        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file("y")), null, link = link))
        // With a channel but without a link: asked like plain files, then filed under the channel.
        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file("z")), null, channel = "a"))

        val inbox = rx.links!!.inbox
        // Files entries are filed after the Result frame (spec §8.5): the sender may return first.
        val until = System.currentTimeMillis() + 5_000
        while (inbox.messages().size < 5 && System.currentTimeMillis() < until) Thread.sleep(10)
        assertEquals(5, inbox.messages().size)
        val b = inbox.take("b")
        assertEquals(listOf("to b", InboxMessage.FILES), b.map { if (it.isFiles) it.kind else it.text })
        assertEquals(listOf("a.txt"), b[1].files, "the published name")
        assertEquals(link.id, b[1].linkId)
        val a = inbox.take("a")
        assertEquals(listOf("to a", InboxMessage.FILES), a.map { if (it.isFiles) it.kind else it.text })
        assertEquals(listOf("a (2).txt"), a[1].files, "the published name, not the offered one")
        assertEquals("z", File(dir, "a (2).txt").readText())
        assertNull(a[1].linkId)
        assertEquals(listOf("plain"), inbox.take().map { it.text })
        assertTrue(inbox.messages().isEmpty())

        assertFailsWith<IllegalArgumentException> {
            TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "x"), null, link = link, channel = "bad channel")
        }
        // A channel needs a peer that takes links.
        assertFailsWith<LinksUnsupportedException> { TransferClient.sendToPeer(peerAt(peer.port, links = null), tx, listOf(file()), null, channel = "a") }
    }

    @Test
    fun openUseMessageClose() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec()
        val dir = Files.createTempDirectory("dst").toFile()
        val port = server(rx, rec, dir)
        val peer = peerAt(port)

        // open: asked, directions from each side's view.
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.SEND, LinkAi.AUTO, null))
        assertEquals(listOf("link"), rec.asked.toList())
        assertEquals(LinkDir.RECV, rec.linkDir)
        val mine = tx.links!!.forPeer(rxDev.id)!!
        val theirs = rx.links!!.forPeer(me.id)!!
        assertEquals(mine.id, theirs.id)
        assertEquals(LinkDir.SEND, mine.filesDir)
        assertEquals(LinkDir.RECV, theirs.filesDir)
        assertEquals(LinkDir.SEND, mine.msgDir, "absent msg = dir")
        assertEquals(LinkDir.RECV, theirs.msgDir)
        assertTrue(mine.openedHere)
        assertFalse(theirs.openedHere)
        assertEquals(rx.fingerprint, mine.peerFingerprint)
        assertEquals(tx.fingerprint, theirs.peerFingerprint)
        assertEquals(TrustState.KNOWN, rx.trust.state(me.id, tx.fingerprint), "a person accepted: key remembered")

        // Files on the link: not asked.
        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file("linked")), null, link = mine))
        assertEquals(listOf("link"), rec.asked.toList())
        assertEquals("linked", File(dir, "a.txt").readText())

        // Message with ai=auto: delivered without asking.
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.PROMPT, "ciao"), null, link = mine))
        assertEquals(listOf("link"), rec.asked.toList())
        assertEquals("ciao", rx.links!!.inbox.messages().single().text)
        assertEquals(mine.id, rec.messages.single().linkId)
        assertEquals(Message.PROMPT, rec.messages.single().kind)

        // Message without a link: asked.
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "hey"), null))
        assertEquals(listOf("link", "message"), rec.asked.toList())
        assertNull(rx.links!!.inbox.messages().last().linkId)

        // The receiver may not send back on a send-only link: link_direction, not asked.
        val back = Peer(me, InetAddress.getLoopbackAddress(), server(tx, Rec()), 1, 1)
        assertEquals(SendOutcome.Declined("link_direction"), TransferClient.sendToPeer(back, rx, listOf(file()), null, link = theirs))
        assertNotNull(rx.links!!.forPeer(me.id), "link_direction keeps the link")

        // close: no question, idempotent.
        assertTrue(TransferClient.closeLink(peer, tx, mine, null))
        assertNull(tx.links!!.forPeer(rxDev.id))
        assertNull(rx.links!!.forPeer(me.id))
        assertTrue(TransferClient.closeLink(peer, tx, mine, null))
        assertEquals(listOf("link", "message"), rec.asked.toList())

        // A closed link is unknown: the sender forgets it.
        tx.links!!.add(mine)
        assertEquals(SendOutcome.Declined("link_unknown"), TransferClient.sendToPeer(peer, tx, listOf(file()), null, link = mine))
        assertNull(tx.links!!.forPeer(rxDev.id))
    }

    @Test
    fun aiModesAndDeclines() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec(acceptLinks = false)
        val peer = peerAt(server(rx, rec))
        assertEquals(SendOutcome.Declined("declined"), TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.ASK, null))
        assertTrue(tx.links!!.list().isEmpty())
        assertTrue(rx.links!!.list().isEmpty())

        rec.acceptLinks = true
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.ASK, null))
        val ask = tx.links!!.forPeer(rxDev.id)!!
        rec.asked.clear()
        rec.acceptMessages = false
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "no"), null, link = ask))
        assertEquals(listOf("message"), rec.asked.toList())
        rec.acceptMessages = true
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "yes"), null, link = ask))
        assertEquals(listOf("yes"), rx.links!!.inbox.messages().map { it.text })

        // A new open from the same device replaces its link; ai=off refuses messages unasked.
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.OFF, null))
        assertEquals(1, rx.links!!.list().size)
        val off = tx.links!!.forPeer(rxDev.id)!!
        rec.asked.clear()
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "x"), null, link = off))
        assertTrue(rec.asked.isEmpty())
        // Files both ways work on a `both` link.
        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file()), null, link = off))
    }

    @Test
    fun linkIsBoundToTheKeyAndTheLimit() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec()
        val peer = peerAt(server(rx, rec))
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.AUTO, null))
        val link = tx.links!!.forPeer(rxDev.id)!!
        // Same id, another key ("reinstalled" sender with a copied link id): link_unknown.
        val impostor = Local.ephemeral(me, Links())
        impostor.links!!.add(link)
        val out = runCatching { TransferClient.sendToPeer(peer, impostor, listOf(file()), null, link = link) }
        // The impostor's session reaches the real receiver (key check on the sender passes),
        // but the receiver remembers another key for "tx-id": declined (KeyChanged, spec §7.5).
        assertEquals(SendOutcome.Declined("declined"), out.getOrNull())
        // Another key never ends the link (spec §8.4): only its real peer, bye, silence, the user.
        assertNotNull(rx.links!!.forPeer(me.id))
        // Even without a remembered key, the link's key refuses plain files from that id, unasked.
        rx.trust.forget(me.id)
        rec.asked.clear()
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendToPeer(peer, impostor, listOf(file()), null))
        assertTrue(rec.asked.isEmpty())
        assertNotNull(rx.links!!.forPeer(me.id))
        // Sender side: another device answering as "rx-id" with another key gets nothing; the link stays.
        val fake = Local.ephemeral(rxDev, Links())
        val fakePeer = peerAt(server(fake, Rec(acceptFiles = true)))
        assertFailsWith<KeyChangedException> { TransferClient.sendToPeer(fakePeer, tx, listOf(file()), null) }
        assertFailsWith<KeyChangedException> { TransferClient.sendMessage(fakePeer, tx, Message(Message.TEXT, "x"), null, link = link) }
        assertNotNull(tx.links!!.forPeer(rxDev.id))

        // At the limit the receiver answers busy without asking.
        val full = Local.ephemeral(rxDev, Links())
        repeat(LinkRules.MAX_LINKS) { full.links!!.add(full.links!!.newLink(key("p$it"), LinkDir.BOTH, LinkAi.OFF, false)) }
        val rec2 = Rec()
        val other = Local.ephemeral(DeviceInfo("other", "Other", "linux"), Links())
        assertEquals(SendOutcome.Declined("busy"), TransferClient.openLink(peerAt(server(full, rec2)), other, LinkDir.BOTH, LinkAi.OFF, null))
        assertTrue(rec2.asked.isEmpty())
    }

    @Test
    fun useFromAnotherDeviceIsUnknown() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec()
        val peer = peerAt(server(rx, rec))
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.AUTO, null))
        val link = tx.links!!.forPeer(rxDev.id)!!
        // Another device (other id, other key) guessing the link id.
        val other = Local.ephemeral(DeviceInfo("other", "Other", "linux"), Links())
        other.links!!.add(link.copy(peerFingerprint = rx.fingerprint))
        assertEquals(SendOutcome.Declined("link_unknown"), TransferClient.sendToPeer(peer, other, listOf(file()), null, link = link.copy(peerFingerprint = rx.fingerprint)))
        // A close from it does not remove the real link either.
        TransferClient.closeLink(peer, other, link, null)
        assertNotNull(rx.links!!.forPeer(me.id))
        assertTrue(rec.asked == listOf("link"))
    }

    /** Spec §8.6 end to end: files only opener → peer, messages both ways; then messages only. */
    @Test
    fun separateDirectionsOverSessions() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec()
        val peer = peerAt(server(rx, rec), links = 2)
        // Receiver's own sends are refused by the opener's side: open the other way round too.
        val back = Rec()
        val txPort = server(tx, back)
        val toTx = Peer(DeviceInfo(me.id, me.name, me.platform), InetAddress.getLoopbackAddress(), txPort, 1, 2)

        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.SEND, LinkAi.AUTO, null, msg = LinkDir.BOTH))
        assertEquals(LinkDir.RECV, rec.linkDir)
        assertEquals(LinkDir.BOTH, rec.linkMsg)
        val mine = tx.links!!.forPeer(rxDev.id)!!
        val theirs = rx.links!!.forPeer(me.id)!!
        assertEquals(LinkDir.SEND to LinkDir.BOTH, mine.filesDir to mine.msgDir)
        assertEquals(LinkDir.RECV to LinkDir.BOTH, theirs.filesDir to theirs.msgDir)
        assertEquals(mine, tx.links!!.outgoing(rxDev.id))
        assertEquals(mine, tx.links!!.outgoingMessages(rxDev.id))
        assertNull(rx.links!!.outgoing(me.id), "the receiver may not send files")
        assertEquals(theirs, rx.links!!.outgoingMessages(me.id))

        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file()), null, link = mine))
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.PROMPT, "hi"), null, link = mine))
        // The other way: messages pass, files are outside the files direction.
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(toTx, rx, Message(Message.PROMPT, "back"), null, link = theirs))
        assertEquals(SendOutcome.Declined("link_direction"), TransferClient.sendToPeer(toTx, rx, listOf(file()), null, link = theirs))
        assertEquals(listOf("back"), tx.links!!.inbox.messages().map { it.text })

        // Messages only (dir none): files on it are refused.
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.NONE, LinkAi.AUTO, null, msg = LinkDir.SEND))
        val msgOnly = tx.links!!.forPeer(rxDev.id)!!
        assertEquals(LinkDir.NONE to LinkDir.SEND, msgOnly.filesDir to msgOnly.msgDir)
        assertEquals(LinkDir.NONE to LinkDir.RECV, rec.linkDir to rec.linkMsg)
        assertNull(tx.links!!.outgoing(rxDev.id))
        assertEquals(SendOutcome.Declined("link_direction"), TransferClient.sendToPeer(peer, tx, listOf(file()), null, link = msgOnly))
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "only"), null, link = msgOnly))

        // Files only (msg none): messages are refused.
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.ASK, null, msg = LinkDir.NONE))
        val filesOnly = tx.links!!.forPeer(rxDev.id)!!
        assertEquals(SendOutcome.Declined("link_direction"), TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "no"), null, link = filesOnly))
        assertEquals(SendOutcome.Delivered, TransferClient.sendToPeer(peer, tx, listOf(file()), null, link = filesOnly))

        // A link allowing nothing is never sent.
        assertFailsWith<IllegalArgumentException> { TransferClient.openLink(peer, tx, LinkDir.NONE, LinkAi.ASK, null, msg = LinkDir.NONE) }
        assertFailsWith<IllegalArgumentException> { TransferClient.openLink(peer, tx, LinkDir.NONE, LinkAi.OFF, null, msg = LinkDir.BOTH) }
    }

    /** Spec §8.6: toward a `links:1` peer only one `dir` goes on the wire. */
    @Test
    fun openFieldForOlderPeers() {
        val id = LinkRules.newId()
        val v1 = peerAt(1, links = 1)
        val v2 = peerAt(1, links = 2)
        fun wire(p: Peer, dir: LinkDir, ai: LinkAi, msg: LinkDir?) = Json.encode(TransferClient.openField(p, id, dir, ai, msg).toMap())
        assertEquals("""{"op":"open","id":"$id","dir":"send","ai":"ask"}""", wire(v1, LinkDir.SEND, LinkAi.ASK, null))
        assertEquals("""{"op":"open","id":"$id","dir":"send","ai":"ask"}""", wire(v1, LinkDir.SEND, LinkAi.ASK, LinkDir.SEND))
        assertEquals("""{"op":"open","id":"$id","dir":"send","ai":"ask"}""", wire(v2, LinkDir.SEND, LinkAi.ASK, LinkDir.SEND), "msg = dir is omitted")
        assertEquals("""{"op":"open","id":"$id","dir":"send","ai":"ask","msg":"both"}""", wire(v2, LinkDir.SEND, LinkAi.ASK, LinkDir.BOTH))
        assertEquals("""{"op":"open","id":"$id","dir":"none","ai":"auto","msg":"recv"}""", wire(v2, LinkDir.NONE, LinkAi.AUTO, LinkDir.RECV))
        // ai off: no messages either way, so a links:1 peer gets the files direction alone.
        assertEquals("""{"op":"open","id":"$id","dir":"both","ai":"off"}""", wire(v1, LinkDir.BOTH, LinkAi.OFF, LinkDir.NONE))
        assertFailsWith<LinksUnsupportedException> { wire(v1, LinkDir.SEND, LinkAi.ASK, LinkDir.BOTH) }
        // Messages none with ai on: still "messages off", so ai off with the files direction (as Rust).
        assertEquals("""{"op":"open","id":"$id","dir":"both","ai":"off"}""", wire(v1, LinkDir.BOTH, LinkAi.AUTO, LinkDir.NONE))
        assertEquals("""{"op":"open","id":"$id","dir":"send","ai":"off"}""", wire(v1, LinkDir.SEND, LinkAi.ASK, LinkDir.NONE))
        assertFailsWith<IllegalArgumentException> { wire(v1, LinkDir.NONE, LinkAi.OFF, LinkDir.NONE) }
        assertFailsWith<LinksUnsupportedException> { wire(v1, LinkDir.NONE, LinkAi.ASK, LinkDir.BOTH) }
        assertFailsWith<IllegalArgumentException> { wire(v2, LinkDir.NONE, LinkAi.ASK, null) }
    }

    /** Spec §8.6 shape rules, independent of the vectors. */
    @Test
    fun separateDirectionsValidity() {
        val s = """"sender":{"id":"a","name":"A","platform":"linux"},"files":[]"""
        val id = "00112233445566778899aabbccddeeff"
        fun check(link: String) = LinkRules.checkJson(Json.decodeObject("""{$s,"link":{$link}}"""))
        assertNull(check(""""op":"open","id":"$id","dir":"none","ai":"ask","msg":"both""""))
        assertNull(check(""""op":"open","id":"$id","dir":"send","ai":"off","msg":"none""""))
        assertNull(check(""""op":"open","id":"$id","dir":"both","ai":"ask","msg":"none""""), "msg none with ai on: valid")
        assertNull(check(""""op":"open","id":"$id","dir":"both","ai":"ask","msg":null"""), "null = absent")
        for (bad in listOf(
            """"op":"open","id":"$id","dir":"none","ai":"ask"""",
            """"op":"open","id":"$id","dir":"none","ai":"ask","msg":"none"""",
            """"op":"open","id":"$id","dir":"none","ai":"off","msg":"both"""",
            """"op":"open","id":"$id","dir":"both","ai":"ask","msg":"sideways"""",
            """"op":"open","id":"$id","dir":"both","ai":"ask","msg":1""",
            """"op":"close","id":"$id","msg":"both"""",
        )) assertEquals("invalid_offer", check(bad), bad)
        val use = Json.decodeObject("""{$s,"link":{"op":"use","id":"$id","msg":"send"},"message":{"kind":"text","text":"x"}}""")
        assertEquals("invalid_offer", LinkRules.checkJson(use))
        assertEquals(LinkDir.NONE, LinkDir.NONE.flipped())
        assertFalse(LinkDir.NONE.allowsIn || LinkDir.NONE.allowsOut)
    }

    @Test
    fun senderNeedsCapabilityAndReceiverWithoutLinksRefuses() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev) // no §8
        val port = server(rx, Rec())
        assertFailsWith<LinksUnsupportedException> { TransferClient.openLink(peerAt(port, links = null), tx, LinkDir.BOTH, LinkAi.OFF, null) }
        assertFailsWith<LinksUnsupportedException> { TransferClient.openLink(peerAt(port, crypto = 0), tx, LinkDir.BOTH, LinkAi.OFF, null) }
        // A node without §8 declines (spec §8.3; it would not have advertised `links`).
        assertEquals(SendOutcome.Declined("declined"), TransferClient.openLink(peerAt(port), tx, LinkDir.BOTH, LinkAi.OFF, null))
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendMessage(peerAt(port), tx, Message(Message.TEXT, "hi"), null))
    }

    @Test
    fun plaintextSessionsNeverCarryLinks() {
        val rx = Local.ephemeral(rxDev, Links())
        val port = server(rx, Rec())
        Socket(InetAddress.getLoopbackAddress(), port).use { s ->
            Protocol.writeHello(s.getOutputStream())
            val offer = Offer(me, emptyList(), LinkField(LinkOp.OPEN, LinkRules.newId(), LinkDir.BOTH, LinkAi.AUTO))
            Protocol.writeJson(s.getOutputStream(), offer.toMap())
            assertEquals("invalid_offer", Protocol.readJson(s.getInputStream())["reason"])
        }
        Socket(InetAddress.getLoopbackAddress(), port).use { s ->
            Protocol.writeHello(s.getOutputStream())
            Protocol.writeJson(
                s.getOutputStream(),
                mapOf("sender" to me.toMap(), "files" to emptyList<Any>(), "link" to mapOf("op" to "nope", "id" to "x")),
            )
            assertEquals("invalid_offer", Protocol.readJson(s.getInputStream())["reason"])
        }
        assertTrue(rx.links!!.list().isEmpty())
    }

    @Test
    fun callbackDatagramsKeepLinksAlive() {
        val clock = Clock()
        val links = Links { clock.now }
        val node = DiscoveryNode(DeviceInfo("n1", "N1", "linux"), bindPort = 0, useMulticast = false)
        node.links = links
        node.start()
        try {
            links.add(links.newLink(key("peer"), LinkDir.BOTH, LinkAi.OFF, true))
            clock.now += 50_000
            val cb = DiscoveryMessage(
                DiscoveryMessage.CALLBACK, DeviceInfo("peer", "P", "linux"), 40_000,
                "00112233445566778899aabbccddeeff", "someone-else", crypto = 1, links = 1,
            ).encode()
            java.net.DatagramSocket().use { it.send(java.net.DatagramPacket(cb, cb.size, InetAddress.getLoopbackAddress(), node.localPort)) }
            Thread.sleep(500)
            clock.now += 20_000 // 70 s after the open, 20 s after the callback
            assertEquals(listOf("peer"), links.list().map { it.peerId })
        } finally {
            node.stop()
        }
    }

    @Test
    fun discoveryKeepsLinksAliveAndByeEndsThem() {
        val links = Links()
        val node = DiscoveryNode(DeviceInfo("n1", "N1", "linux"), bindPort = 0, useMulticast = false)
        node.links = links
        node.start()
        try {
            links.add(links.newLink(key("peer"), LinkDir.BOTH, LinkAi.OFF, true))
            val bye = DiscoveryMessage(DiscoveryMessage.BYE, DeviceInfo("peer", "P", "linux"), 1, crypto = 1, links = 1).encode()
            java.net.DatagramSocket().use { it.send(java.net.DatagramPacket(bye, bye.size, InetAddress.getLoopbackAddress(), node.localPort)) }
            val end = System.currentTimeMillis() + 2_000
            while (links.list().isNotEmpty() && System.currentTimeMillis() < end) Thread.sleep(10)
            assertTrue(links.list().isEmpty())
        } finally {
            node.stop()
        }
    }

    // ------------------------------------------------------------------ "don't ask again until Hoppy closes"

    @Test
    fun setAiAndMessageAllowlistInMemory() {
        val links = Links()
        var changes = 0
        links.addListener { changes++ }
        val l = links.newLink(key("peer"), LinkDir.BOTH, LinkAi.ASK, false)
        links.add(l)
        assertEquals(LinkAi.AUTO, links.setAi(l.id, LinkAi.AUTO)?.ai)
        assertEquals(LinkAi.AUTO, links.get(l.id)?.ai)
        assertEquals(l.copy(ai = LinkAi.AUTO), links.forPeer("peer"), "only ai changes")
        assertEquals(2, changes)
        assertEquals(LinkAi.AUTO, links.setAi(l.id, LinkAi.AUTO)?.ai)
        assertEquals(2, changes, "no change, no notification")
        assertNull(links.setAi("00112233445566778899aabbccddeeff", LinkAi.AUTO))

        val allow = links.messageAllow
        var allowChanges = 0
        allow.addListener { allowChanges++ }
        assertFalse(allow.allows("peer", "fp-peer"))
        allow.allow(key("peer"))
        assertTrue(allow.allows("peer", "fp-peer"))
        assertFalse(allow.allows("peer", "fp-other"), "another key never matches")
        assertFalse(allow.allows("other", "fp-peer"), "another id never matches")
        allow.allow(key("peer", "fp-new"))
        assertFalse(allow.allows("peer", "fp-peer"), "re-allowing replaces the key")
        assertEquals(listOf("peer"), allow.list().map { it.peerId })
        assertTrue(allow.revoke("peer"))
        assertFalse(allow.revoke("peer"))
        assertFalse(allow.allows("peer", "fp-new"))
        allow.allow(key("peer"))
        links.clear()
        assertTrue(allow.list().isEmpty(), "process exit forgets it")
        assertTrue(links.list().isEmpty())
        assertEquals(5, allowChanges)
    }

    @Test
    fun allowlistedMessagesSkipTheQuestionOnlyWithoutALinkAndSameKey() {
        val tx = Local.ephemeral(me, Links())
        val rx = Local.ephemeral(rxDev, Links())
        val rec = Rec()
        val peer = peerAt(server(rx, rec))

        // First message: asked (the person's Accept pins the key).
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "one"), null))
        assertEquals(listOf("message"), rec.asked.toList())

        // "Always accept until Hoppy closes": the next ones are not asked.
        rx.links!!.messageAllow.allow(PeerKey(me.id, me.name, me.platform, tx.fingerprint))
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.PROMPT, "two"), null))
        assertEquals(listOf("message"), rec.asked.toList())
        assertEquals(listOf("one", "two"), rx.links!!.inbox.messages().map { it.text })
        assertNull(rec.messages.last().linkId)

        // Files are still asked.
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendToPeer(peer, tx, listOf(file()), null))
        assertEquals(listOf("message", "files"), rec.asked.toList())

        // Opening a link is still asked; a message on an ai=ask link too, until its ai is raised.
        rec.asked.clear()
        assertEquals(SendOutcome.Delivered, TransferClient.openLink(peer, tx, LinkDir.BOTH, LinkAi.ASK, null))
        assertEquals(listOf("link"), rec.asked.toList())
        val mine = tx.links!!.forPeer(rxDev.id)!!
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "on link"), null, link = mine))
        assertEquals(listOf("link", "message"), rec.asked.toList())
        assertNotNull(rx.links!!.setAi(mine.id, LinkAi.AUTO))
        assertEquals(SendOutcome.Delivered, TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "auto"), null, link = mine))
        assertEquals(listOf("link", "message"), rec.asked.toList())
        // Raised on the receiver only: the sender's copy is unchanged (no wire change).
        assertEquals(LinkAi.ASK, tx.links!!.forPeer(rxDev.id)!!.ai)
        assertTrue(TransferClient.closeLink(peer, tx, mine, null))

        // Same id, another key: KeyChanged declines unasked, nothing delivered.
        val impostor = Local.ephemeral(me, Links())
        rec.asked.clear()
        val before = rx.links!!.inbox.messages().size
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendMessage(peer, impostor, Message(Message.TEXT, "evil"), null))
        // Even once the remembered key is forgotten, the allowlist does not match another key: asked.
        rx.trust.forget(me.id)
        rec.acceptMessages = false
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendMessage(peer, impostor, Message(Message.TEXT, "evil"), null))
        assertEquals(listOf("message"), rec.asked.toList())
        assertEquals(before, rx.links!!.inbox.messages().size)

        // Revoked: asked again.
        rx.links!!.messageAllow.revoke(me.id)
        rec.asked.clear()
        assertEquals(SendOutcome.Declined("declined"), TransferClient.sendMessage(peer, tx, Message(Message.TEXT, "three"), null))
        assertEquals(listOf("message"), rec.asked.toList())
    }
}

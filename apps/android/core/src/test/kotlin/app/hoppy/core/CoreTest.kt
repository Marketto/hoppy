package app.hoppy.core

import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.file.Files
import java.security.MessageDigest
import kotlin.concurrent.thread
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class CoreTest {
    private val me = DeviceInfo("id-test", "Test", "android")

    /** Shared vectors live at the repo root: docs/test-vectors.json. */
    private fun vectors(): Map<String, Any?> {
        var dir: File? = File("").absoluteFile
        while (dir != null && !File(dir, "docs/test-vectors.json").exists()) dir = dir.parentFile
        return Json.decodeObject(File(dir!!, "docs/test-vectors.json").readText())
    }

    @Test
    fun sanitizeMatchesSharedVectors() {
        @Suppress("UNCHECKED_CAST")
        val cases = vectors()["sanitize"] as List<Map<String, Any?>>
        assertTrue(cases.isNotEmpty())
        for (c in cases) assertEquals(c["output"] as String?, FileNames.sanitize(c["input"] as String), "input ${c["input"]}")
    }

    @Test
    fun longNamesKeepExtension() {
        val out = FileNames.sanitize("🐰".repeat(300) + ".jpeg")!!
        assertEquals(197, out.toByteArray(Charsets.UTF_8).size) // 48 rabbits (4 bytes each) + ".jpeg"
        assertTrue(out.endsWith(".jpeg"))
    }

    /** Spec §4: the name, `.hoppy-part` and a clash counter fit 255 bytes and 255 UTF-16 units. */
    @Test
    fun namesFitEveryFilesystem() {
        for (unit in listOf("a", "è", "日", "🐰", "👩\u200D💻")) {
            for (ext in listOf("", ".txt", ".日本語", ".🐰🐰🐰🐰🐰")) {
                val out = FileNames.sanitize(unit.repeat(400) + ext)!!
                assertTrue(out.toByteArray(Charsets.UTF_8).size <= FileNames.MAX_NAME_BYTES, out)
                val worst = "$out (4294967295).hoppy-part"
                assertTrue(worst.toByteArray(Charsets.UTF_8).size <= 255 && worst.length <= 255, worst)
            }
        }
        assertNull(FileNames.sanitize("a\uD800.txt"), "lone surrogate")
        assertEquals("a🐰.txt", FileNames.sanitize("a🐰.txt"))
    }

    /** Spec §3: sizes over 2^53 − 1 (each or in total) are invalid_offer, in v0 and v1 alike. */
    @Test
    fun offerSizesMatchSharedVectors() {
        @Suppress("UNCHECKED_CAST")
        val v = vectors()["offer_sizes"] as Map<String, Any?>
        assertEquals(Protocol.MAX_OFFER_BYTES, v["max_bytes"])
        @Suppress("UNCHECKED_CAST")
        val cases = v["cases"] as List<Map<String, Any?>>
        assertTrue(cases.size >= 10)
        for (c in cases) {
            for (encrypted in listOf(false, true)) {
                val m = Json.decodeObject(c["json"] as String)
                assertEquals(c["reason"] as String?, LinkRules.checkJson(m, encrypted), "${c["json"]} encrypted=$encrypted")
            }
        }
        val huge = FileEntry("a", Long.MAX_VALUE)
        assertEquals("too_many_files", LinkRules.check(Offer(me, List(Protocol.MAX_FILES + 1) { huge }), encrypted = false))
        assertEquals("invalid_offer", LinkRules.check(Offer(me, listOf(huge, huge)), encrypted = false))
    }

    /** Table values are the source IPs here. */
    private fun remember(map: HashMap<String, Pair<String, Long>>, id: String, ip: String, now: Long, protected: Set<String> = emptySet()) =
        DiscoveryNode.remember(map, id, ip, now, { it }, { it in protected })

    private fun nthIp(i: Int) = "10.0.${i / 250}.${1 + i % 250}"

    /** Spec §2 rule 7: at most MAX_PEERS; a new id evicts the least recently heard peer. */
    @Test
    fun peerTableIsCapped() {
        val map = HashMap<String, Pair<String, Long>>()
        for (i in 0 until DiscoveryNode.MAX_PEERS) assertNull(remember(map, "p$i", nthIp(i), i.toLong()))
        assertEquals(nthIp(0) to 0L, remember(map, "p0", nthIp(0), 1000)) // refreshed: p1 is now the oldest
        assertNull(remember(map, "new", "10.9.9.9", 1001))
        assertEquals(DiscoveryNode.MAX_PEERS, map.size)
        assertTrue("p0" in map && "new" in map && "p1" !in map)
        remember(map, "late", "10.9.9.8", 500 + DiscoveryNode.PEER_TTL_MS + 1) // all but p0 and new expired
        assertEquals(setOf("p0", "new", "late"), map.keys)
    }

    /** Spec §2 rule 7: at most MAX_PEERS_PER_IP live ids per source IP; refresh still works. */
    @Test
    fun peerTableCapsIdsPerIp() {
        val map = HashMap<String, Pair<String, Long>>()
        for (i in 0 until DiscoveryNode.MAX_PEERS_PER_IP) remember(map, "a$i", "192.168.1.5", 0)
        remember(map, "a-extra", "192.168.1.5", 0)
        assertFalse("a-extra" in map)
        remember(map, "a0", "192.168.1.5", 1000)
        assertEquals(1000L, map["a0"]!!.second, "refresh of a listed id")
        remember(map, "b0", "192.168.1.6", 0)
        remember(map, "known", "192.168.1.5", 0, protected = setOf("known"))
        assertTrue("b0" in map && "known" in map)
        for (i in 0 until 2 * DiscoveryNode.MAX_PEERS_PER_IP) remember(map, "lo$i", "127.0.0.1", 0)
        remember(map, "lo-v6", DiscoveryNode.ipKey(InetAddress.getByName("::1")), 0)
        assertTrue((0 until 2 * DiscoveryNode.MAX_PEERS_PER_IP).all { "lo$it" in map } && "lo-v6" in map, "loopback is exempt")
        map.keys.removeIf { it.startsWith("lo") }
        remember(map, "a-late", "192.168.1.5", DiscoveryNode.PEER_TTL_MS + 1)
        assertTrue("a-late" in map, "expired ids free their slot")
    }

    /** IPv4-mapped IPv6 counts as the IPv4 address for the per-IP cap. */
    @Test
    fun ipKeyFoldsIpv4Mapped() {
        val mapped = ByteArray(16).also { it[10] = 0xff.toByte(); it[11] = 0xff.toByte(); it[12] = 192.toByte(); it[13] = 168.toByte(); it[14] = 1; it[15] = 5 }
        val v6 = java.net.Inet6Address.getByAddress(null, mapped, -1)
        assertEquals("192.168.1.5", DiscoveryNode.ipKey(v6))
        assertEquals("192.168.1.5", DiscoveryNode.ipKey(InetAddress.getByName("::ffff:192.168.1.5")))
        assertEquals("192.168.1.5", DiscoveryNode.ipKey(InetAddress.getByName("192.168.1.5")))
        assertEquals("fd00:0:0:0:0:0:0:1", DiscoveryNode.ipKey(InetAddress.getByName("fd00::1")))
    }

    /** Spec §2 rule 7: a 300-id flood from many IPs never evicts a protected peer. */
    @Test
    fun peerTableKeepsProtectedPeers() {
        val map = HashMap<String, Pair<String, Long>>()
        val known = setOf("trusted")
        remember(map, "trusted", "192.168.1.2", 0, known)
        remember(map, "stranger", "192.168.1.3", 0, known)
        for (i in 0 until 300) remember(map, "fake-$i", nthIp(i), 1L + i, known)
        assertEquals(DiscoveryNode.MAX_PEERS, map.size)
        assertTrue("trusted" in map && "stranger" !in map && "fake-299" in map)
        // All protected: an unprotected newcomer is ignored, a protected one replaces the oldest.
        val full = HashMap<String, Pair<String, Long>>()
        val all = (0 until DiscoveryNode.MAX_PEERS).map { "k$it" }.toSet() + "k-new"
        for (i in 0 until DiscoveryNode.MAX_PEERS) remember(full, "k$i", nthIp(i), i.toLong(), all)
        remember(full, "fake", "10.9.9.9", 999, all)
        assertFalse("fake" in full)
        remember(full, "k-new", "10.9.9.9", 999, all)
        assertTrue("k-new" in full && "k0" !in full)
    }

    /** The receiver's protection predicate: trusted or linked ids; trust ids cached 5 s. */
    @Test
    fun knownPeersAreTrustedOrLinked() {
        val trust = Trust.inMemory()
        val links = Links()
        var now = 0L
        val known = KnownPeers({ trust }, links) { now }
        assertFalse(known("pinned"))
        trust.pin(PeerKey("pinned", "P", "linux", "A".repeat(52)))
        assertFalse(known("pinned"), "cached")
        now += KnownPeers.REFRESH_MS
        assertTrue(known("pinned"))
        assertFalse(known("other"))
        assertTrue(links.add(Link("l1", "linked", "L", "B".repeat(52), LinkDir.BOTH, LinkAi.ASK, true, 0)))
        assertTrue(known("linked"), "links are checked every time")
    }

    @Test
    fun offerExampleMatchesVectorBytes() {
        @Suppress("UNCHECKED_CAST")
        val ex = vectors()["offer_example"] as Map<String, Any?>
        val offer = Offer.from(Json.decodeObject(ex["offer_json"] as String))
        assertEquals(Json.decodeObject(ex["offer_json"] as String), Json.decodeObject(Json.encode(offer.toMap())))
        val sha = MessageDigest.getInstance("SHA-256").digest("hello".toByteArray())
        @Suppress("UNCHECKED_CAST")
        assertEquals((ex["sha256_hex"] as Map<String, Any?>)["a.txt"], sha.joinToString("") { "%02x".format(it) })
    }

    @Test
    fun jsonRoundTrip() {
        val v = mapOf("s" to "a\"b\\c\n🐰 è", "n" to 12345678901L, "b" to false, "z" to null, "l" to listOf(1L, "x"))
        assertEquals(v, Json.decode(Json.encode(v)))
        assertEquals(mapOf("u" to "é/"), Json.decode("""{"u":"é\/"}"""))
        assertFailsWith<JsonException> { Json.decode("{\"a\":1} x") }
        assertFailsWith<JsonException> { Json.decode("{\"a\":") }
    }

    @Test
    fun framesAndHello() {
        val out = ByteArrayOutputStream()
        Protocol.writeHello(out)
        Protocol.writeJson(out, mapOf("accept" to true))
        val bytes = out.toByteArray()
        assertContentEquals("HOPY".toByteArray() + 0, bytes.copyOfRange(0, 5))
        val input = ByteArrayInputStream(bytes)
        Protocol.readHello(input)
        assertEquals(true, Protocol.readJson(input)["accept"])
        assertFailsWith<ProtocolException> { Protocol.readHello(ByteArrayInputStream("HOPY\u0001".toByteArray())) }
        val huge = ByteArrayInputStream(byteArrayOf(0x7f, 0, 0, 0))
        assertFailsWith<ProtocolException> { Protocol.readJson(huge) }
    }

    @Test
    fun discoveryDecodeIsStrict() {
        val ok = DiscoveryMessage(DiscoveryMessage.ANNOUNCE, me, 47471)
        assertEquals(ok, DiscoveryMessage.decode(ok.encode()))
        val extra = """{"hoppy":0,"type":"announce","id":"x","name":"n","platform":"linux","port":1,"future":[1]}"""
        assertEquals(1, DiscoveryMessage.decode(extra.toByteArray())?.port)
        assertNull(DiscoveryMessage.decode("""{"hoppy":1,"type":"announce","id":"x","name":"n","platform":"l","port":1}""".toByteArray()))
        assertNull(DiscoveryMessage.decode("""{"hoppy":0,"type":"wave","id":"x","name":"n","platform":"l","port":1}""".toByteArray()))
        assertNull(DiscoveryMessage.decode("garbage".toByteArray()))
    }

    @Test
    fun callbackVectors() {
        @Suppress("UNCHECKED_CAST")
        val v = vectors()["callback_example"] as Map<String, Any?>
        val raw = v["datagram_json"] as String
        val msg = DiscoveryMessage.decode(raw.toByteArray())!!
        assertEquals(DiscoveryMessage.CALLBACK, msg.type)
        assertEquals(50123, msg.port)
        assertEquals(raw, String(msg.encode(), Charsets.UTF_8))
        @Suppress("UNCHECKED_CAST")
        for (bad in v["invalid_datagrams"] as List<String>) assertNull(DiscoveryMessage.decode(bad.toByteArray()), bad)
        val hello = Json.decodeObject(v["hello_json"] as String)
        val out = ByteArrayOutputStream()
        Protocol.writeCallbackHello(out, hello["id"] as String, hello["token"] as String, crypto = false)
        assertEquals(v["hello_hex"], out.toByteArray().joinToString("") { "%02x".format(it) })
        assertEquals(
            CallbackHello(hello["id"] as String, hello["token"] as String, null),
            Protocol.readCallbackHello(ByteArrayInputStream(out.toByteArray())),
        )
        assertFailsWith<ProtocolException> { Protocol.readCallbackHello(ByteArrayInputStream("HOPY\u0000".toByteArray())) }
        // Announces stay unchanged on the wire.
        assertFalse(String(DiscoveryMessage(DiscoveryMessage.ANNOUNCE, me, 1).encode()).contains("token"))
    }

    @Test
    fun callbackTokensLimitsAndAddresses() {
        val t = Protocol.newToken()
        assertTrue(Protocol.isValidToken(t))
        assertFalse(Protocol.isValidToken(t.uppercase().replace('0', 'A')))
        assertTrue(Protocol.tokensEqual(t, String(t.toCharArray())))
        assertFalse(Protocol.tokensEqual(t, Protocol.newToken()))
        val l = CallbackLimiter()
        val a = "192.168.1.2"
        assertTrue(l.admit(a, "t1", 0))
        assertFalse(l.admit(a, "t2", 0), "one outstanding per IP")
        l.release(a)
        assertTrue(l.admit(a, "t1", 0), "failed connect: the token may retry")
        l.markUsed("t1", 0)
        l.release(a)
        assertFalse(l.admit(a, "t1", 0), "token that connected back")
        for (i in 3..DiscoveryNode.MAX_CALLBACKS_PER_MINUTE) { assertTrue(l.admit(a, "t$i", 0)); l.release(a) }
        assertFalse(l.admit(a, "fresh", 0), "per-IP cap")
        repeat(DiscoveryNode.MAX_CALLBACKS_PER_MINUTE_TOTAL - DiscoveryNode.MAX_CALLBACKS_PER_MINUTE) {
            assertTrue(l.admit("10.0.0.$it", "u$it", 0))
        }
        assertFalse(l.admit("10.0.1.1", "other", 0), "global cap")
        assertTrue(l.admit("10.0.1.1", "other", 61_000))
        assertFalse(l.admit("10.0.1.2", "t1", 61_000), "used tokens remembered for 2 min")
        assertTrue(l.admit("10.0.1.2", "t1", 181_000))
        val known = InetAddress.getByName("192.168.1.20")
        assertTrue(DiscoveryNode.trustedSource(known, InetAddress.getByName("192.168.1.20")))
        assertFalse(DiscoveryNode.trustedSource(known, InetAddress.getByName("192.168.1.21")))
        assertFalse(DiscoveryNode.trustedSource(InetAddress.getByName("8.8.8.8"), InetAddress.getByName("8.8.8.8")))
        val big = ByteArrayOutputStream().apply {
            write("HOPC".toByteArray()); write(0); write(byteArrayOf(0, 0, 4, 1))
        }
        assertFailsWith<ProtocolException> { Protocol.readCallbackHello(ByteArrayInputStream(big.toByteArray())) }
        val list = ByteArrayOutputStream().apply {
            write("HOPC".toByteArray()); write(0); write(byteArrayOf(0, 0, 0, 5)); write("[1,2]".toByteArray())
        }
        assertFailsWith<ProtocolException> { Protocol.readCallbackHello(ByteArrayInputStream(list.toByteArray())) }
        for (ok in listOf("127.0.0.1", "10.1.2.3", "172.31.0.1", "192.168.0.9", "100.64.0.1", "169.254.1.1", "::1", "fd00::1", "fe80::1")) {
            assertTrue(DiscoveryNode.isLocalAddress(InetAddress.getByName(ok)), ok)
        }
        for (bad in listOf("8.8.8.8", "172.32.0.1", "100.128.0.1", "2001:db8::1")) {
            assertFalse(DiscoveryNode.isLocalAddress(InetAddress.getByName(bad)), bad)
        }
    }

    /** Spec §6: the receiver's TCP port is unreachable, so it connects back to the sender. */
    @Test
    fun callbackDeliversWhenDirectConnectFails() {
        val src = Files.createTempDirectory("src").toFile()
        val dst = Files.createTempDirectory("dst").toFile()
        val data = ByteArray(700_000) { (it % 247).toByte() }
        File(src, "cb.bin").writeBytes(data)
        val closed = ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { it.localPort }
        val rx = DiscoveryNode(DeviceInfo("rx", "Receiver", "windows"), bindPort = 0, useMulticast = false)
        rx.transferPort = closed // announced, but nothing listens: stands in for a firewall
        rx.start()
        val rec = Recorder(accept = true)
        CallbackReceiver.install(rx, DirectorySink(dst), rec, Local.ephemeral(rx.me))
        val tx = DiscoveryNode(
            me, bindPort = 0, useMulticast = false,
            seeds = listOf(InetSocketAddress(InetAddress.getLoopbackAddress(), rx.localPort)),
        )
        tx.start()
        val deadline = System.currentTimeMillis() + 3_000
        while (tx.peers().isEmpty() && System.currentTimeMillis() < deadline) Thread.sleep(50)
        val peer = tx.peers().single()
        var fallbacks = 0
        var bytesBeforeFallback = false
        var session: SessionInfo? = null
        val outcome = TransferClient.sendToPeer(
            peer, local, listOf(FileSource(File(src, "cb.bin"))), tx,
            object : SendListener {
                override fun onFallback() { fallbacks++ }
                override fun onSession(info: SessionInfo) { session = info }
                override fun onProgress(done: Long, total: Long) { if (fallbacks == 0) bytesBeforeFallback = true }
            },
        )
        assertEquals(SendOutcome.Delivered, outcome)
        assertEquals(1, fallbacks, "fallback signalled once when direct TCP failed")
        assertFalse(bytesBeforeFallback)
        assertEquals(1, peer.crypto, "v1 announce")
        assertTrue(session!!.encrypted, "callback sessions are encrypted too")
        assertEquals(session!!.sas, rec.session?.sas, "same code on both ends")
        val end = System.currentTimeMillis() + 3_000
        while (rec.saved == null && System.currentTimeMillis() < end) Thread.sleep(20)
        assertNull(rec.error)
        assertContentEquals(data, File(dst, "cb.bin").readBytes())
        assertFailsWith<PeerUnreachableException> {
            TransferClient.sendToPeer(peer, local, listOf(FileSource(File(src, "cb.bin"))), node = null)
        }
        tx.stop()
        rx.stop()
    }

    /**
     * Spec §6 sender steps 2–3: while a callback is pending only the receiver's known IP
     * speaks for its id (127.0.0.2 stands in for another LAN host), connections from other
     * IPs are closed unread, and the hello must arrive whole within 3 s and fit in 1 KiB.
     */
    @Test
    fun callbackSenderIgnoresOtherIpsAndSlowHellos() {
        val lo = InetAddress.getLoopbackAddress()
        val fakeRx = java.net.DatagramSocket(0, lo).apply { soTimeout = 3_000 }
        val tx = DiscoveryNode(me, bindPort = 0, useMulticast = false, seeds = listOf(InetSocketAddress(lo, fakeRx.localPort)))
        tx.start()
        val buf = ByteArray(2048)
        fun recv(sock: java.net.DatagramSocket): java.net.DatagramPacket? =
            try { java.net.DatagramPacket(buf, buf.size).also { sock.receive(it) } } catch (e: java.io.IOException) { null }
        fun nextCallback(sock: java.net.DatagramSocket): DiscoveryMessage? {
            while (true) {
                val p = recv(sock) ?: return null
                val m = DiscoveryMessage.decode(p.data, p.length)
                if (m?.type == DiscoveryMessage.CALLBACK) return m
            }
        }
        val txAddr = recv(fakeRx)!!.socketAddress
        val rxDev = DeviceInfo("rx", "R", "windows")
        val closed = ServerSocket(0, 1, lo).use { it.localPort }
        val announce = DiscoveryMessage(DiscoveryMessage.ANNOUNCE, rxDev, closed).encode()
        fakeRx.send(java.net.DatagramPacket(announce, announce.size, txAddr))
        val deadline = System.currentTimeMillis() + 3_000
        while (tx.peers().isEmpty() && System.currentTimeMillis() < deadline) Thread.sleep(50)
        val peer = tx.peers().single()
        val src = Files.createTempDirectory("src").toFile()
        File(src, "x.txt").writeText("x")
        var outcome: Any? = null
        val sender = thread {
            // The fake receiver announces as v0 (no `crypto`): a plaintext session (spec §7.1).
            outcome = runCatching { TransferClient.sendToPeer(peer, local, listOf(FileSource(File(src, "x.txt"))), tx) }
        }
        val cb = nextCallback(fakeRx)!!
        val token = cb.token!!
        val target = InetSocketAddress(lo, cb.port)

        val other = InetAddress.getByName("127.0.0.2")
        val spoof = runCatching { java.net.DatagramSocket(0, other).apply { soTimeout = 300 } }.getOrNull()
        if (spoof != null) {
            repeat(3) {
                spoof.send(java.net.DatagramPacket(announce, announce.size, txAddr))
                assertNull(nextCallback(spoof), "token sent to a spoofer")
            }
            assertEquals(token, nextCallback(fakeRx)?.token, "re-send still reaches the real receiver")
            spoof.close()
            Socket().use { s ->
                s.bind(InetSocketAddress(other, 0))
                s.connect(target)
                runCatching { Protocol.writeCallbackHello(s.getOutputStream(), "rx", token, crypto = false) }
                s.soTimeout = 5_000
                assertEquals(-1, runCatching { s.getInputStream().read() }.getOrDefault(-1), "other IP dropped")
            }
        }

        fun closesWithin(ms: Long, payload: ByteArray, slow: Boolean = false) = Socket(lo, cb.port).use { s ->
            val t0 = System.currentTimeMillis()
            if (slow) {
                // One byte every 400 ms: never a whole hello; cut off at ~3 s.
                for (i in 0 until 40) {
                    try { s.getOutputStream().write(payload[i % payload.size].toInt()) } catch (e: java.io.IOException) { break }
                    Thread.sleep(400)
                }
            } else {
                s.getOutputStream().write(payload)
                s.soTimeout = 5_000
                runCatching { s.getInputStream().read() }
            }
            System.currentTimeMillis() - t0 < ms
        }
        val hdr = "HOPC".toByteArray() + 0
        assertTrue(closesWithin(2_000, hdr + byteArrayOf(0, 0, 4, 1)), "oversized hello")
        assertTrue(closesWithin(2_000, hdr + byteArrayOf(0, 0, 0, 3) + "\"x\"".toByteArray()), "non-object hello")
        assertTrue(closesWithin(6_000, hdr + byteArrayOf(0, 0, 0, 0x58) + "{\"id\"".toByteArray(), slow = true), "slow hello")

        Socket(lo, cb.port).use { s ->
            Protocol.writeCallbackHello(s.getOutputStream(), "rx", token, crypto = false)
            val input = s.getInputStream()
            Protocol.readHello(input)
            assertEquals("x.txt", Offer.from(Protocol.readJson(input)).files.single().name)
            Protocol.writeJson(s.getOutputStream(), mapOf("accept" to false, "reason" to "declined"))
            sender.join(5_000)
        }
        assertEquals(Result.success(SendOutcome.Declined("declined")), outcome)
        tx.stop()
        fakeRx.close()
    }

    private class Recorder(val accept: Boolean, val auto: Boolean = false) : ReceiveHandler {
        @Volatile var saved: List<String>? = null
        @Volatile var error: String? = null
        @Volatile var session: SessionInfo? = null
        @Volatile var asked = 0
        val blocked = java.util.concurrent.CopyOnWriteArrayList<String>()
        val warnings = java.util.concurrent.CopyOnWriteArrayList<Warning>()
        override fun decide(offer: Offer, from: InetAddress, session: SessionInfo): Boolean {
            asked++
            this.session = session
            return accept
        }
        override fun autoAccepts() = auto
        override fun onFinished(from: InetAddress, offer: Offer, saved: List<String>, error: String?) {
            this.error = error
            this.saved = saved
        }
        override fun onBlocked(from: InetAddress, offer: Offer, session: SessionInfo, reason: String) { blocked += reason }
        override fun onWarning(from: InetAddress, warning: Warning) { warnings += warning }
    }

    private val local = Local.ephemeral(me)
    private val rxLocal = Local.ephemeral(DeviceInfo("rx", "Receiver", "windows"))

    private fun serveOnce(dir: File, handler: ReceiveHandler, rx: Local = rxLocal): Pair<Int, Thread> {
        val server = ServerSocket(0, 1, InetAddress.getLoopbackAddress())
        val t = thread { server.use { TransferServer.handle(it.accept(), DirectorySink(dir), handler, rx) } }
        return server.localPort to t
    }

    /** Serves [n] connections, one after another. */
    private fun serveMany(dir: File, handler: ReceiveHandler, rx: Local, n: Int): Pair<Int, Thread> {
        val server = ServerSocket(0, 50, InetAddress.getLoopbackAddress())
        val t = thread { server.use { repeat(n) { _ -> TransferServer.handle(it.accept(), DirectorySink(dir), handler, rx) } } }
        return server.localPort to t
    }

    @Test
    fun sendAndReceiveFiles() {
        val src = Files.createTempDirectory("src").toFile()
        val dst = Files.createTempDirectory("dst").toFile()
        val big = ByteArray(2_500_000) { (it % 251).toByte() }
        File(src, "big.bin").writeBytes(big)
        File(src, "empty.txt").writeBytes(ByteArray(0))
        File(dst, "big.bin").writeText("old")
        val rec = Recorder(accept = true)
        val (port, t) = serveOnce(dst, rec)
        var last = 0L
        var fallbacks = 0
        var session: SessionInfo? = null
        val peer = Peer(DeviceInfo("rx", "Receiver", "windows"), InetAddress.getLoopbackAddress(), port)
        val outcome = TransferClient.sendToPeer(
            peer, local, listOf(FileSource(File(src, "big.bin")), FileSource(File(src, "empty.txt"))),
            node = null,
            listener = object : SendListener {
                override fun onFallback() { fallbacks++ }
                override fun onSession(info: SessionInfo) { session = info }
                override fun onProgress(done: Long, total: Long) { last = done }
            },
        )
        t.join(5_000)
        assertEquals(SendOutcome.Delivered, outcome)
        assertEquals(0, fallbacks, "no fallback signal on a direct send")
        assertEquals(big.size.toLong(), last)
        // Encrypted (unknown crypto: v1 first), same code on both ends, keys pinned (spec §7.5).
        assertTrue(session!!.encrypted)
        assertEquals(TrustState.NEW, session!!.trust)
        assertEquals(session!!.sas, rec.session!!.sas)
        assertEquals(rxLocal.fingerprint, session!!.peer!!.fingerprint)
        assertEquals(local.fingerprint, rec.session!!.peer!!.fingerprint)
        assertEquals(TrustState.KNOWN, local.trust.state("rx", rxLocal.fingerprint), "sender pins on accept")
        assertEquals("127.0.0.1:$port", local.trust.get("rx")!!.addr)
        assertEquals(TrustState.KNOWN, rxLocal.trust.state(me.id, local.fingerprint), "receiver pins on a person's accept")
        assertNull(rec.error)
        assertContentEquals(big, File(dst, "big (1).bin").readBytes())
        assertEquals("old", File(dst, "big.bin").readText())
        assertTrue(File(dst, "empty.txt").exists())
        assertTrue(dst.listFiles()!!.none { it.name.endsWith(".hoppy-part") })
    }

    @Test
    fun declinedOffer() {
        val src = Files.createTempDirectory("src").toFile()
        File(src, "x.txt").writeText("x")
        val dst = Files.createTempDirectory("dst").toFile()
        val (port, t) = serveOnce(dst, Recorder(accept = false))
        val outcome = TransferClient.send(InetAddress.getLoopbackAddress(), port, local, listOf(FileSource(File(src, "x.txt"))))
        t.join(5_000)
        assertEquals(SendOutcome.Declined("declined"), outcome)
        assertNull(local.trust.get("rx"), "a declined first contact pins nothing")
        assertEquals(0, dst.listFiles()!!.size)
    }

    @Test
    fun closedPortIsUnreachable() {
        val src = Files.createTempDirectory("src").toFile()
        File(src, "x.txt").writeText("x")
        val port = ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { it.localPort }
        assertFailsWith<PeerUnreachableException> {
            TransferClient.send(InetAddress.getLoopbackAddress(), port, local, listOf(FileSource(File(src, "x.txt"))))
        }
    }

    @Test
    fun corruptFileIsDroppedAndTraversalSanitized() {
        val dst = Files.createTempDirectory("dst").toFile()
        val rec = Recorder(accept = true)
        val (port, t) = serveOnce(dst, rec)
        Socket(InetAddress.getLoopbackAddress(), port).use { s ->
            val out = s.getOutputStream()
            Protocol.writeHello(out)
            Protocol.writeJson(out, Offer(me, listOf(FileEntry("../../escape.txt", 2), FileEntry("bad.txt", 3))).toMap())
            assertEquals(true, Protocol.readJson(s.getInputStream())["accept"])
            out.write("ok".toByteArray()); out.write(MessageDigest.getInstance("SHA-256").digest("ok".toByteArray()))
            out.write("bad".toByteArray()); out.write(ByteArray(32))
            val result = Protocol.readJson(s.getInputStream())
            assertEquals(false, result["ok"])
        }
        t.join(5_000)
        assertEquals("ok", File(dst, "escape.txt").readText())
        assertFalse(File(dst, "bad.txt").exists())
        assertTrue(rec.error!!.contains("bad.txt"))
    }

    @Test
    fun discoveryFindsPeerViaSeed() {
        val a = DiscoveryNode(DeviceInfo("node-a", "Alpha", "android"), bindPort = 0, useMulticast = false)
        a.transferPort = 1111
        a.start()
        val b = DiscoveryNode(
            DeviceInfo("node-b", "Beta", "android"), bindPort = 0, useMulticast = false,
            seeds = listOf(InetSocketAddress(InetAddress.getLoopbackAddress(), a.localPort)),
        )
        b.transferPort = 2222
        b.start()
        val deadline = System.currentTimeMillis() + 3_000
        while ((a.peers().isEmpty() || b.peers().isEmpty()) && System.currentTimeMillis() < deadline) Thread.sleep(50)
        assertEquals("Alpha", b.peers().single().device.name)
        assertEquals(1111, b.peers().single().port)
        assertEquals(Protocol.CRYPTO_VERSION, b.peers().single().crypto, "v1 nodes announce crypto")
        assertEquals("Beta", a.peers().single().device.name)
        b.stop()
        Thread.sleep(300)
        assertTrue(a.peers().isEmpty())
        a.stop()
    }

    /** Many receives of the same name publishing at once: none overwrites another (Rust: same test). */
    private fun concurrentPublish(publish: (File, File, String) -> File) {
        val n = 12
        val dir = Files.createTempDirectory("pub").toFile()
        File(dir, "a.txt").writeText("already here")
        val barrier = java.util.concurrent.CyclicBarrier(n)
        val results = java.util.concurrent.ConcurrentLinkedQueue<File>()
        val threads = (0 until n).map { i ->
            thread {
                val part = File(dir, "part$i").apply { writeText("content $i") }
                barrier.await()
                results += publish(part, dir, "a.txt")
            }
        }
        threads.forEach { it.join() }
        assertEquals(n, results.map { it.path }.toSet().size, "every publish got its own name")
        assertEquals((0 until n).map { "content $it" }.sorted(), results.map { it.readText() }.sorted())
        assertEquals("already here", File(dir, "a.txt").readText())
        assertEquals(n + 1, dir.listFiles()!!.size, "part files are gone")
    }

    @Test
    fun concurrentPublishNeverOverwrites() = concurrentPublish(DirectorySink::publish)

    @Test
    fun concurrentPublishWithoutHardLinksNeverOverwrites() = concurrentPublish { part, dir, name ->
        FileNames.candidates(dir, name).first { DirectorySink.publishLocked(part, it) }
    }

    @Test
    fun parallelReceivesOfTheSameNameNeverOverwrite() {
        val n = 6
        val dst = Files.createTempDirectory("dst").toFile()
        val (port, t) = serveParallel(dst, Recorder(accept = true), rxLocal, n)
        val barrier = java.util.concurrent.CyclicBarrier(n)
        val senders = (0 until n).map { i ->
            thread {
                val src = Files.createTempDirectory("src").toFile()
                val f = File(src, "same.txt").apply { writeText("from sender $i") }
                val sender = Local.ephemeral(DeviceInfo("s$i", "S$i", "linux"))
                barrier.await()
                TransferClient.send(InetAddress.getLoopbackAddress(), port, sender, listOf(FileSource(f)))
            }
        }
        senders.forEach { it.join() }
        t.join(10_000)
        val got = dst.listFiles()!!.map { it.readText() }.sorted()
        assertEquals((0 until n).map { "from sender $it" }.sorted(), got)
    }

    /** Serves [n] connections at the same time, one thread each (like the Android service). */
    private fun serveParallel(dir: File, handler: ReceiveHandler, rx: Local, n: Int): Pair<Int, Thread> {
        val server = ServerSocket(0, 50, InetAddress.getLoopbackAddress())
        val t = thread {
            server.use { ss ->
                (0 until n).map { _ -> ss.accept().let { c -> thread { TransferServer.handle(c, DirectorySink(dir), handler, rx) } } }
                    .forEach { it.join() }
            }
        }
        return server.localPort to t
    }

    @Test
    fun connectionLimitCapsPerIpAndTotal() {
        val limit = ConnectionLimit()
        val a = InetAddress.getByName("192.168.1.9")
        val held = (0 until ConnectionLimit.MAX_CONNECTIONS_PER_IP).map { limit.tryAcquire(a)!! }.toMutableList()
        assertNull(limit.tryAcquire(a), "per-IP cap")
        assertNull(limit.tryAcquire(InetAddress.getByName("::ffff:192.168.1.9")), "mapped IPv6 is the same source")
        held.removeAt(0).close()
        held += limit.tryAcquire(a)!!
        while (held.size < ConnectionLimit.MAX_CONNECTIONS) {
            val i = held.size
            held += limit.tryAcquire(InetAddress.getByAddress(byteArrayOf(10, 0, (i / 4).toByte(), i.toByte())))!!
        }
        assertNull(limit.tryAcquire(InetAddress.getByName("10.9.9.9")), "global cap")
        held.first().close()
        held.first().close() // closing twice frees one slot only
        assertEquals(ConnectionLimit.MAX_CONNECTIONS - 1, limit.open())
        held.forEach { it.close() }
        assertEquals(0, limit.open())
    }
}

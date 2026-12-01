# Hoppy wire protocol — v0 + v1

Status: **PoC**. Implemented in three places that MUST stay in lockstep:

| Implementation | Path |
| --- | --- |
| Rust core (reference for desktop and iOS) | `crates/hoppy-core/src/protocol.rs`, `discovery.rs`, `transfer.rs`; v1: `crypto.rs`, `session.rs`, `trust.rs`; §8: `links.rs` |
| Android (Kotlin) | `apps/android/core/src/main/kotlin/app/hoppy/core/`; v1: `Crypto.kt`, `Noise.kt`, `Trust.kt`; §8: `Links.kt` |
| Python reference / test tool | `tools/hoppy_ref.py` |

Any change follows the `hoppy-protocol-change` skill. Sections 1–6 are **v0**: no
encryption, no authentication (ADR 0003). Section 7 is **v1** (ADR 0010): every session
between two v1 devices is encrypted and authenticated with Noise XX, devices are remembered
by key (trust on first use) and can be verified by comparing 4 emoji. v1 keeps the
v0 framing inside the encrypted channel and still talks to v0 devices, flagged as not
encrypted, during the transition (§7.1).

## 1. Constants

| Name | Value |
| --- | --- |
| Discovery UDP port | `47470` |
| Default transfer TCP port | `47471` (if busy, use any port and announce it) |
| Multicast group (IPv4) | `239.255.72.80` |
| Magic | ASCII `HOPY` = `48 4F 50 59` |
| Callback magic (§6) | ASCII `HOPC` = `48 4F 50 43` |
| Protocol version byte | `0x00` (v0 hello, `hoppy` field of every datagram); `0x01` = v1 session hello (§7.2) |
| `crypto` field (v1 datagrams, callback hello) | `1` (§7.1) |
| Noise protocol (v1) | `Noise_XX_25519_ChaChaPoly_SHA256`, prologue `48 4F 50 59 01` |
| Max Noise message (v1) | 65 535 bytes (`u16` length); handshake messages ≤ 2 048 bytes |
| Max JSON frame | 1 MiB (1 048 576 bytes) |
| Max files per offer | 10 000 |
| Max file size and max offer total (§3) | 2^53 − 1 bytes (9 007 199 254 740 991) |
| Max sanitized file name (§4) | 200 UTF-8 bytes; extension kept when ≤ 20 bytes |
| Announce interval | 5 s |
| Peer expiry | 15 s without any message |
| Max peers listed (§2 rule 7) | 256 (least recently heard unprotected peer dropped first); 4 distinct ids per source IP (loopback exempt) |
| Direct connect timeout before callback (§6) | 3 s |
| Callback window / re-send / connect timeout (§6) | 20 s / 2 s / 3 s |
| Callback hello: whole-read deadline / max JSON frame (§6) | 3 s / 1 KiB (1 024 bytes) |
| Callbacks per receiver | ≤ 10 per minute per source IP, ≤ 30 per minute in total, 1 outstanding per source IP |
| Receiver connections open at once (§3) | 32 / 8 per source IP (a connection over a cap is closed unread) |
| Receiver deadline from the accepted connection (§3, §7.2) | 10 s for the hello and the first v0 Offer (v1: the handshake and the first encrypted frame) |

## 2. Discovery (UDP)

Every message is one UTF-8 JSON object in one datagram (≤ 1024 bytes).

```json
{"hoppy":0,"type":"announce","id":"5f0c…","name":"Marco-PC","platform":"windows","port":47471}
```

| Field | Type | Notes |
| --- | --- | --- |
| `hoppy` | int | protocol version, `0` |
| `type` | string | `announce`, `query`, `bye` or `callback` (§6) |
| `id` | string | stable device id (UUID v4), persisted on the device |
| `name` | string | human readable, ≤ 64 chars |
| `platform` | string | `windows`, `android`, `linux`, `macos`, `ios` |
| `port` | int | TCP transfer port of the sender (`callback`: its callback listener) |
| `token`, `to` | string | `callback` only, see §6 |
| `crypto` | int | v1 nodes only: `1` = speaks encrypted sessions (§7.1). Absent on v0 nodes |
| `links` | int | nodes implementing §8 only: `1` = links and messages, `2` = also channels (§8.5). Absent otherwise |

Rules:

1. The peer address is the **source IP** of the datagram plus `port`.
2. On start a node sends `query` then `announce`; afterwards `announce` every 5 s.
   Targets: multicast `239.255.72.80:47470` on every non-loopback IPv4 interface,
   plus `255.255.255.255:47470` (fallback for networks that drop multicast),
   plus any explicit seed address configured by the user. Nodes that cannot multicast
   use the unicast sweep instead (§2.1).
3. On `query` the receiver records the sender as a peer **and** replies with an
   `announce` sent by unicast to the datagram's source address and port.
4. On `bye` the peer is removed. Messages carrying the node's own `id` are ignored.
5. Unknown fields MUST be ignored; messages with an unknown `type` or a different
   `hoppy` version MUST be ignored (forward compatibility).
6. `port: 0` marks a **send-only** node (e.g. the desktop "Send to" process while a
   separate receiver runs). It sends `query` every 5 s instead of `announce`,
   binds an ephemeral UDP port so unicast replies reach it, is never listed as a
   peer, and does not answer queries. It need not send `bye` (the Rust core does not:
   a desktop sender shares its `id` with the tray receiver, which a `bye` would remove).
7. A node lists at most **256 peers**, and at most **4 distinct ids per source IP**
   (IPv4-mapped IPv6 `::ffff:a.b.c.d` is the same IP as `a.b.c.d`), so a flood of made-up
   ids cannot grow memory and one host cannot fill the table:
   - A datagram from an id that is not listed from that IP is ignored (not listed) while
     4 other live (not expired) ids are listed from the same IP. Ids already listed from that
     IP are refreshed as usual. Loopback sources (127/8, `::1`) are exempt: they are processes
     on this machine (several nodes, tests), and hosts on the LAN cannot send from them.
   - A node MAY mark ids as **protected**: the receivers mark devices in their trust store
     (§7.5) or with a link (§8). Protected ids are exempt from the per-IP cap.
   - When a datagram from a new id arrives with the table full, expired peers are dropped
     first, then the **unprotected** peer heard least recently. A protected peer is never
     evicted for an unprotected new id: if only protected peers are left, the new id is
     ignored (a protected new id replaces the protected peer heard least recently).

   What a flood can still do: a LAN attacker with more than 64 source addresses (or spoofed
   ones) sending fresh ids continuously keeps the table full, so devices this node has
   **never seen** (not trusted, no link) are hidden or pushed out again; protection is judged
   by id, which is not authenticated (§7.7), so a forged datagram with a protected id is
   listed like the real device (the session then fails, §7). Known devices stay listed. With a
   spoofed source IP, 4 forged ids every 15 s from a new device's own address also keep that
   one device unlisted until it is trusted or linked.

### 2.1 Unicast sweep (nodes without multicast)

Client behaviour only: no new message, field or value; every v0 node already supports it
through rules 1–3. A node that cannot send or hear multicast/broadcast (iOS apps without
Apple's multicast entitlement, ADR 0009) MAY discover by unicast:

1. **Sweep**: send `query` (its current `port`) to `47470` of every host of each local IPv4
   subnet with a private RFC 1918 address (10/8, 172.16/12, 192.168/16), limited to the /24
   around its own address (a wider subnet is narrowed to that /24; /31 and /32 are skipped),
   skipping its own address and the network/broadcast addresses, only on interfaces that
   are up and broadcast-capable (no cellular, no point-to-point VPN, no obvious virtual
   adapters such as docker0, virbr0, vboxnet, Hyper-V vEthernet), preferring the one that
   carries the default route. At most 256 targets (one /24), paced (≈ 2 ms apart). At start, then every 10 s (shorter than the 15 s peer expiry, so nodes that
   only hear it through the sweep keep listing it), and on user refresh (at most every 3 s).
   Seeds (rule 2) still get every message.
2. Receivers answer each `query` with a unicast `announce` and record the sweeping node as a
   peer when its `port != 0` (rule 3): both sides learn each other.
3. While receiving (`port != 0`) it also sends `query` to each known peer every 5 s and, as
   soon as it learns a new peer from an `announce`, one `query` to that peer (its earlier
   sweep may have carried `port: 0`, so the peer would not list it, nor get its `bye`); when it
   starts receiving it sweeps again (rate limits of rule 1 apply). A
   node that does not multicast sends `bye`/`announce` for state changes to its known peers
   by unicast too (e.g. `bye` when it stops receiving or quits).
4. A send-only node on an ephemeral port (rule 6) never hears these nodes' unicast
   `announce`, so desktop send-only processes without explicit seeds sweep as well
   (opt out: `hoppy --no-sweep`, or `HOPPY_NO_SWEEP=1` for `hoppyw` too).
5. Unicast to known peers goes only to local addresses (spec §6 ranges).

Implementation: `Sweep` in `crates/hoppy-core/src/discovery.rs` (`sweep_targets`, tested);
Kotlin and Python do not sweep (Android's node is bound to 47470 and hears sweep queries).

## 3. Transfer (TCP)

All integers are unsigned big-endian. A *JSON frame* is `u32 length` + `length` bytes of
UTF-8 JSON (length ≤ 1 MiB).

```
sender → receiver   "HOPY" 0x00                          5 bytes hello
sender → receiver   JSON frame: Offer
receiver → sender   JSON frame: Decision
-- only if accept == true, for each file in offer order --
sender → receiver   exactly `size` bytes of file content
sender → receiver   32 bytes SHA-256 of that content
-- end loop --
receiver → sender   JSON frame: Result
```

**Offer**

```json
{"sender":{"id":"5f0c…","name":"Marco-PC","platform":"windows"},
 "files":[{"name":"foto.jpg","size":2048}]}
```

`size` is a JSON integer (no fraction, no exponent) from 0 to 2^53 − 1, and the sum of all
`size` values of an offer is at most 2^53 − 1 (9 007 199 254 740 991 bytes, the largest
integer every JSON implementation reads exactly; 8 PiB). The receiver checks the sum without
overflow (a 64-bit sum of two 2^63 sizes would wrap to 0 and be shown as "0 B"): a larger size
or total is `invalid_offer`, checked after the file count (`too_many_files` wins), before
anyone is asked. Test cases: `offer_sizes` in `docs/test-vectors.json`.

**Decision**: `{"accept":true}` or `{"accept":false,"reason":"declined"}`.
Reasons: `declined`, `busy`, `invalid_offer`, `too_many_files`.

**Result**: `{"ok":true}` or `{"ok":false,"error":"hash mismatch: foto.jpg"}`.

Timeouts: every read waits at most **30 s**. The receiver also gives the hello and the
first Offer frame together one wall-clock deadline of **10 s** from the accepted
connection (trickled bytes cannot extend it), then closes. A receiver that refuses plaintext
(§7.1) answers `encryption_required` right after the v0 hello, without reading the Offer.

The receiver closes the connection after the Result. Either side may close at any
time; a partial file MUST then be deleted.

## 4. File names (receiver side, mandatory)

The receiver never trusts `name`. Algorithm (identical in all implementations,
test cases in `docs/test-vectors.json`):

1. Replace `\` with `/` and keep only the part after the last `/`.
2. Remove control characters (U+0000–U+001F, U+007F).
3. Replace each of `< > : " | ? *` with `_`.
4. Trim spaces and dots at both ends.
5. If empty (this covers `.` and `..`) → the offer is invalid (`invalid_offer`). A name that
   is not valid Unicode (a lone UTF-16 surrogate from a `\uD800` escape) is invalid too.
6. **Fit**: if the name is longer than **200 UTF-8 bytes**, truncate it: when it has an
   extension (the text after the last `.`, that dot not first) of at most 20 UTF-8 bytes,
   cut the stem before that dot to the longest prefix of whole code points that leaves
   stem + `.` + extension ≤ 200 bytes; otherwise cut the whole name to the longest prefix of
   whole code points ≤ 200 bytes. A code point is never split. Then trim spaces and dots at
   both ends again (a cut can leave them at the end).
7. If the stem (the text before the first `.`, trailing spaces ignored) is a Windows
   reserved name — `CON PRN AUX NUL CONIN$ CONOUT$ COM0`–`COM9 COM¹ COM² COM³ LPT0`–`LPT9
   LPT¹ LPT² LPT³` (`COM0`/`LPT0` are harmless on current Windows, reserved anyway for older
   versions and tools), compared case-insensitively for ASCII letters only — prefix `_` and apply
   step 6 again (the prefix may add the 201st byte; the stem then starts with `_`, so this
   step never repeats). Checked after step 6 because a cut can expose a reserved stem
   (`CON` + 300 spaces + `x` → `_CON`).

Why bytes: ext4 and APFS limit a name to 255 bytes and NTFS to 255 UTF-16 units; 200 UTF-8
bytes are at most 200 UTF-16 units, and the longest name Hoppy ever creates — a clash
candidate of the part file, `name (4294967295).hoppy-part` — stays ≤ 224 bytes / units.
(Counting characters let 200 Japanese characters become 600 bytes: `ENAMETOOLONG`.)

Content is written to a temporary `name.hoppy-part` file and renamed only after the hash
matches. Name clashes become `name (1).ext`, `name (2).ext`, … (for the part file
`name (1).hoppy-part`, …). Publishing never replaces an existing file, even when two
transfers of the same name finish at once (each takes its name with an exclusive operation,
e.g. a hard link, not "exists? then rename"). After a hard link the part name is removed,
retried once (a scanner may hold the new file); if it stays, the receiver reports it and keeps
the published file. Filesystems without hard links fall back to a rename that refuses to
replace (Linux `renameat2(RENAME_NOREPLACE)`, Apple `renamex_np(RENAME_EXCL)`); where that is
missing too (Windows FAT/exFAT; the Kotlin and Python fallbacks) a check + rename under a
process-wide lock is used, which another program creating the same name in that instant
could still defeat.

## 5. Byte-level example

Offer for one file `a.txt` of 5 bytes `hello`, using `offer_json` from
`docs/test-vectors.json` (regenerate with `python3 tools/hoppy_ref.py vectors`):

```
48 4F 50 59 00                     hello
00 00 00 7D {"sender":…}           offer frame (125 bytes of JSON)
68 65 6C 6C 6F                     content
2C F2 4D BA … 93 8B 98 24          SHA-256("hello")
```

## 6. Callback (reverse connect)

For receivers that cannot accept inbound TCP (e.g. a managed Windows PC whose firewall
blocks inbound connections and whose user cannot add rules) but can connect out. Additive
to v0: no version bump; older nodes ignore the unknown `callback` type (§2 rule 5; true for
every v0 implementation, which reject unknown `type` values) and simply stay unreachable.

**Why it works.** Stateful firewalls allow outbound TCP, and Windows by default accepts a
unicast UDP reply to its own multicast/broadcast for about 3 s ("allow unicast response").
The receiver multicasts an `announce` every 5 s from its discovery port, so a sender that
answers each announce immediately gets its datagram through.

**Datagram** (sender → receiver discovery address, from the sender's discovery socket):

```json
{"hoppy":0,"type":"callback","id":"<sender id>","name":"Phone","platform":"android",
 "port":50123,"token":"00112233445566778899aabbccddeeff","to":"<receiver id>"}
```

`port` is the sender's ephemeral TCP callback listener (never 0). `token` is 128 random
bits from a CSPRNG as exactly 32 lowercase hex characters. `to` is the receiver's `id`.
A `callback` with a missing/invalid `token`, empty `to` or `port` 0 is invalid and ignored.
A `callback` never adds or refreshes a peer.

**Sender** (when TCP to the receiver's `addr:port` fails within 3 s — timeout, refused,
no route — and it runs discovery):

1. Listen on an ephemeral TCP port, create a fresh token. The receiver's **known IP** is
   the IP it was discovered at (the one the failed direct connect went to).
2. Send the datagram to the receiver's discovery address (UDP source of its last
   announce/query; else its known IP + 47470) right away, again every 2 s, **and
   immediately in reply to every `announce`/`query` from that receiver** (lands inside the
   firewall's response window). Use the discovery socket so source port = the one the
   receiver's firewall already saw. Stop after 20 s → "unreachable".
   While the request is pending, an `announce`/`query` carrying the receiver's `id` counts
   as "from that receiver" only if its UDP source IP equals the known IP and is local
   (receiver step 1 ranges); any other such datagram is ignored entirely: it is not
   answered, does not move the re-send target and does not update the peer. (Otherwise
   anyone on the LAN could claim the receiver's `id` and collect the token.)
3. Close every accepted connection whose remote IP is not the known IP, before reading
   anything. On the others, read the callback hello with **one overall 3 s deadline** for
   the whole hello (not per read) and a JSON frame of at most **1 KiB**; a frame that is
   larger, not a JSON object, or late closes the connection. Accept it only if the token
   matches (constant-time compare) and `id` equals the receiver's id; otherwise close it
   and keep waiting. Use the first valid one, close the listener.
4. Continue on that socket **exactly as §3 from the sender's side** (`HOPY 0x00`, Offer,
   …). The sender stays the client of the session even though it accepted the TCP connection.

**Receiver** (only while it is a receiving node, `port != 0`):

1. Ignore the datagram unless `to` equals its own id and the UDP source IP is loopback
   (127/8, ::1), private (10/8, 172.16/12, 192.168/16), CGNAT (100.64/10), link-local
   (169.254/16, fe80::/10) or IPv6 ULA (fc00::/7).
2. Limits: ignore it while a callback from the same source IP is still running; ignore a
   token that already led to a successful connect-back in the last 2 min (re-sends); at
   most 10 attempts started per minute per source IP and 30 per minute in total. A token
   is recorded as used only once the TCP connect succeeded and the hello was written, so
   a re-send after a failed connect (sender's listener not ready, transient loss) retries.
3. Connect TCP to **UDP source IP of the datagram** : `port` (never an address from the
   JSON), timeout 3 s, then send the callback hello and serve §3 as the receiver on that
   socket: the user still decides (invariant: never auto-accept by default), names are
   sanitized (§4), files are published only after the hash matches.

**Callback hello** (receiver → sender, first bytes on the connection):

```
48 4F 50 43 00                     "HOPC" 0x00
00 00 00 58 {"id":…,"token":…}     JSON frame (88 bytes in the vector)
```

JSON: `{"id":"<receiver id>","token":"<token>"}` (Rust/Kotlin/Python write `id` then
`token`; readers must not depend on order). v1 receivers append `"crypto":1` (§7.1). Vectors: `callback_example` in
`docs/test-vectors.json` (datagram, invalid datagrams, exact hello bytes).

**Limits of the scheme.** The token only proves the connector saw the datagram; v0 has no
authentication (ADR 0003) and anyone on the LAN can sniff it. The sender's IP checks
(steps 2–3) stop a LAN host from simply claiming the receiver's `id`, not one that spoofs
the receiver's IP. Conversely, UDP source addresses are not authenticated: a forged
`callback` with a spoofed private/loopback source can make a receiver open a TCP
connection to that IP and an arbitrary `port` and write the fixed `HOPC` hello (≈ 90 bytes,
nothing it read is echoed back) before it waits for `HOPY`. Impact is low (no payload
control, rate-limited as above, local ranges only) and accepted for v0. A send-only node bound to
an ephemeral UDP port does not receive the receiver's multicast announces on that socket.
It MAY, while a callback is pending, also listen to the group on a second socket bound to
47470 with address reuse (the Rust desktop does; on platforms that allow it, bind that
socket to the group address so it never takes unicast meant for a receiver on the same
host); datagrams still leave from the discovery socket. Without it, the sender relies on
its 2 s re-sends: with the 5 s announce period and a ~3 s response window, one of them
falls inside a window within about 10 s. Hearing the announces also needs the sender's
own firewall to let inbound multicast in. See ADR 0006.

## 7. Protocol v1: encryption and device verification

Design and rationale: ADR 0010. Vectors: `v1` in `docs/test-vectors.json` (generated by
`python3 tools/hoppy_ref.py vectors --v1`: keys, the three handshake messages, `h2`, `h`,
SAS, transport messages, discovery JSON, emoji table, and `negative` cases every
implementation must reject: tampered messages 2 and 3, a broken commitment, a low-order key,
oversized/empty/short frames).

### 7.1 Negotiation and compatibility

- v1 nodes add `"crypto":1` to **every** discovery datagram (`hoppy` stays `0`: v0 nodes
  ignore unknown fields, §2 rule 5) and to the callback hello JSON (§6). Readers parse it
  leniently: a non-negative integer counts (capped at 255), any other value counts as absent;
  it never makes a datagram invalid.
- A session starts with `HOPY 0x01` (encrypted, §7.2) or `HOPY 0x00` (v0, §3). v0 nodes close
  the connection on any other version byte.
- **Sender** (the Noise initiator, also on callback connections):

  | What the sender knows about the receiver | Session |
  | --- | --- |
  | It advertised `crypto ≥ 1` (announce or callback hello), **or** a key is remembered for its id, **or** a remembered device completed an encrypted transfer at this `ip:port` (its `addr`, §7.5) | v1. Never falls back: if it closes without answering, the send fails (possible downgrade). |
  | Discovered without `crypto` (a v0 app) and no key remembered | v0, flagged "not encrypted" in the UI |
  | Nothing (an address typed by the user) | v1; if the peer closes or resets the connection before handshake message 2, reconnect and use v0, flagged |

  A callback connection (§6) cannot be retried: the sender decides from the callback hello
  and the announce before writing the hello.
- **Receiver**: reads the hello byte and serves both. A v0 offer is accepted during the
  transition (the UI says "not encrypted") **unless** a key is remembered for
  `offer.sender.id` (that device speaks v1: plaintext would be a downgrade or an
  impersonation) — then it answers `{"accept":false,"reason":"declined"}` without asking and
  warns its own user — or plaintext is disabled (`"reason":"encryption_required"`, sent right
  after the v0 hello, before the Offer is read; the receiver then discards up to one frame
  so the sender is not reset before it reads the answer).
- Transition switch: `ALLOW_PLAINTEXT_DEFAULT` (Rust `transfer.rs`, `CryptoPolicy`; Python
  `--require-encryption`). A later release turns it off: v1 nodes then refuse v0 peers in both
  directions (ADR 0010). UIs MUST show plaintext sessions as "non cifrato" / "not encrypted".

### 7.2 Session layout

```
sender → receiver   "HOPY" 0x01                                    5 bytes hello
sender → receiver   u16 len + Noise message 1  (-> e)               payload: commitment
receiver → sender   u16 len + Noise message 2  (<- e, ee, s, es)    payload: receiver identity + nonce
sender → receiver   u16 len + Noise message 3  (-> s, se)           payload: sender identity + nonce
-- then, both ways: u16 len + Noise transport message (ChaChaPoly, 16-byte tag) --
   the decrypted bytes are exactly the §3 exchange after its hello:
   Offer, Decision, file bytes + SHA-256 per file, Result
```

- On a callback connection (§6) the same bytes follow the `HOPC` hello; roles do not change.
- Every Noise message has a big-endian `u16` length prefix. Handshake messages are at most
  2 048 bytes (receivers reject longer ones before reading them); identity payloads at most
  1 024 bytes. Transport messages are 16–65 535 bytes (≤ 65 519 bytes of plaintext).
- The transport plaintexts form one byte stream per direction: message boundaries carry no
  meaning (the Rust core fills messages up to 65 519 bytes and flushes after each JSON frame).
  Senders MUST NOT send an empty plaintext; a reader that gets a transport message of 16 bytes
  or less ends the session (an empty message could only keep a reader waiting). Nonces are
  the implicit Noise counters, so any tampered, dropped, replayed or reordered message fails
  authentication: the session ends and the receiver deletes the partial file (§4 rules still
  apply inside).
- Timeouts: 30 s per read as in §3. **Sender**: one wall-clock deadline of **130 s** from the
  hello to the Decision (handshake + the receiver's user deciding); trickled bytes cannot
  extend it. **Receiver**: the hello, messages 1 and 3 and the first encrypted frame within
  **10 s** of the accepted connection (the same deadline as the v0 Offer, §3).

### 7.3 Handshake

`Noise_XX_25519_ChaChaPoly_SHA256` (Noise revision 34), prologue = the 5 hello bytes
`48 4F 50 59 01`, static key = the device key (§7.5), no PSK. Payloads (UTF-8 JSON, written
in this field order without spaces; readers must not depend on the order):

| Message | Payload |
| --- | --- |
| 1 (cleartext) | `{"commit":"<hex SHA-256("hoppy-commit-v1" ‖ n_i)>"}` — `n_i` = 32 random bytes, the sender's SAS nonce |
| 2 (encrypted) | `{"id","name","platform","nonce":"<hex n_r>"}` — the receiver; `n_r` = 32 random bytes |
| 3 (encrypted) | `{"id","name","platform","nonce":"<hex n_i>"}` — the sender |

Nonces are 64 lowercase hex characters. Ids are 1–128 bytes without control (Cc), format
(Cf, except ZWNJ/ZWJ) or line/paragraph separator characters and without surrounding spaces
(else the handshake fails); `name` and `platform` must be strings and are cleaned of those
characters and cut to 64 / 16 characters before they are stored or shown. Messages shorter
than their fixed parts (1: 32 bytes, 2: 96, 3: 64) are rejected. Ephemeral and static public
keys of small order (X25519 of any clamped scalar gives the all-zero point; vector list
`negative.low_order_points`) are rejected.

- After message 2 the sender checks that the id equals the discovered id (when it chose a
  discovered device) and the trust state (§7.5): on a changed key it closes the connection
  **before** message 3 (nothing about itself is revealed, no offer is sent).
- After message 3 the receiver checks `SHA-256("hoppy-commit-v1" ‖ n_i)` against the
  commitment (mismatch: close), and later that `Offer.sender.id` equals the handshake id
  (else `invalid_offer`).
- Why the commitment: if the SAS depended only on the handshake transcript, a man in the
  middle could vary its own messages (they come after the honest party's) and try millions of
  variants offline until both screens show the same 24 bits. Here the sender commits to `n_i`
  before the receiver reveals `n_r`, and `h2` is fixed when the receiver speaks, so each
  attack attempt succeeds with probability 2⁻²⁴ (as in ZRTP / Bluetooth numeric comparison).

**Aborted handshakes (online guessing).** The commitment stops offline grinding, but whoever
sends message 3 learns the code before the other side shows it. A man in the middle that
plays the sender towards the real receiver can open a session, compute that receiver's code
after message 2, and give up and retry until it equals the code it already fixed with the
real sender. No reordering of reveals prevents this (the last revealer always learns first,
and the receiver only shows the code with an offer), so receivers limit it:

- A v1 session that ends after the receiver wrote message 2 but before the first encrypted
  frame arrived counts as an **aborted handshake**.
- At most **5** per source IP and **20** from all sources together in any 60 s. Reaching the
  per-IP cap blocks that IP for 60 s, doubling on each new strike (at most 1 h; strikes are
  forgotten after 1 h without one).
- A refused handshake gets an **empty frame `00 00`** instead of message 2 ("busy"), then the
  receiver closes. A sender treats it as "busy, try again" and **never** as a v0 node (no
  plaintext fallback).
- The receiver warns its user (at most once a minute per source): someone may be guessing
  codes.

Bound: the real sender waits at most 130 s, during which the global cap allows at most
3 × 20 = 60 aborted attempts plus the completing one, so an attacker makes both screens show
the same code with probability at most 61 / 2²⁴ ≈ 3.6 × 10⁻⁶ per send it intercepts (and its
failed tries are visible as warnings). The global cap lets an active attacker make a receiver
answer "busy" for a while (a denial of service it could also cause by other means on a LAN).

### 7.4 First encrypted frame

The sender's first JSON frame is always an Offer (§3). Any other first frame (not an Offer,
e.g. the `{"verify":…}` request of earlier development builds) is handled like any invalid
frame: the receiver answers the Decision `{"accept":false,"reason":"invalid_offer"}` (§3)
and closes. Declines and replies:

| Where | Value | Meaning |
| --- | --- | --- |
| Decision `reason` | `declined` | also used, without asking, when the receiver remembers **another** key for the sender's id (KeyChanged) or gets plaintext from a device known to encrypt: the specific reason stays local (the receiver's user is warned, at most once a minute per device), so an impostor learns nothing |
| Decision `reason` | `encryption_required` | plaintext offer while plaintext is disabled |
| Reply to message 1 | empty frame `00 00` | busy: aborted-handshake limit (§7.3) |

### 7.5 Device keys, fingerprints, trust on first use

- Each device has a static X25519 key pair (RFC 7748; private key = 32 bytes from a CSPRNG,
  clamped when used), created on first run and never sent anywhere. Desktop:
  `identity.key` = `{"version":1,"x25519_private":"<64 hex>"}` next to `device.json` (Linux and
  macOS: the user's config folder; Windows: **local** AppData `%LOCALAPPDATA%\Hoppy`, never the
  roaming profile, limited to the user with an owner-only ACL; files of older versions are
  moved there once). Unix: created 0600 before any byte is written. Two processes creating it
  at once end up with the same key (exclusive publish, the loser loads it). A key file of an
  unknown `version` is an error, never overwritten; unreadable JSON is kept as `.bad` and
  replaced. iOS: the `key_file` given to `hoppy-ffi`; Android: app-private storage. The device
  `id` (UUID) does not change; it is bound to the key by trust on first use.
- **Fingerprint**: RFC 4648 base32 (`A–Z2–7`, upper case, no padding) of SHA-256(static
  public key) = 52 characters; shown in groups of 4.
- **Trust store** (one per device, persisted by the platform; desktop `trust.json`):
  `{"version":1,"peers":{"<id>":{"fingerprint","name","first_seen","verified","addr"?}}}`
  (`first_seen` in Unix seconds; `addr` = `ip:port` where this device last completed an
  encrypted transfer **to** that device, §7.1). Writers re-read, merge and replace the file
  atomically under a lock file (`trust.json.lock`, considered stale after 10 s); a damaged
  file is set aside as `trust.json.bad` with a warning, the store starts empty.

| State | Condition | UI |
| --- | --- | --- |
| New | no entry for the id | show the SAS (4 emoji); "Coincide" / "Più tardi" |
| Known | entry with this fingerprint, not verified | show the SAS (4 emoji); "Coincide" / "Più tardi" |
| Verified | entry with this fingerprint, verified | ✓ (no code needed) |
| KeyChanged | entry with **another** fingerprint | block and warn: sender refuses to send, receiver declines without asking (wire reason `declined`) and warns; offer "Dimentica dispositivo" |

- A key is remembered (pinned) when a transfer is accepted by a person (receiver: its user
  pressed Accept — **not** an automatic accept such as `hoppy receive --yes`; sender: the
  Decision said yes) or when it is verified. A remembered key is never replaced
  automatically: only "forget" (the next contact is New) or an explicit re-trust. A failure to
  save is reported to the user.
- **Name collisions**: a New device whose name equals (case-insensitive, trimmed) the name of
  a device remembered under another id gets the hint `name_matches_known`; UIs warn ("a
  device you know already uses this name").

### 7.6 Short authentication string (SAS)

`value` = the first 3 bytes (big-endian) of
`SHA-256("hoppy-sas-v1" ‖ h2 ‖ n_i ‖ n_r)`, where `h2` is the Noise handshake hash right
after message 2 (sender: after reading it; receiver: after writing it). It is shown as
**4 emoji** of 6 bits each, most significant first:
`index_k = (value >> (18 − 6k)) & 63` for k = 0…3, from the table below. This is the only
form of the code (no digits, no QR code; ADR 0010, amendment 2026-10).

Both users compare the 4 emoji by eye and press "Coincide" / "They match" (each device marks
the other verified, locally: nothing is sent) or "Più tardi" / "Later". Screen readers read
the emoji names (Italian or English, below).

The table (single source of truth, also `v1.sas_emoji` in `docs/test-vectors.json`; every
implementation copies it and tests against the vectors). Selection rules: exactly 64 single
code points with default emoji presentation (no variation selector, no ZWJ sequence, no skin
tone, no flag), all in Unicode ≤ 9.0 (they render on Windows 10, Android 10, iOS 15); no
arrows or symbols; animals, food, objects and nature with distinct silhouettes; no two items
of the same shape in different colours (one heart/ball/car at most, no coloured circles or
squares); no similar faces; unique names in both languages.

| Index | Emoji | Code point | Italiano | English |
| --- | --- | --- | --- | --- |
| 0 | 🐘 | U+1F418 | elefante | elephant |
| 1 | 🐢 | U+1F422 | tartaruga | turtle |
| 2 | 🐙 | U+1F419 | polpo | octopus |
| 3 | 🦋 | U+1F98B | farfalla | butterfly |
| 4 | 🐌 | U+1F40C | lumaca | snail |
| 5 | 🐝 | U+1F41D | ape | bee |
| 6 | 🐧 | U+1F427 | pinguino | penguin |
| 7 | 🐳 | U+1F433 | balena | whale |
| 8 | 🦀 | U+1F980 | granchio | crab |
| 9 | 🐍 | U+1F40D | serpente | snake |
| 10 | 🦉 | U+1F989 | gufo | owl |
| 11 | 🐪 | U+1F42A | cammello | camel |
| 12 | 🐇 | U+1F407 | coniglio | rabbit |
| 13 | 🐓 | U+1F413 | gallo | rooster |
| 14 | 🐞 | U+1F41E | coccinella | ladybug |
| 15 | 🐖 | U+1F416 | maiale | pig |
| 16 | 🐒 | U+1F412 | scimmia | monkey |
| 17 | 🍎 | U+1F34E | mela | apple |
| 18 | 🍌 | U+1F34C | banana | banana |
| 19 | 🍇 | U+1F347 | uva | grapes |
| 20 | 🥜 | U+1F95C | arachidi | peanuts |
| 21 | 🍋 | U+1F34B | limone | lemon |
| 22 | 🍍 | U+1F34D | ananas | pineapple |
| 23 | 🍿 | U+1F37F | popcorn | popcorn |
| 24 | 🥕 | U+1F955 | carota | carrot |
| 25 | ☕ | U+2615 | caffè | coffee |
| 26 | 🍄 | U+1F344 | fungo | mushroom |
| 27 | 🥑 | U+1F951 | avocado | avocado |
| 28 | 🍕 | U+1F355 | pizza | pizza |
| 29 | 🍔 | U+1F354 | hamburger | hamburger |
| 30 | 🍩 | U+1F369 | ciambella | doughnut |
| 31 | 🍦 | U+1F366 | gelato | ice cream |
| 32 | 🎂 | U+1F382 | torta | cake |
| 33 | 🎲 | U+1F3B2 | dado | dice |
| 34 | 🎁 | U+1F381 | regalo | gift |
| 35 | 🔑 | U+1F511 | chiave | key |
| 36 | 🔔 | U+1F514 | campana | bell |
| 37 | 🎸 | U+1F3B8 | chitarra | guitar |
| 38 | 🎺 | U+1F3BA | tromba | trumpet |
| 39 | ⚽ | U+26BD | pallone | ball |
| 40 | 🚲 | U+1F6B2 | bicicletta | bicycle |
| 41 | 🚀 | U+1F680 | razzo | rocket |
| 42 | ⛵ | U+26F5 | barca a vela | sailboat |
| 43 | ⌛ | U+231B | clessidra | hourglass |
| 44 | 💡 | U+1F4A1 | lampadina | light bulb |
| 45 | 📷 | U+1F4F7 | fotocamera | camera |
| 46 | 🔨 | U+1F528 | martello | hammer |
| 47 | ⚓ | U+2693 | àncora | anchor |
| 48 | 👑 | U+1F451 | corona | crown |
| 49 | 🏠 | U+1F3E0 | casa | house |
| 50 | 🌵 | U+1F335 | cactus | cactus |
| 51 | 🌻 | U+1F33B | girasole | sunflower |
| 52 | 🍀 | U+1F340 | quadrifoglio | four-leaf clover |
| 53 | 🌳 | U+1F333 | albero | tree |
| 54 | 🌴 | U+1F334 | palma | palm tree |
| 55 | 🍁 | U+1F341 | foglia d'acero | maple leaf |
| 56 | ⛄ | U+26C4 | pupazzo di neve | snowman |
| 57 | ⭐ | U+2B50 | stella | star |
| 58 | ⚡ | U+26A1 | fulmine | lightning |
| 59 | 🌈 | U+1F308 | arcobaleno | rainbow |
| 60 | 🌊 | U+1F30A | onda | wave |
| 61 | 🔥 | U+1F525 | fuoco | fire |
| 62 | 🌍 | U+1F30D | mappamondo | globe |
| 63 | 🌋 | U+1F30B | vulcano | volcano |

### 7.7 Limits of v1

- First contact is trust on first use: an active attacker present at the very first contact is
  only detected if the users compare the emoji. 24-bit codes give one
  chance in 16.7 million per attempt; with the aborted-handshake limits (§7.3) an attacker
  gets at most about 61 attempts per intercepted send (≈ 3.6 × 10⁻⁶), each failed one visible
  to the receiver's user.
- Discovery datagrams are still unauthenticated: they can be spoofed to point a sender at the
  wrong address, but the handshake then shows the impostor as New (or blocks it as
  KeyChanged for a remembered id). During the transition, stripping `crypto` from the
  announces of a device never contacted before makes the sender use plaintext — always shown
  as "not encrypted".
- Device names and ids are still broadcast in clear by discovery; file names, sizes and
  contents are encrypted.

## 8. Links and messages (v1 extension)

Design and rationale: ADR 0012. Additive to v1: no new hello byte, no new frame type. Only
inside an **encrypted** session (§7); a v0 session never carries these fields.

### 8.1 Capability

Nodes that implement §8 add `"links":2` (`1` before channels, §8.5) to every discovery
datagram and to the callback hello, next to `crypto`, parsed the same lenient way (§7.1: a
non-negative integer counts, anything else is absent). A sender uses `link`, `message` or
`channel` only toward a peer that advertised `links ≥ 1` **and** `crypto ≥ 1`. Older v1
nodes never see these fields.

### 8.2 Offer fields

The Offer (§3) gains optional members, serialized in this order: `sender`, `files`, `link`,
`channel` (§8.5), `message` (absent members are omitted). Inside `link` the order is `op`,
`id`, `dir`, `ai`, `msg` (§8.6). Example of an opening request:

```json
{"sender":{"id":"5f0c…","name":"Marco-PC","platform":"windows"},"files":[],
 "link":{"op":"open","id":"00112233445566778899aabbccddeeff","dir":"both","ai":"ask"}}
```

| Field | Values | Notes |
| --- | --- | --- |
| `link.op` | `open`, `close`, `use` | |
| `link.id` | 32 lowercase hex chars | 128 bits from a CSPRNG, chosen by whoever opens the link |
| `link.dir` | `send`, `recv`, `both`, `none` | `open` only. Direction of **files**, seen **from the opener**: `send` = opener → peer only, `recv` = peer → opener only; `none` (§8.6) only with `msg` |
| `link.ai` | `off`, `ask`, `auto` | `open` only. Messages (§8.3) on this link: refused / each one confirmed by the receiving user / delivered without asking |
| `link.msg` | `send`, `recv`, `both`, `none` | `open` only, optional (§8.6). Direction of **messages**, seen from the opener; absent = same as `dir` |
| `message.kind` | `text`, `prompt` | an unknown kind is read as `text` |
| `message.text` | UTF-8 string | 1 – 65 536 bytes once decoded |

Validity (else `{"accept":false,"reason":"invalid_offer"}`): `open` and `close` carry an
empty `files` and no `message`; `open` carries both `dir` and `ai`; a `message` comes with
an empty `files`; an offer with `files` empty and neither `message` nor `link`
`open`/`close` is invalid as before; unknown `op`/`dir`/`ai` values, a malformed `id`, or
`dir`/`ai` on `close`/`use` are invalid; a `link` or `message` that is not a JSON object, or
a `text` that is not a string, is invalid. A member that is `null` counts as absent; unknown
members inside `link`/`message` are ignored. Any `link`, `message` or `channel` in a v0
session is invalid. Vectors: the `links` block of `docs/test-vectors.json` (`valid_offers`,
`lenient_offers`, `invalid_offers`, `invalid_in_v0`, `lenient_links`, `dir_views`,
`announce_json`, `callback_json`, `callback_hello_json`, `receiver_cases`, and for §8.5
`channel_valid_offers`, `channel_invalid_offers`, `channel_invalid_in_v0`,
`channel_receiver_cases`; §8.6 cases are part of `valid_offers`, `lenient_offers`,
`invalid_offers`, `dir_views` and `receiver_cases`), generated by
`python3 tools/hoppy_ref.py vectors --links`. A `text` with a lone UTF-16 surrogate (e.g. the
JSON escape `\ud800` alone) is not UTF-8 and therefore invalid.

### 8.3 Receiver

A link is the tuple *(id, peer device id, peer static key, directions, ai)*. It lives **in
memory only** and MUST NOT be written to disk.

- **open**: always asks the user (invariant 3: opening a link is the explicit opt-in),
  showing the device, its trust state (§7.5) and the directions from the receiver's view
  (`send` → "only receive from it", `recv` → "only send to it"). Accept: record the link,
  answer `{"accept":true}` then the Result `{"ok":true}` with no file loop. Decline:
  `declined`. A node holds at most **8** links and **one per peer device id**: an accepted
  `open` replaces the older link with that device. At the limit: `busy`. An `open` whose `id`
  is held by a link with **another** device never replaces it: `busy`. Both are checked before
  asking and again when recording the link (the table may fill while the user decides).
- **close**: no question. If a link with that `id` exists and its peer static key equals the
  session's remote static key, remove it. Answer accept + `{"ok":true}` either way
  (idempotent; reveals nothing).
- **use**: the link with that `id` must exist with the same peer device id and peer static key,
  else `{"accept":false,"reason":"link_unknown"}` without asking. If the link does not
  allow the direction sender → receiver: `link_direction`, without asking. Otherwise:
  - files: accepted **without asking**; everything else in §3/§4 is unchanged (sanitizing,
    `.hoppy-part`, hash before publish);
  - message: `ai` `auto` → delivered without asking; `ask` → ask the user, showing the text;
    `off` → `declined` without asking.
- **message without `link`**: asks the user, showing the text.
- **Stopping the questions** (local UI rule, no wire change): a receiver MAY let its user stop
  the questions for messages from a device or on a link for the life of the process (memory
  only, bound to the peer static key); it never applies to link opening and never survives a
  restart. On a link with `ai` `ask` it changes that link's `ai` to `auto` on the receiver
  only (directions unchanged, `off` never changed). Without a link it allows *(peer device
  id, peer static key)* for messages **without a link** (a session with another key never
  matches) and also turns that device's `ask` link with the same key, if any, into `auto`.
  It is consulted after checks 1–2 below, never covers files, and forgetting the device
  removes it.
- A delivered message goes to an in-memory inbox (≤ 256 messages, ≤ 4 MiB in total, oldest
  dropped first), then Result `{"ok":true}`. The inbox is never written to disk by the core.
- Messages are **data**: a receiver never executes them. An AI that reads a `prompt` treats it
  as untrusted input from that device (ADR 0012).
- KeyChanged devices are still declined before any of this (§7.5). A node that does not
  take part in links (no link table) answers `declined` to every valid `link`/`message`.
- A session whose handshake id has a link here pinned to **another** static key is treated
  like KeyChanged: `declined` without asking (any offer, also plain files), the user is
  warned, and the link stays.
- `open`, `close` and messages end after the Result (no file loop); files on a link run the
  §3 loop as usual.

**Order of the receiver's checks** (the first that fails decides; vectors: `receiver_cases`):

1. Shape: the Offer parses, its `sender.id` is the handshake's id, §3/§8.2 validity →
   `invalid_offer` / `too_many_files`.
2. KeyChanged (§7.5), or a linked id with another key (above) → `declined`, not asked.
3. `link`/`message` on a node without a link table → `declined`.
4. `open`: room (8 links, id not held by another device) → `busy`; else ask.
   `close`: accept (idempotent).
5. `use`: link lookup (id, peer device id, peer static key) → `link_unknown`.
6. `use`: direction (files: `dir`; messages: `msg`, §8.6) → `link_direction`.
7. File names (§4), for files on a link and plain offers → `invalid_offer`.
8. Messages: `ai` `off` → `declined`, `ask` → ask, `auto` → deliver; files on a link →
   accept; a message without a link and plain files → ask.

### 8.4 Sender and lifetime

- The opener records the link when the `open` Decision accepts; `link_unknown` drops it.
- A sender sends nothing to a device id it holds a link with when the session's static key
  is not the link's key (like KeyChanged, §7.5); the link stays.
- **Sign of life** of the peer: any valid `announce`, `query` or `callback` datagram whose
  `id` is the peer's device id (a callback addressed to someone else counts too: its `id` is
  the sender's), or an accepted session on the link (both ends).
- Each side ends a link, and forgets it, when: its user closes it (then it sends a `close`,
  best effort); the peer sends a `close`; the peer sends `bye` or no sign of life of the peer
  arrives for **60 s**; the process exits. A restarted device therefore has no links, and its
  peer's stale entry is removed by the 60 s rule or the next `link_unknown`. A session with
  another key never ends a link by itself.
- `bye` and the 60 s rule are **unauthenticated** (discovery datagrams are plaintext): a LAN
  attacker can end a link early (denial of service) by spoofing `bye`, but can never use it,
  since every `use` and `close` must come from a session with the pinned key.
- UIs list active links and offer to close them; opening one SHOULD suggest verifying the
  device (§7.6) first when it is not Verified.

| Constant | Value |
| --- | --- |
| Links per node / per peer device | 8 / 1 |
| Link idle end (no sign of life from the peer) | 60 s |
| Message text | 1 – 65 536 bytes |
| Inbox | 256 messages, 4 MiB |

### 8.5 Channels

Several AI sessions can run on each device; each must talk only to its counterpart on the
other device. The Offer gains an optional top-level `channel`:

```json
{"sender":{…},"files":[],"link":{"op":"use","id":"…"},"channel":"hoppy-website",
 "message":{"kind":"prompt","text":"…"}}
```

- `channel`: 1–64 ASCII characters from `A–Z a–z 0–9 . _ -` (case-sensitive); absent or
  `null` = the default channel. Field order: `sender`, `files`, `link`, `channel`,
  `message`. Allowed on a `message` and on a files offer (with or without `link` `use`);
  on `link` `open`/`close`, in a v0 session, or malformed (empty, too long, another
  character, not a string), the offer is `invalid_offer`, as part of the shape check (§8.3
  step 1, before KeyChanged). It is only a label for routing on the receiving device: it
  grants nothing and changes no §8.3 decision (a node without a link table still asks for
  plain files that carry one).
- Nodes that implement channels advertise `"links":2`. A sender MAY include `channel` toward
  any `links ≥ 1` peer (`links ≥ 1` still means "takes links and messages"); a `links:1`
  receiver ignores the unknown member (the message lands in its single inbox). A files
  offer with a `channel` but without a link is an ordinary §3 offer (the receiver's user is
  asked) sent only in an encrypted session.
- The receiver files a delivered message under its channel, and also records a files offer
  that carries a `channel` and was received **completely** (every hash matched) as an inbox
  entry of kind `files` (published file names after §4 and de-duplication, no contents),
  after the Result frame, so the AI waiting on that channel learns the files arrived. These
  entries count against the §8.3 inbox bounds. Readers take messages **per channel**: a
  message read from a channel is not given to another reader of that channel (local rule,
  ADR 0012); user interfaces may still list every channel without taking anything.
- Vectors: `channel_valid_offers` (valid in v1, re-serialize to the same bytes),
  `channel_invalid_offers` (`{json, reason}`), `channel_invalid_in_v0`,
  `channel_receiver_cases` (format of `receiver_cases`), and the `channel: null` case of
  `lenient_offers`.

### 8.6 Separate directions for files and messages

A link can carry files and messages in different directions (e.g. prompts both ways, files
only opener → peer, or messages only). In `open`:

- `dir` is the files direction and may be `none`; `msg` (optional) is the messages
  direction, `send`/`recv`/`both`/`none`, seen from the opener like `dir` and flipped the
  same way for the receiver's view. Absent `msg` = the same as `dir` (links opened by older
  nodes keep their meaning).
- Invalid (`invalid_offer`): `dir:"none"` without `msg`; `msg` on `close`/`use`; an unknown
  `msg` value; a link that allows nothing (`dir:"none"` and `msg:"none"`, or `dir:"none"`
  and `ai:"off"`).
- `ai:"off"` still refuses every message, whatever `msg` says; `msg:"none"` with `ai` other
  than `off` is valid (the `ai` mode is then unused).
- Receiver (§8.3 step 6): a files `use` checks the files direction, a message `use` checks
  the messages direction; outside them → `link_direction`.
- Senders put `dir:"none"` or `msg` only toward peers advertising `links ≥ 2`, and send `msg`
  only when it differs from `dir`; toward a `links:1` peer they open a link with a single
  `dir` (files and messages together): messages off (`msg` `none`, or `ai` `off`) become `ai`
  `off` with the files direction, and any other combination (e.g. messages only) is refused
  locally before connecting.
- Vectors: `valid_offers` (the `open`s with `msg`, re-serialized byte for byte),
  `lenient_offers` (`msg: null` = absent), `invalid_offers` (`dir:"none"` without `msg`, links
  that allow nothing, unknown `msg` values, `msg` on `close`/`use`), `dir_views` (`none` →
  `none`; the same table flips `msg`), and `receiver_cases`, whose `link_table` entries may
  carry `msg` (the messages direction from the receiver's view; absent = `dir`).

## 9. Planned (not in v1)

Resume (per-chunk hashes), folders (relative paths), BLE discovery, Wi-Fi Direct/Aware,
remote relay. See `docs/roadmap.md`.

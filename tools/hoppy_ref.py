#!/usr/bin/env python3
"""Hoppy protocol reference implementation, v0 + v1 (stdlib only).

Independent second implementation of docs/protocol.md, used to:
  * check conformance of the Rust core and the Android app (interop tests),
  * debug real devices from any machine with Python 3.9+.

v1 (spec §7) is implemented from scratch here: X25519 (RFC 7748), ChaCha20-Poly1305
(RFC 8439), HMAC/HKDF over hashlib, Noise_XX_25519_ChaChaPoly_SHA256 and the SAS (4 emoji).
Pure Python is slow (~1 MB/s encrypted): use small files.

Usage:
  hoppy_ref.py selftest                    run docs/test-vectors.json + RFC vectors
  hoppy_ref.py peers [--wait 3]            list nearby devices
  hoppy_ref.py receive DIR [--port P]      accept everything into DIR (trusted LAN only);
                                           also answers callback requests (spec §6).
  hoppy_ref.py send HOST[:PORT] FILE...    send files; falls back to a callback if the
                                           TCP connect fails (--no-direct: callback only)
  hoppy_ref.py abort-handshakes HOST:PORT N   play a code-guessing attacker (spec §7.3): N v1
                                           handshakes abandoned after message 2; prints how
                                           many were answered and how many refused ("busy")
  hoppy_ref.py vectors [--v1|--links]      print the byte-level example of spec §5, or
                                           the deterministic v1 / links vectors as JSON
  hoppy_ref.py link-open HOST[:PORT] [--dir both] [--msg both] [--ai ask]
                                           open a link (spec §8; --dir files, --msg messages,
                                           §8.6); prints its id as JSON
  hoppy_ref.py link-close HOST[:PORT] ID   close a link
  hoppy_ref.py msg HOST[:PORT] TEXT [--link ID] [--kind prompt] [--channel NAME]
                                           send a text message (spec §8; channel §8.5)
  hoppy_ref.py send ... --channel NAME     files on a channel (spec §8.5; encrypted only)
  hoppy_ref.py send ... --link ID          send files on a link (no question on the peer); this
                                           one-shot tool keeps no link table, so it does not
                                           check that the peer still has the link's pinned key
                                           (the receiver does: another key is declined)
Common options: --v0 behaves exactly like a v0 (old) node: no encryption, no `crypto`
field; --key FILE / --trust FILE keep the device key / trust store (default: in memory);
--require-encryption refuses plaintext; --no-links behaves like a v1 node without links
(spec §8). `receive --accept-links --accept-messages` accepts link openings and messages that
would ask a person (tests only); otherwise they are declined. Sender commands print one JSON
object; receivers print one JSON line per link/message event.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import ipaddress
import json
import os
import select
import socket
import struct
import sys
import threading
import time
import unicodedata
import uuid
from pathlib import Path

MAGIC = b"HOPY"
CALLBACK_MAGIC = b"HOPC"
VERSION = 0
VERSION_V1 = 1  # hello byte of an encrypted session (spec §7.2)
CRYPTO_VERSION = 1  # `crypto` field of v1 datagrams / callback hellos
LINKS_VERSION = 2  # `links` field of nodes with links, messages and channels (spec §8.1, §8.5)
MIN_LINKS_VERSION = 1  # `links` value from which a peer takes links and messages (spec §8.1)
MAX_CHANNEL_LEN = 64  # spec §8.5
MAX_LINKS = 8  # per node; one per peer device (spec §8.3)
LINK_IDLE = 60.0  # a link ends after this long without a datagram from the peer (§8.4)
MIN_MESSAGE_BYTES, MAX_MESSAGE_BYTES = 1, 65_536
INBOX_MAX_MESSAGES, INBOX_MAX_BYTES = 256, 4 << 20
DISCOVERY_PORT = 47470
TRANSFER_PORT = 47471
MCAST = "239.255.72.80"
MAX_FRAME = 1 << 20
MAX_FILES = 10_000
MAX_PEERS = 256  # spec §2 rule 7: peers listed at once, least recently heard unprotected one dropped first
MAX_PEERS_PER_IP = 4  # spec §2 rule 7: distinct ids listed per source IP (IPv4-mapped = IPv4)
CHUNK = 256 * 1024
# Callback (spec §6); same values as Rust/Kotlin.
DIRECT_CONNECT_TIMEOUT = 3.0
CALLBACK_WINDOW = 20.0
CALLBACK_RESEND = 2.0
CALLBACK_CONNECT_TIMEOUT = 3.0
CALLBACK_HELLO_TIMEOUT = 3.0  # one deadline for the whole hello, not per read
MAX_CALLBACK_HELLO_FRAME = 1024
MAX_CALLBACKS_PER_MINUTE = 10  # per source IP
MAX_CALLBACKS_PER_MINUTE_TOTAL = 30
TOKEN_MEMORY = 120.0
ROOT = Path(__file__).resolve().parent.parent
# Spec §4 step 7: Windows device names (superscript ¹ ² ³ too), compared ASCII case-insensitively.
RESERVED = {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$",
            *(f"{d}{i}" for d in ("COM", "LPT") for i in (*"0123456789", "\u00b9", "\u00b2", "\u00b3"))}
MAX_NAME_BYTES = 200  # spec §4: sanitized names, in UTF-8 bytes
MAX_EXT_BYTES = 20
MAX_OFFER_BYTES = (1 << 53) - 1  # spec §3: largest file size and offer total


# ---------------------------------------------------------------- framing
def read_exact(sock: socket.socket, n: int, deadline: float | None = None) -> bytes:
    """Reads n bytes; with a `deadline` (time.monotonic()) the whole read must finish by then."""
    buf = bytearray()
    while len(buf) < n:
        if deadline is not None:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError("read deadline passed")
            sock.settimeout(left)
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("connection closed")
        buf += chunk
    return bytes(buf)


def write_json(sock: socket.socket, obj: dict) -> None:
    body = json.dumps(obj, separators=(",", ":"), ensure_ascii=False).encode()
    if len(body) > MAX_FRAME:
        raise ValueError("frame too large")
    sock.sendall(struct.pack(">I", len(body)) + body)


def read_json(sock: socket.socket, max_len: int = MAX_FRAME, deadline: float | None = None) -> dict:
    (n,) = struct.unpack(">I", read_exact(sock, 4, deadline))
    if n > max_len:
        raise ValueError(f"frame of {n} bytes exceeds limit")
    obj = json.loads(read_exact(sock, n, deadline))
    if not isinstance(obj, dict):
        raise ValueError("frame is not a JSON object")
    return obj


# ---------------------------------------------------------------- v1 crypto primitives
# Pure Python, constant time NOT guaranteed: a reference/test tool, not for production.
P25519 = 2**255 - 19


def x25519(k: bytes, u: bytes) -> bytes:
    """RFC 7748 §5 X25519 (Montgomery ladder)."""
    kb = bytearray(k)
    kb[0] &= 248
    kb[31] &= 127
    kb[31] |= 64
    scalar = int.from_bytes(kb, "little")
    x1 = int.from_bytes(u, "little") & ((1 << 255) - 1)
    x2, z2, x3, z3, swap, p = 1, 0, x1, 1, 0, P25519
    for t in range(254, -1, -1):
        bit = (scalar >> t) & 1
        if swap ^ bit:
            x2, x3, z2, z3 = x3, x2, z3, z2
        swap = bit
        a, b = (x2 + z2) % p, (x2 - z2) % p
        aa, bb = a * a % p, b * b % p
        e = (aa - bb) % p
        c, d = (x3 + z3) % p, (x3 - z3) % p
        da, cb = d * a % p, c * b % p
        x3, z3 = (da + cb) ** 2 % p, x1 * (da - cb) ** 2 % p
        x2, z2 = aa * bb % p, e * (aa + 121665 * e) % p
    if swap:
        x2, z2 = x3, z3
    return (x2 * pow(z2, p - 2, p) % p).to_bytes(32, "little")


def x25519_public(private: bytes) -> bytes:
    return x25519(private, (9).to_bytes(32, "little"))


M32 = 0xFFFFFFFF


def _chacha_block(key_words: tuple, counter: int, nonce_words: tuple) -> bytes:
    """RFC 8439 §2.3 block function."""
    init = (0x61707865, 0x3320646E, 0x79622D32, 0x6B206574, *key_words, counter & M32, *nonce_words)
    x = list(init)
    for _ in range(10):
        for a, b, c, d in ((0, 4, 8, 12), (1, 5, 9, 13), (2, 6, 10, 14), (3, 7, 11, 15),
                           (0, 5, 10, 15), (1, 6, 11, 12), (2, 7, 8, 13), (3, 4, 9, 14)):
            xa, xb, xc, xd = x[a], x[b], x[c], x[d]
            xa = (xa + xb) & M32; xd ^= xa; xd = ((xd << 16) | (xd >> 16)) & M32
            xc = (xc + xd) & M32; xb ^= xc; xb = ((xb << 12) | (xb >> 20)) & M32
            xa = (xa + xb) & M32; xd ^= xa; xd = ((xd << 8) | (xd >> 24)) & M32
            xc = (xc + xd) & M32; xb ^= xc; xb = ((xb << 7) | (xb >> 25)) & M32
            x[a], x[b], x[c], x[d] = xa, xb, xc, xd
    return struct.pack("<16I", *((x[i] + init[i]) & M32 for i in range(16)))


def chacha20(key: bytes, counter: int, nonce: bytes, data: bytes) -> bytes:
    """RFC 8439 §2.4 encryption (XOR with the key stream starting at block `counter`)."""
    if not data:
        return b""
    kw, nw = struct.unpack("<8I", key), struct.unpack("<3I", nonce)
    blocks = (len(data) + 63) // 64
    stream = b"".join(_chacha_block(kw, counter + i, nw) for i in range(blocks))[: len(data)]
    return (int.from_bytes(data, "little") ^ int.from_bytes(stream, "little")).to_bytes(len(data), "little")


def poly1305(key: bytes, msg: bytes) -> bytes:
    """RFC 8439 §2.5."""
    r = int.from_bytes(key[:16], "little") & 0x0FFFFFFC0FFFFFFC0FFFFFFC0FFFFFFF
    s = int.from_bytes(key[16:32], "little")
    p, acc = (1 << 130) - 5, 0
    for i in range(0, len(msg), 16):
        acc = (acc + int.from_bytes(msg[i:i + 16] + b"\x01", "little")) * r % p
    return ((acc + s) & ((1 << 128) - 1)).to_bytes(16, "little")


def _aead_mac_data(aad: bytes, ct: bytes) -> bytes:
    pad = lambda b: b"\x00" * (-len(b) % 16)  # noqa: E731
    return aad + pad(aad) + ct + pad(ct) + struct.pack("<QQ", len(aad), len(ct))


def aead_encrypt(key: bytes, nonce: bytes, aad: bytes, plaintext: bytes) -> bytes:
    """RFC 8439 §2.8 AEAD_CHACHA20_POLY1305: ciphertext ‖ 16-byte tag."""
    otk = chacha20(key, 0, nonce, b"\x00" * 32)
    ct = chacha20(key, 1, nonce, plaintext)
    return ct + poly1305(otk, _aead_mac_data(aad, ct))


def aead_decrypt(key: bytes, nonce: bytes, aad: bytes, sealed: bytes) -> bytes:
    if len(sealed) < 16:
        raise ValueError("ciphertext too short")
    ct, tag = sealed[:-16], sealed[-16:]
    otk = chacha20(key, 0, nonce, b"\x00" * 32)
    if not hmac.compare_digest(poly1305(otk, _aead_mac_data(aad, ct)), tag):
        raise ValueError("authentication failed (tampered or corrupted data)")
    return chacha20(key, 1, nonce, ct)


def hmac_sha256(key: bytes, data: bytes) -> bytes:
    return hmac.new(key, data, hashlib.sha256).digest()


def hkdf_rfc5869(salt: bytes, ikm: bytes, info: bytes, length: int) -> bytes:
    prk = hmac_sha256(salt or b"\x00" * 32, ikm)
    out, block, i = b"", b"", 1
    while len(out) < length:
        block = hmac_sha256(prk, block + info + bytes([i]))
        out += block
        i += 1
    return out[:length]


# ---------------------------------------------------------------- Noise XX (spec §7.3)
NOISE_NAME = b"Noise_XX_25519_ChaChaPoly_SHA256"
MAX_NOISE_MESSAGE = 65535
MAX_PLAINTEXT = MAX_NOISE_MESSAGE - 16
MAX_HANDSHAKE_MESSAGE = 2048
PROLOGUE = MAGIC + bytes([VERSION_V1])
SESSION_DEADLINE = 130.0  # sender: handshake + Decision, one wall-clock deadline (§7.3)
RECEIVER_HANDSHAKE_DEADLINE = 10.0  # receiver: hello + first v0 Offer, or v1 messages 1, 3 + first frame
MAX_ABORTS_PER_IP = 5  # aborted handshakes per source IP in any 60 s (§7.3)
MAX_ABORTS_TOTAL = 20  # ... from all sources together
MAX_NAME_CHARS, MAX_PLATFORM_CHARS, MAX_ID_BYTES = 64, 16, 128


def is_low_order(public: bytes) -> bool:
    """Spec §7.3: a small-order X25519 point (any clamped scalar maps it to zero)."""
    return len(public) != 32 or x25519(b"\x5a" * 32, public) == b"\x00" * 32


def _noise_nonce(n: int) -> bytes:
    return b"\x00" * 4 + struct.pack("<Q", n)


class CipherState:
    def __init__(self, key: bytes | None = None) -> None:
        self.k, self.n = key, 0

    def encrypt(self, ad: bytes, pt: bytes) -> bytes:
        if self.k is None:
            return pt
        ct = aead_encrypt(self.k, _noise_nonce(self.n), ad, pt)
        self.n += 1
        return ct

    def decrypt(self, ad: bytes, ct: bytes) -> bytes:
        if self.k is None:
            return ct
        pt = aead_decrypt(self.k, _noise_nonce(self.n), ad, ct)
        self.n += 1
        return pt


def _hkdf2(ck: bytes, ikm: bytes) -> tuple[bytes, bytes]:
    temp = hmac_sha256(ck, ikm)
    o1 = hmac_sha256(temp, b"\x01")
    return o1, hmac_sha256(temp, o1 + b"\x02")


class NoiseXX:
    """One side of Noise_XX_25519_ChaChaPoly_SHA256 (Noise specification rev. 34, sections 5 and 7.4)."""

    def __init__(self, initiator: bool, static_private: bytes, ephemeral_private: bytes | None = None) -> None:
        self.initiator = initiator
        self.s = static_private
        self.s_pub = x25519_public(static_private)
        self.e = ephemeral_private or os.urandom(32)
        self.e_pub = x25519_public(self.e)
        self.h = NOISE_NAME  # exactly HASHLEN bytes: used as is
        self.ck = self.h
        self.cs = CipherState()
        self.re = self.rs = None
        self.mix_hash(PROLOGUE)

    def mix_hash(self, data: bytes) -> None:
        self.h = hashlib.sha256(self.h + data).digest()

    def mix_key(self, ikm: bytes) -> None:
        self.ck, temp = _hkdf2(self.ck, ikm)
        self.cs = CipherState(temp)

    def enc_hash(self, pt: bytes) -> bytes:
        ct = self.cs.encrypt(self.h, pt)
        self.mix_hash(ct)
        return ct

    def dec_hash(self, ct: bytes) -> bytes:
        pt = self.cs.decrypt(self.h, ct)
        self.mix_hash(ct)
        return pt

    def _key_len(self) -> int:
        return 48 if self.cs.k is not None else 32

    # -> e
    def write_msg1(self, payload: bytes) -> bytes:
        self.mix_hash(self.e_pub)
        return self.e_pub + self.enc_hash(payload)

    def read_msg1(self, msg: bytes) -> bytes:
        if len(msg) < 32 or is_low_order(msg[:32]):
            raise ValueError("bad handshake message 1")
        self.re = msg[:32]
        self.mix_hash(self.re)
        return self.dec_hash(msg[32:])

    # <- e, ee, s, es
    def write_msg2(self, payload: bytes) -> bytes:
        self.mix_hash(self.e_pub)
        self.mix_key(x25519(self.e, self.re))
        enc_s = self.enc_hash(self.s_pub)
        self.mix_key(x25519(self.s, self.re))
        return self.e_pub + enc_s + self.enc_hash(payload)

    def read_msg2(self, msg: bytes) -> bytes:
        if len(msg) < 32 + 48 + 16 or is_low_order(msg[:32]):
            raise ValueError("bad handshake message 2")
        self.re = msg[:32]
        self.mix_hash(self.re)
        self.mix_key(x25519(self.e, self.re))
        self.rs = self.dec_hash(msg[32:80])
        if is_low_order(self.rs):
            raise ValueError("low-order static key")
        self.mix_key(x25519(self.e, self.rs))
        return self.dec_hash(msg[80:])

    # -> s, se
    def write_msg3(self, payload: bytes) -> bytes:
        enc_s = self.enc_hash(self.s_pub)
        self.mix_key(x25519(self.s, self.re))
        return enc_s + self.enc_hash(payload)

    def read_msg3(self, msg: bytes) -> bytes:
        if len(msg) < 48 + 16:
            raise ValueError("bad handshake message 3")
        self.rs = self.dec_hash(msg[:48])
        if is_low_order(self.rs):
            raise ValueError("low-order static key")
        self.mix_key(x25519(self.e, self.rs))
        return self.dec_hash(msg[48:])

    def split(self) -> tuple[CipherState, CipherState]:
        """(send, receive) cipher states for this side."""
        k1, k2 = _hkdf2(self.ck, b"")
        c1, c2 = CipherState(k1), CipherState(k2)
        return (c1, c2) if self.initiator else (c2, c1)


# ---------------------------------------------------------------- v1 identity, SAS
BASE32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
# Spec §7.6 table (same as docs/test-vectors.json "v1.sas_emoji"; selftest compares).
SAS_EMOJI = [
    ("🐘", "elefante", "elephant"), ("🐢", "tartaruga", "turtle"), ("🐙", "polpo", "octopus"),
    ("🦋", "farfalla", "butterfly"), ("🐌", "lumaca", "snail"), ("🐝", "ape", "bee"),
    ("🐧", "pinguino", "penguin"), ("🐳", "balena", "whale"), ("🦀", "granchio", "crab"),
    ("🐍", "serpente", "snake"), ("🦉", "gufo", "owl"), ("🐪", "cammello", "camel"),
    ("🐇", "coniglio", "rabbit"), ("🐓", "gallo", "rooster"), ("🐞", "coccinella", "ladybug"),
    ("🐖", "maiale", "pig"), ("🐒", "scimmia", "monkey"), ("🍎", "mela", "apple"),
    ("🍌", "banana", "banana"), ("🍇", "uva", "grapes"), ("🥜", "arachidi", "peanuts"),
    ("🍋", "limone", "lemon"), ("🍍", "ananas", "pineapple"), ("🍿", "popcorn", "popcorn"),
    ("🥕", "carota", "carrot"), ("☕", "caffè", "coffee"), ("🍄", "fungo", "mushroom"),
    ("🥑", "avocado", "avocado"), ("🍕", "pizza", "pizza"), ("🍔", "hamburger", "hamburger"),
    ("🍩", "ciambella", "doughnut"), ("🍦", "gelato", "ice cream"), ("🎂", "torta", "cake"),
    ("🎲", "dado", "dice"), ("🎁", "regalo", "gift"), ("🔑", "chiave", "key"),
    ("🔔", "campana", "bell"), ("🎸", "chitarra", "guitar"), ("🎺", "tromba", "trumpet"),
    ("⚽", "pallone", "ball"), ("🚲", "bicicletta", "bicycle"), ("🚀", "razzo", "rocket"),
    ("⛵", "barca a vela", "sailboat"), ("⌛", "clessidra", "hourglass"), ("💡", "lampadina", "light bulb"),
    ("📷", "fotocamera", "camera"), ("🔨", "martello", "hammer"), ("⚓", "àncora", "anchor"),
    ("👑", "corona", "crown"), ("🏠", "casa", "house"), ("🌵", "cactus", "cactus"),
    ("🌻", "girasole", "sunflower"), ("🍀", "quadrifoglio", "four-leaf clover"), ("🌳", "albero", "tree"),
    ("🌴", "palma", "palm tree"), ("🍁", "foglia d'acero", "maple leaf"), ("⛄", "pupazzo di neve", "snowman"),
    ("⭐", "stella", "star"), ("⚡", "fulmine", "lightning"), ("🌈", "arcobaleno", "rainbow"),
    ("🌊", "onda", "wave"), ("🔥", "fuoco", "fire"), ("🌍", "mappamondo", "globe"),
    ("🌋", "vulcano", "volcano"),
]


def base32(data: bytes) -> str:
    """RFC 4648 base32, upper case, no padding."""
    return base64.b32encode(data).decode().rstrip("=")


def fingerprint(public: bytes) -> str:
    """Spec §7.5: base32(SHA-256(static public key)), 52 characters."""
    return base32(hashlib.sha256(public).digest())


def commit(nonce: bytes) -> bytes:
    return hashlib.sha256(b"hoppy-commit-v1" + nonce).digest()


def sas_value(h2: bytes, initiator_nonce: bytes, responder_nonce: bytes) -> int:
    """Spec §7.6: first 24 bits of SHA-256("hoppy-sas-v1" ‖ h2 ‖ n_i ‖ n_r)."""
    return int.from_bytes(hashlib.sha256(b"hoppy-sas-v1" + h2 + initiator_nonce + responder_nonce).digest()[:3], "big")


def sas_render(value: int) -> dict:
    value &= 0xFFFFFF
    idx = [(value >> shift) & 63 for shift in (18, 12, 6, 0)]
    return {"value": value, "emoji": idx, "text": "".join(SAS_EMOJI[i][0] for i in idx),
            "it": [SAS_EMOJI[i][1] for i in idx], "en": [SAS_EMOJI[i][2] for i in idx]}


def write_private(path: Path, data: bytes, exclusive: bool = False) -> None:
    """Atomic write: a unique temp file created 0600 before any byte is written, then rename
    (or, with `exclusive`, a link that fails if `path` appeared meanwhile: then keep that)."""
    tmp = path.with_name(f".{path.name}.{os.getpid()}.{os.urandom(8).hex()}.tmp")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        if exclusive:
            try:
                os.link(tmp, path)
            except FileExistsError:
                pass
        else:
            os.replace(tmp, path)
    finally:
        if tmp.exists():
            tmp.unlink()


def hidden_char(c: str) -> bool:
    """Characters stripped from network text before showing it (Rust `display_text`)."""
    cat = unicodedata.category(c)
    return cat in ("Cc", "Zl", "Zp") or (cat == "Cf" and c not in "\u200c\u200d")


def display_text(raw: str, limit: int) -> str:
    clean = "".join(c for c in raw if not hidden_char(c)).strip()
    if len(clean) <= limit:
        return clean
    return clean[: limit - 1].rstrip() + "…"


class HandshakeGuard:
    """Spec §7.3: v1 sessions that end after message 2 without a first frame are aborted
    handshakes; at most 5 per source IP and 20 in total per rolling minute, with a per-IP
    backoff (60 s, doubling, ≤ 1 h). Same rules as Rust `guard.rs`."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.aborts: dict[str, list[float]] = {}
        self.total: list[float] = []
        self.strikes: dict[str, int] = {}
        self.blocked_until: dict[str, float] = {}

    def _prune(self, now: float) -> None:
        self.total = [t for t in self.total if now - t < 60]
        self.aborts = {ip: kept for ip, ts in self.aborts.items() if (kept := [t for t in ts if now - t < 60])}

    def admit(self, ip: str, now: float | None = None) -> bool:
        now = time.monotonic() if now is None else now
        with self.lock:
            self._prune(now)
            return (len(self.total) < MAX_ABORTS_TOTAL and self.blocked_until.get(ip, 0) <= now
                    and len(self.aborts.get(ip, [])) < MAX_ABORTS_PER_IP)

    def record_abort(self, ip: str, now: float | None = None) -> int:
        now = time.monotonic() if now is None else now
        with self.lock:
            self._prune(now)
            self.total.append(now)
            ts = self.aborts.setdefault(ip, [])
            ts.append(now)
            if len(ts) >= MAX_ABORTS_PER_IP:
                self.strikes[ip] = self.strikes.get(ip, 0) + 1
                self.blocked_until[ip] = now + min(60 * 2 ** min(self.strikes[ip] - 1, 6), 3600)
            return len(ts)


class Identity:
    """Device key (static X25519) + trust store; optionally persisted."""

    def __init__(self, device: dict, key_file: Path | None = None, trust_file: Path | None = None,
                 v0: bool = False, require_encryption: bool = False) -> None:
        self.device, self.v0, self.require_encryption = device, v0, require_encryption
        self.lock = threading.Lock()
        self.private = None
        if key_file and key_file.exists():
            data = json.loads(key_file.read_text())
            if data.get("version") != 1:
                raise ValueError(f"key file version {data.get('version')}: not overwriting it")
            self.private = bytes.fromhex(data["x25519_private"])
        if self.private is None:
            self.private = os.urandom(32)
            if key_file:
                write_private(key_file, json.dumps({"version": 1, "x25519_private": self.private.hex()}).encode(),
                              exclusive=True)
                self.private = bytes.fromhex(json.loads(key_file.read_text())["x25519_private"])
        self.public = x25519_public(self.private)
        self.fingerprint = fingerprint(self.public)
        self.trust_file = trust_file
        self.peers: dict = {}
        if trust_file and trust_file.exists():
            try:
                self.peers = json.loads(trust_file.read_text()).get("peers", {})
            except (ValueError, AttributeError):
                trust_file.rename(trust_file.with_suffix(".json.bad"))  # damaged: set aside
                print(f"warning: {trust_file} was damaged; set aside", file=sys.stderr)
        self.guard = HandshakeGuard()
        self.links = LinkTable()
        self.inbox = Inbox()
        self.accept_links = self.accept_messages = False  # receive --accept-links / --accept-messages

    def _save(self) -> None:
        if self.trust_file:
            write_private(self.trust_file, json.dumps({"version": 1, "peers": self.peers}, indent=2,
                                                       ensure_ascii=False).encode())

    def state(self, peer_id: str, fp: str) -> str:
        with self.lock:
            e = self.peers.get(peer_id)
        if e is None:
            return "new"
        if e["fingerprint"] != fp:
            return "key_changed"
        return "verified" if e["verified"] else "known"

    def pin(self, peer: dict, verified: bool = False, addr: str | None = None) -> None:
        with self.lock:
            e = self.peers.get(peer["id"])
            if e is None:
                e = self.peers[peer["id"]] = {"fingerprint": peer["fingerprint"], "name": peer["name"],
                                              "first_seen": int(time.time()), "verified": verified}
            elif e["fingerprint"] == peer["fingerprint"]:
                e["name"], e["verified"] = peer["name"], e["verified"] or verified
            else:
                return
            if addr:
                e["addr"] = addr
            self._save()

    def encrypted_at(self, addr: str) -> bool:
        """A remembered device completed an encrypted transfer at this `ip:port` (§7.1)."""
        with self.lock:
            return any(e.get("addr") == addr for e in self.peers.values())

    def name_taken_by_other(self, peer_id: str, name: str) -> bool:
        n = name.strip().lower()
        with self.lock:
            return bool(n) and any(i != peer_id and str(e.get("name", "")).strip().lower() == n
                                   for i, e in self.peers.items())

def identity_payload(device: dict, nonce: bytes) -> bytes:
    body = {"id": device["id"], "name": device["name"], "platform": device["platform"], "nonce": nonce.hex()}
    return json.dumps(body, separators=(",", ":"), ensure_ascii=False).encode()


def parse_identity(payload: bytes) -> tuple[dict, bytes]:
    p = json.loads(payload)
    if not isinstance(p, dict):
        raise ValueError("bad handshake payload")
    ident, name, platform = p.get("id"), p.get("name"), p.get("platform")
    if (not isinstance(ident, str) or not ident or len(ident.encode()) > MAX_ID_BYTES
            or display_text(ident, MAX_ID_BYTES) != ident):
        raise ValueError("bad device id in handshake")
    if not isinstance(name, str) or not isinstance(platform, str):
        raise ValueError("bad device name in handshake")
    n = p.get("nonce")
    if not isinstance(n, str) or len(n) != 64 or any(c not in "0123456789abcdef" for c in n):
        raise ValueError("bad handshake nonce")
    nonce = bytes.fromhex(n)
    return {"id": ident, "name": display_text(name, MAX_NAME_CHARS),
            "platform": display_text(platform, MAX_PLATFORM_CHARS)}, nonce


def read_frame(sock, max_len: int, deadline: float | None = None) -> bytes | None:
    """`u16 length` + bytes; None on a clean EOF before the length."""
    if deadline is not None:
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("no answer in time")
        sock.settimeout(left)
    first = sock.recv(1)
    if not first:
        return None
    (n,) = struct.unpack(">H", first + read_exact(sock, 1, deadline))
    if n > max_len:
        raise ValueError(f"Noise message of {n} bytes exceeds {max_len}")
    return read_exact(sock, n, deadline)


def frame(msg: bytes) -> bytes:
    return struct.pack(">H", len(msg)) + msg


class NoiseSocket:
    """The v1 byte stream over a socket: same sendall/recv/settimeout as a socket."""

    def __init__(self, sock: socket.socket, send: CipherState, recv: CipherState) -> None:
        self.sock, self.tx, self.rx, self.buf = sock, send, recv, b""
        self.deadline: float | None = None  # optional wall-clock limit for reads

    def sendall(self, data: bytes) -> None:
        for i in range(0, len(data), MAX_PLAINTEXT):
            self.sock.sendall(frame(self.tx.encrypt(b"", data[i:i + MAX_PLAINTEXT])))

    def recv(self, n: int) -> bytes:
        if not self.buf:
            msg = read_frame(self.sock, MAX_NOISE_MESSAGE, self.deadline)
            if msg is None:
                return b""
            if len(msg) <= 16:  # spec §7.2: empty transport messages are never sent
                raise ValueError("empty or short Noise transport message")
            self.buf = self.rx.decrypt(b"", msg)
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def settimeout(self, t) -> None:
        self.sock.settimeout(t)

    def close(self) -> None:
        self.sock.close()


class PeerClosed(Exception):
    """The peer closed right after our v1 hello: a v0 node."""


def initiate(sock: socket.socket, ident: Identity, expected_id: str | None = None,
             deadline: float | None = None) -> tuple[NoiseSocket, dict]:
    """Initiator side of spec §7.3. Returns the encrypted stream and the session info."""
    hs = NoiseXX(True, ident.private)
    nonce = os.urandom(32)
    commit_payload = json.dumps({"commit": commit(nonce).hex()}, separators=(",", ":")).encode()
    try:
        sock.sendall(PROLOGUE + frame(hs.write_msg1(commit_payload)))
        msg2 = read_frame(sock, MAX_HANDSHAKE_MESSAGE, deadline)
    except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError, ConnectionError) as e:
        raise PeerClosed() from e
    if msg2 is None:
        raise PeerClosed()
    if not msg2:
        raise ValueError("busy: the receiver is limiting connections, try again in a minute")
    peer, r_nonce = parse_identity(hs.read_msg2(msg2))
    h2 = hs.h
    peer["fingerprint"] = fingerprint(hs.rs)
    if expected_id and peer["id"] != expected_id:
        raise ValueError(f"the device answered as {peer['id']}, not {expected_id}")
    state = ident.state(peer["id"], peer["fingerprint"])
    if state == "key_changed":
        raise ValueError(f"the security key of {peer['name']} has changed: not sending")
    sock.sendall(frame(hs.write_msg3(identity_payload(ident.device, nonce))))
    tx, rx = hs.split()
    info = {"encrypted": True, "peer": peer, "trust": state, "sas": sas_render(sas_value(h2, nonce, r_nonce)),
            "name_matches_known": state == "new" and ident.name_taken_by_other(peer["id"], peer["name"]),
            "public": hs.rs}
    stream = NoiseSocket(sock, tx, rx)
    stream.deadline = deadline
    return stream, info


class Refused(Exception):
    """The aborted-handshake limit refused this connection (spec §7.3)."""


def respond(sock: socket.socket, ident: Identity, deadline: float | None = None) -> tuple[NoiseSocket, dict, dict]:
    """Responder side of spec §7.3, after the `HOPY 0x01` hello was read, up to and including
    the first encrypted frame (returned too), by `deadline` (default: 10 s from now). Sessions
    that end after message 2 without a first frame are recorded as aborted handshakes."""
    ip = sock.getpeername()[0]
    if deadline is None:
        deadline = time.monotonic() + RECEIVER_HANDSHAKE_DEADLINE
    admitted = ident.guard.admit(ip)
    hs = NoiseXX(False, ident.private)
    nonce = os.urandom(32)
    msg1 = read_frame(sock, MAX_HANDSHAKE_MESSAGE, deadline)
    if msg1 is None:
        raise ConnectionError("closed during the handshake")
    if not admitted:
        sock.sendall(frame(b""))  # "busy, not now"
        raise Refused(f"too many interrupted handshakes from {ip}: someone may be guessing codes")
    c = json.loads(hs.read_msg1(msg1)).get("commit")
    if not isinstance(c, str) or len(c) != 64:
        raise ValueError("bad commitment")
    their_commit = bytes.fromhex(c)
    sock.sendall(frame(hs.write_msg2(identity_payload(ident.device, nonce))))
    h2 = hs.h
    try:
        msg3 = read_frame(sock, MAX_HANDSHAKE_MESSAGE, deadline)
        if msg3 is None:
            raise ConnectionError("closed during the handshake")
        peer, i_nonce = parse_identity(hs.read_msg3(msg3))
        if not hmac.compare_digest(commit(i_nonce), their_commit):
            raise ValueError("SAS commitment mismatch")
        tx, rx = hs.split()
        stream = NoiseSocket(sock, tx, rx)
        stream.deadline = deadline
        first = read_json(stream)
        stream.deadline = None
    except (OSError, ValueError, KeyError):
        if ident.guard.record_abort(ip) >= MAX_ABORTS_PER_IP:
            print(f"warning: repeated interrupted handshakes from {ip}", file=sys.stderr)
        raise
    peer["fingerprint"] = fingerprint(hs.rs)
    state = ident.state(peer["id"], peer["fingerprint"])
    info = {"encrypted": True, "peer": peer, "trust": state, "sas": sas_render(sas_value(h2, i_nonce, nonce)),
            "name_matches_known": state == "new" and ident.name_taken_by_other(peer["id"], peer["name"]),
            "public": hs.rs}
    return stream, info, first


def lenient_crypto(v) -> int | None:
    """`crypto` (spec §7.1) and `links` (§8.1): a non-negative integer capped at 255; anything
    else (true, negative, text, float) counts as absent."""
    return min(v, 255) if isinstance(v, int) and not isinstance(v, bool) and v >= 0 else None


lenient_links = lenient_crypto

DIR_VIEW = {"send": "recv", "recv": "send", "both": "both", "none": "none"}  # opener's `dir`/`msg` → the peer's view


def open_terms(link: dict) -> tuple[str, str, str] | None:
    """Spec §8.2 + §8.6: (files dir, messages dir, ai) of a valid `open`, seen from the opener;
    None if `dir`/`ai` is missing, `dir` "none" comes without `msg`, or nothing is allowed.
    Absent (or null) `msg` = the same as `dir`."""
    dr, ai, m = link.get("dir"), link.get("ai"), link.get("msg")
    if dr is None or ai is None or (dr == "none" and m is None):
        return None
    m = dr if m is None else m
    return None if dr == "none" and (m == "none" or ai == "off") else (dr, m, ai)


def _is_u64(v) -> bool:
    return isinstance(v, int) and not isinstance(v, bool) and 0 <= v < 1 << 64


def valid_channel(c) -> bool:
    """Spec §8.5: 1–64 ASCII characters from A–Z a–z 0–9 . _ -"""
    return isinstance(c, str) and 1 <= len(c) <= MAX_CHANNEL_LEN and all(
        ch.isascii() and (ch.isalnum() or ch in "._-") for ch in c)


def offer_shape(offer, encrypted: bool) -> str | None:
    """Spec §3 + §8.2 rules that do not look at file names: None if valid, else the
    Decision reason. Same results as Rust (`serde` parsing + `Offer::validate`)."""
    bad = "invalid_offer"
    if not isinstance(offer, dict):
        return bad
    sender, files = offer.get("sender"), offer.get("files")
    if not isinstance(sender, dict) or not all(isinstance(sender.get(k), str) for k in ("id", "name", "platform")):
        return bad
    if not isinstance(files, list) or not all(
            isinstance(f, dict) and isinstance(f.get("name"), str) and _is_u64(f.get("size")) for f in files):
        return bad
    link, message = offer.get("link"), offer.get("message")
    if link is not None and not isinstance(link, dict):
        return bad
    if message is not None and (not isinstance(message, dict) or not isinstance(message.get("text"), str)):
        return bad
    channel = offer.get("channel")  # spec §8.5: null = absent (default channel)
    if channel is not None and not valid_channel(channel):
        return bad
    if not encrypted and (link is not None or message is not None or channel is not None):
        return bad
    if link is not None:
        op, dr, ai, m = link.get("op"), link.get("dir"), link.get("ai"), link.get("msg")
        if op not in ("open", "close", "use") or not valid_token(link.get("id")):
            return bad
        if any(v is not None and v not in ("send", "recv", "both", "none") for v in (dr, m)) or ai is not None and ai not in ("off", "ask", "auto"):
            return bad
        if op in ("open", "close"):
            options_ok = open_terms(link) is not None if op == "open" else (dr is None and ai is None and m is None)
            return None if options_ok and not files and message is None and channel is None else bad
        if dr is not None or ai is not None or m is not None:
            return bad
    if message is not None:
        try:
            n = len(message["text"].encode())
        except UnicodeEncodeError:  # a lone surrogate: not UTF-8 (Rust rejects the JSON)
            return bad
        return None if not files and MIN_MESSAGE_BYTES <= n <= MAX_MESSAGE_BYTES else bad
    if not files:
        return bad
    if len(files) > MAX_FILES:
        return "too_many_files"
    # Spec §3: every size and the total ≤ 2^53 − 1 (Rust's u64 sum wraps, Kotlin's Long overflows).
    return None if sum(f["size"] for f in files) <= MAX_OFFER_BYTES else bad


def message_kind(message: dict) -> str:
    """`message.kind`: anything but "prompt" reads as "text" (spec §8.2)."""
    return "prompt" if message.get("kind") == "prompt" else "text"


class LinkTable:
    """Spec §8.3: links in memory only, ≤ 8 and one per peer device; idle after 60 s without
    a sign of life from the peer (`heard`: valid announce/query/callback datagrams from its
    id, fed by the announcer; `touch`: an accepted session on the link), ended by `bye`. A
    session with another key never ends a link (`judge` refuses it)."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.links: dict[str, dict] = {}
        self.heard: dict[str, float] = {}

    def saw(self, peer_id: str, now: float | None = None) -> None:
        with self.lock:
            self.heard[peer_id] = time.monotonic() if now is None else now

    def bye(self, peer_id: str) -> None:
        with self.lock:
            self.heard.pop(peer_id, None)
            for lid in [i for i, l in self.links.items() if l["peer_id"] == peer_id]:
                del self.links[lid]

    def prune(self, now: float | None = None) -> None:
        now = time.monotonic() if now is None else now
        with self.lock:
            for lid, l in list(self.links.items()):
                l["last_seen"] = max(l["last_seen"], self.heard.get(l["peer_id"], 0.0))
                if now - l["last_seen"] >= LINK_IDLE:
                    del self.links[lid]

    def get(self, lid: str) -> dict | None:
        self.prune()
        with self.lock:
            return self.links.get(lid)

    def _room(self, lid: str | None, peer_id: str) -> bool:
        if lid is not None and lid in self.links and self.links[lid]["peer_id"] != peer_id:
            return False  # an id held by another device is never replaced
        return len(self.links) < MAX_LINKS or any(l["peer_id"] == peer_id for l in self.links.values())

    def has_room_for(self, peer_id: str, lid: str | None = None) -> bool:
        self.prune()
        with self.lock:
            return self._room(lid, peer_id)

    def for_peer(self, peer_id: str) -> dict | None:
        self.prune()
        with self.lock:
            return next((l for l in self.links.values() if l["peer_id"] == peer_id), None)

    def insert(self, link: dict) -> bool:
        """Records `link`, replacing the older link with the same device. False (nothing
        changes) at 8 links with other devices or when another device's link holds the id."""
        self.prune()
        with self.lock:
            if not self._room(link["id"], link["peer_id"]):
                return False
            for lid in [i for i, l in self.links.items() if l["peer_id"] == link["peer_id"]]:
                del self.links[lid]
            self.links[link["id"]] = {**link, "last_seen": time.monotonic()}
            return True

    def touch(self, lid: str) -> None:
        with self.lock:
            if lid in self.links:
                self.links[lid]["last_seen"] = time.monotonic()

    def close_from(self, lid: str, key: bytes) -> bool:
        with self.lock:
            if lid in self.links and hmac.compare_digest(self.links[lid]["key"], key):
                del self.links[lid]
                return True
            return False



def judge(offer, info: dict, links: LinkTable | None) -> tuple[str, object]:
    """The receiver's checks in the order of spec §8.3, before anyone is asked: shape (the
    sender must be the handshake's id, `offer_shape`), KeyChanged (or a linked id with another
    key), no link table → declined, `open` room → busy, link lookup → link_unknown, direction
    → link_direction, file names → invalid_offer, then `ai` / asking. Same table as Rust
    `links::judge` and Kotlin `LinkRules.judge`. `info`: {"encrypted": False} for v0, else
    the session (peer, public, trust). Returns (verdict, data):
    ("reject", reason) · ("blocked", None) · ("ask_files", names) · ("ask_link", (files view, messages view, ai))
    · ("ask_message", link or None) · ("close", None) · ("link_files", (link, names)) ·
    ("deliver", link)."""
    encrypted = info["encrypted"]
    sender = offer.get("sender") if isinstance(offer, dict) and isinstance(offer.get("sender"), dict) else {}
    if encrypted and sender.get("id") != info["peer"]["id"]:
        return "reject", "invalid_offer"  # the offer must come from the handshake's id
    reason = offer_shape(offer, encrypted)
    if reason:
        return "reject", reason
    names = [sanitize(f["name"]) for f in offer["files"]]
    named = ("reject", "invalid_offer") if None in names else None
    if not encrypted:
        return named or ("ask_files", names)  # v0: offer_shape refused any link or message
    peer, key = info["peer"], info["public"]
    linked = links.for_peer(peer["id"]) if links is not None else None
    if info["trust"] == "key_changed" or (linked is not None and not hmac.compare_digest(linked["key"], key)):
        return "blocked", None
    link, message = offer.get("link"), offer.get("message")
    if link is None and message is None:
        return named or ("ask_files", names)
    if links is None:
        return "reject", "declined"  # this node does not take part in links
    if link is None:
        return "ask_message", None  # a message without a link always asks
    if link["op"] == "open":
        if not links.has_room_for(peer["id"], link["id"]):
            return "reject", "busy"
        dr, m, ai = open_terms(link)
        return "ask_link", (DIR_VIEW[dr], DIR_VIEW[m], ai)
    if link["op"] == "close":
        return "close", None
    found = links.get(link["id"])
    if not found or found["peer_id"] != peer["id"] or not hmac.compare_digest(found["key"], key):
        return "reject", "link_unknown"
    # Spec §8.6: files check the files direction, messages the messages one (this side's view;
    # absent "msg" = "dir").
    way = found.get("msg", found["dir"]) if message is not None else found["dir"]
    if way not in ("recv", "both"):
        return "reject", "link_direction"
    if message is not None:
        return {"off": ("reject", "declined"), "ask": ("ask_message", found), "auto": ("deliver", found)}[found["ai"]]
    return named or ("link_files", (found, names))


def verdict_summary(verdict: tuple[str, object]) -> str:
    """"accept", "ask" or the wire reason: the `expect` of the receiver_cases vectors."""
    kind, data = verdict
    if kind == "reject":
        return str(data)
    if kind == "blocked":
        return "declined"
    return "ask" if kind.startswith("ask_") else "accept"


class Inbox:
    """Spec §8.3: ≤ 256 messages, ≤ 4 MiB of text, oldest dropped first; memory only. Each
    entry carries its channel (§8.5, "" = default); `take` gives a channel's entries to one
    reader. Kind "files" = a delivered files offer that carried a channel (names, no text)."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.entries: list[dict] = []
        self.taken: set[int] = set()
        self.seq = 0

    def push(self, from_id: str, from_name: str, link_id: str | None, kind: str, text: str,
             channel: str = "", names: list | None = None) -> dict:
        with self.lock:
            self.seq += 1
            e = {"seq": self.seq, "from_id": from_id, "from": from_name, "link": link_id, "channel": channel,
                 "kind": kind, "text": text, **({"names": names} if names is not None else {})}
            self.entries.append(e)
            weight = lambda x: len(x["text"].encode()) + sum(len(n.encode()) for n in x.get("names", ()))  # noqa: E731
            while len(self.entries) > INBOX_MAX_MESSAGES or (
                    len(self.entries) > 1 and sum(weight(x) for x in self.entries) > INBOX_MAX_BYTES):
                self.taken.discard(self.entries.pop(0)["seq"])
            return e

    def take(self, channel: str) -> list[dict]:
        """The entries of `channel` no reader has taken yet (they stay listed in `entries`)."""
        with self.lock:
            found = [e for e in self.entries if e["channel"] == channel and e["seq"] not in self.taken]
            self.taken.update(e["seq"] for e in found)
            return found


def describe(info: dict) -> str:
    if not info.get("encrypted"):
        return "NOT encrypted connection"
    sas = info["sas"]
    return f"encrypted · {info['trust']} · {sas['text']} · {info['peer']['fingerprint'][:8]}…"


# ---------------------------------------------------------------- names (spec §4)
def _ascii_upper(s: str) -> str:
    return "".join(chr(ord(c) - 32) if "a" <= c <= "z" else c for c in s)


def _prefix_bytes(s: str, limit: int) -> str:
    """Longest prefix of at most `limit` UTF-8 bytes that does not split a code point."""
    return s.encode()[:limit].decode(errors="ignore")


def _truncate(name: str) -> str:
    if len(name.encode()) <= MAX_NAME_BYTES:
        return name
    dot = name.rfind(".")
    if dot > 0 and len(name[dot + 1:].encode()) <= MAX_EXT_BYTES:
        ext = name[dot:]
        return _prefix_bytes(name[:dot], MAX_NAME_BYTES - len(ext.encode())) + ext
    return _prefix_bytes(name, MAX_NAME_BYTES)


def _fit(name: str) -> str:
    """Spec §4 steps 4 and 6: trim, truncate to 200 bytes, trim again."""
    return _truncate(name.strip(" .")).strip(" .")


def sanitize(raw: str) -> str | None:
    if any(0xD800 <= ord(c) <= 0xDFFF for c in raw):
        return None  # a lone surrogate is not UTF-8 (Rust refuses the whole JSON)
    last = raw.replace("\\", "/").split("/")[-1]
    cleaned = "".join(c for c in last if not (ord(c) <= 0x1F or ord(c) == 0x7F))
    cleaned = "".join("_" if c in '<>:"|?*' else c for c in cleaned)
    if not cleaned.strip(" ."):
        return None
    name = _fit(cleaned)
    if _ascii_upper(name.split(".")[0].rstrip(" ")) in RESERVED:
        name = _fit("_" + name)  # the prefix may add the 201st byte; the stem keeps its `_`
    return name


def candidate_paths(directory: Path, name: str):
    """`name`, `name (1).ext`, `name (2).ext`, … in `directory` (spec §4 clash rule), endless.
    Creating/publishing walks it with an exclusive operation (never "exists? then use")."""
    yield directory / name
    dot = name.rfind(".")
    stem, ext = (name[:dot], name[dot:]) if dot > 0 else (name, "")
    n = 1
    while True:
        yield directory / f"{stem} ({n}){ext}"
        n += 1


def create_part(directory: Path, name: str):
    """Exclusively creates the first free `name.hoppy-part`; returns (path, open file)."""
    for p in candidate_paths(directory, name + ".hoppy-part"):
        try:
            return p, p.open("xb")
        except FileExistsError:
            continue


_PUBLISH_LOCK = threading.Lock()


def publish_no_replace(part: Path, directory: Path, name: str) -> Path:
    """Moves `part` to the first free candidate, never overwriting (same rule as Rust
    `publish_no_replace`): a hard link fails if the name is taken (then the part name is
    removed, retried once); without hard links, check + rename under a process-wide lock."""
    for target in candidate_paths(directory, name):
        try:
            os.link(part, target)
        except FileExistsError:
            continue
        except OSError:
            with _PUBLISH_LOCK:
                if os.path.lexists(target):
                    continue
                part.rename(target)
                return target
        remove_part(part)
        return target
    raise AssertionError("candidate_paths is endless")


def remove_part(part: Path) -> None:
    """Removes the part name after a hard-link publish, retried once (Windows scanners may
    hold new files); a leftover is only clutter, so it is reported, never raised."""
    for attempt in range(2):
        try:
            part.unlink(missing_ok=True)
            return
        except OSError as e:
            if attempt:
                print(f"warning: could not remove {part.name}: {e}", file=sys.stderr)
            else:
                time.sleep(0.2)


MAX_CONNECTIONS = 32  # receiver connections open at once (same caps as Rust guard.rs)
MAX_CONNECTIONS_PER_IP = 8


class ConnectionLimit:
    """Over a cap a new connection is closed unread (an idle flood cannot pin threads)."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.total = 0
        self.per_ip: dict[str, int] = {}

    def acquire(self, ip: str) -> bool:
        ip = ip.removeprefix("::ffff:")
        with self._lock:
            n = self.per_ip.get(ip, 0)
            if self.total >= MAX_CONNECTIONS or n >= MAX_CONNECTIONS_PER_IP:
                return False
            self.total += 1
            self.per_ip[ip] = n + 1
            return True

    def release(self, ip: str) -> None:
        ip = ip.removeprefix("::ffff:")
        with self._lock:
            self.total -= 1
            n = self.per_ip.get(ip, 1) - 1
            if n <= 0:
                self.per_ip.pop(ip, None)
            else:
                self.per_ip[ip] = n


# ---------------------------------------------------------------- identity
V0_MODE = False  # --v0: behave exactly like a v0 node (no `crypto` fields, no encryption)
LINKS_MODE = True  # --no-links: a v1 node without spec §8 (no `links` fields)


def me(name: str | None = None, device_id: str | None = None) -> dict:
    return {"id": device_id or str(uuid.uuid4()), "name": name or f"hoppy-ref@{socket.gethostname()}"[:64], "platform": "linux"}


# ---------------------------------------------------------------- send
def send(host: str, port: int, paths: list[Path], ident: Identity) -> dict:
    """Direct connection only (spec §3/§7): v1 first, v0 if the receiver is an old node."""
    s = socket.create_connection((host, port), timeout=10)
    return send_session(s, paths, ident, None, None, lambda: socket.create_connection((host, port), timeout=10))


def send_to(host: str, port: int, paths: list[Path], ident: Identity, peer_udp: tuple[str, int],
            udp_port: int = 0, direct: bool = True, extra: dict | None = None) -> dict:
    """Direct first (3 s); if the connect fails, ask the receiver to connect back (spec §6).
    `extra`: Offer members of spec §8 (`link`, `message`); such sessions are always
    encrypted. This tool does not check the peer's `links` capability (a direct address
    has none): the receiver declines what it does not support."""
    if direct:
        try:
            s = socket.create_connection((host, port), timeout=DIRECT_CONNECT_TIMEOUT)
        except OSError as e:
            print(f"direct connect failed ({e}); asking {host} to connect back", file=sys.stderr)
        else:
            s.settimeout(10)
            return send_session(s, paths, ident, None, None,
                                lambda: socket.create_connection((host, port), timeout=10), extra)
    cb = callback_connect(peer_udp, ident, udp_port)
    with cb as s:
        advertised = max(lenient_crypto(cb.hello.get("crypto")) or 0, cb.peer_crypto or 0)
        return send_session(s, paths, ident, advertised, cb.peer_id, None, extra)


def send_session(s: socket.socket, paths: list[Path], ident: Identity, advertised: int | None,
                 peer_id: str | None, reconnect, extra: dict | None = None) -> dict:
    """Spec §7.1: v1 when the peer advertised it, is pinned (by id or by an address where a
    remembered device encrypted), or is unknown (then v0 if it closes right after our hello
    and `reconnect` is possible); v0 for a known v0 peer. With `extra` (spec §8) v1 only."""
    with s:
        deadline = time.monotonic() + SESSION_DEADLINE
        if extra and ident.v0:
            raise ValueError("links and messages need encryption (not with --v0)")
        if ident.v0:
            return send_over(s, paths, ident.device, hello=True, deadline=deadline)
        host, port = s.getpeername()[:2]
        addr = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"  # same form as Rust
        pinned = (bool(peer_id) and peer_id in ident.peers) or ident.encrypted_at(addr) or bool(extra)
        if advertised == 0 and not pinned and not ident.require_encryption:
            print("sending: NOT encrypted connection", file=sys.stderr)
            return {**send_over(s, paths, ident.device, hello=True, deadline=deadline), "encrypted": False}
        try:
            stream, info = initiate(s, ident, peer_id, deadline=deadline)
        except PeerClosed:
            if advertised is None and reconnect and not pinned and not ident.require_encryption:
                print("sending: NOT encrypted connection", file=sys.stderr)
                with reconnect() as s2:
                    s2.settimeout(10)
                    return {**send_over(s2, paths, ident.device, hello=True, deadline=time.monotonic() + SESSION_DEADLINE),
                            "encrypted": False}
            raise ConnectionError("the receiver did not answer the encrypted handshake"
                                  + (" although it encrypted before" if pinned else ""))
        print(describe(info), file=sys.stderr)
        result = send_over(stream, paths, ident.device, hello=False, deadline=deadline,
                           on_accept=lambda: ident.pin(info["peer"], addr=addr), extra=extra)
        return {**result, "encrypted": True, "sas": info["sas"]["text"], "trust": info["trust"],
                "peer": info["peer"]["name"], "peer_id": info["peer"]["id"]}


def send_over(s, paths: list[Path], sender: dict, hello: bool, on_accept=None, deadline: float | None = None,
              extra: dict | None = None) -> dict:
    """Spec §3 after the hello, over a socket (v0) or a NoiseSocket (v1). `deadline` bounds
    the wait for the Decision (handshake + Decision, §7.3). `extra`: `link`/`message`."""
    files = [{"name": p.name, "size": p.stat().st_size} for p in paths]
    if hello:
        s.sendall(MAGIC + bytes([VERSION]))
    write_json(s, {"sender": sender, "files": files, **(extra or {})})
    s.settimeout(120)
    if isinstance(s, NoiseSocket):
        s.deadline = deadline
        decision = read_json(s)
        s.deadline = None
    else:
        decision = read_json(s, deadline=deadline)
    if not decision.get("accept"):
        return {"declined": decision.get("reason")}
    if on_accept:
        on_accept()
    s.settimeout(30)
    for p in paths:
        h = hashlib.sha256()
        with p.open("rb") as f:
            while chunk := f.read(CHUNK):
                h.update(chunk)
                s.sendall(chunk)
        s.sendall(h.digest())
    return read_json(s)


def abort_handshakes(host: str, port: int, count: int) -> dict:
    """Spec §7.3 test helper: handshakes abandoned right after message 2."""
    served = refused = 0
    for _ in range(count):
        with socket.create_connection((host, port), timeout=10) as s:
            hs = NoiseXX(True, os.urandom(32))
            s.sendall(PROLOGUE + frame(hs.write_msg1(json.dumps({"commit": "00" * 32}).encode())))
            msg2 = read_frame(s, MAX_HANDSHAKE_MESSAGE)
            if msg2:
                served += 1
            elif msg2 == b"":
                refused += 1
        time.sleep(0.05)
    return {"served": served, "refused": refused}


# ---------------------------------------------------------------- callback (spec §6)
def valid_token(t) -> bool:
    return isinstance(t, str) and len(t) == 32 and all(c in "0123456789abcdef" for c in t)


def is_local_address(ip: str) -> bool:
    a = ipaddress.ip_address(ip)
    if isinstance(a, ipaddress.IPv6Address) and a.ipv4_mapped:
        a = a.ipv4_mapped
    if isinstance(a, ipaddress.IPv4Address):
        return a.is_loopback or a.is_link_local or any(
            a in ipaddress.ip_network(n) for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10"))
    return a.is_loopback or any(a in ipaddress.ip_network(n) for n in ("fc00::/7", "fe80::/10"))


def callback_hello(receiver_id: str, token: str, crypto: bool | None = None) -> bytes:
    """`HOPC 0x00` + {"id","token"} (+ "crypto":1 from v1 receivers, spec §7.1, + "links":1
    from receivers with links, spec §8.1)."""
    crypto = (not V0_MODE) if crypto is None else crypto
    obj = {"id": receiver_id, "token": token, **({"crypto": CRYPTO_VERSION} if crypto else {}),
           **({"links": LINKS_VERSION} if crypto and LINKS_MODE else {})}
    body = json.dumps(obj, separators=(",", ":"), ensure_ascii=False).encode()
    return CALLBACK_MAGIC + bytes([VERSION]) + struct.pack(">I", len(body)) + body


class CallbackLimiter:
    """Receiver-side limits (spec §6): 1 outstanding per IP, 10/min per IP, 30/min in total;
    a token is remembered for 2 min only once it connected back (mark_used)."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.used: dict[str, float] = {}
        self.outstanding: set[str] = set()
        self.started: list[tuple[str, float]] = []

    def admit(self, ip: str, token: str, now: float | None = None) -> bool:
        now = time.monotonic() if now is None else now
        with self.lock:
            self.used = {t: at for t, at in self.used.items() if now - at <= TOKEN_MEMORY}
            self.started = [(i, t) for i, t in self.started if now - t < 60]
            from_ip = sum(1 for i, _ in self.started if i == ip)
            if (token in self.used or ip in self.outstanding or from_ip >= MAX_CALLBACKS_PER_MINUTE
                    or len(self.started) >= MAX_CALLBACKS_PER_MINUTE_TOTAL):
                return False
            self.outstanding.add(ip)
            self.started.append((ip, now))
            return True

    def mark_used(self, token: str, now: float | None = None) -> None:
        with self.lock:
            self.used[token] = time.monotonic() if now is None else now

    def release(self, ip: str) -> None:
        with self.lock:
            self.outstanding.discard(ip)


def answer_callback(ip: str, port: int, token: str, ident: Identity, out: Path, limiter: CallbackLimiter) -> None:
    try:
        conn = socket.create_connection((ip, port), timeout=CALLBACK_CONNECT_TIMEOUT)
        conn.sendall(callback_hello(ident.device["id"], token, crypto=not ident.v0))
        limiter.mark_used(token)  # only now: a re-send after a failed connect may retry
        handle(conn, out, ident)
    except (OSError, ValueError) as e:
        print(f"callback to {ip}:{port} failed: {e}", file=sys.stderr)
    finally:
        limiter.release(ip)


class callback_connect:
    """Sender side: context manager yielding the verified socket the receiver opened.
    Afterwards `hello` is its callback hello, `peer_id`/`peer_crypto` what it announced."""

    def __init__(self, peer_udp: tuple[str, int], ident: Identity, udp_port: int = 0) -> None:
        self.peer_udp, self.ident, self.udp_port = peer_udp, ident, udp_port
        self.conn: socket.socket | None = None
        self.hello: dict = {}
        self.peer_id: str | None = None
        self.peer_crypto: int | None = None

    def __enter__(self) -> socket.socket:
        udp = udp_socket(self.udp_port)
        srv = socket.create_server(("0.0.0.0", 0))
        try:
            self.conn = self._run(udp, srv)
            return self.conn
        finally:
            udp.close()
            srv.close()

    def __exit__(self, *exc) -> None:
        if self.conn:
            self.conn.close()

    def _run(self, udp: socket.socket, srv: socket.socket) -> socket.socket:
        token = os.urandom(16).hex()
        port = srv.getsockname()[1]
        sender = self.ident.device
        # Learn the receiver's id (needed for "to") from its answer to a unicast query.
        peer_ip = socket.gethostbyname(self.peer_udp[0])
        target = (peer_ip, self.peer_udp[1])
        udp.sendto(msg("query", sender, 0), target)
        end = time.monotonic() + CALLBACK_WINDOW
        next_resend = 0.0
        while time.monotonic() < end:
            now = time.monotonic()
            if self.peer_id and now >= next_resend:
                udp.sendto(msg("callback", sender, port, token=token, to=self.peer_id), target)
                next_resend = now + CALLBACK_RESEND
            ready, _, _ = select.select([udp, srv], [], [], 0.2)
            if udp in ready:
                data, addr = udp.recvfrom(2048)
                m = decode(data)
                # Only the receiver's known IP may speak for it (spec §6 sender step 2).
                if (m and m["type"] in ("announce", "query") and m["port"] and addr[0] == peer_ip
                        and is_local_address(addr[0])):
                    if self.peer_id is None:
                        self.peer_id = m["id"]
                    if m["id"] == self.peer_id:  # reply inside the firewall's response window
                        self.peer_crypto = lenient_crypto(m.get("crypto")) or 0
                        target = addr
                        udp.sendto(msg("callback", sender, port, token=token, to=self.peer_id), addr)
                        next_resend = time.monotonic() + CALLBACK_RESEND
            if srv in ready:
                conn, (from_ip, *_) = srv.accept()
                if from_ip != peer_ip:  # spec §6 step 3: closed before reading anything
                    conn.close()
                    continue
                try:
                    deadline = time.monotonic() + CALLBACK_HELLO_TIMEOUT
                    if read_exact(conn, 5, deadline) != CALLBACK_MAGIC + bytes([VERSION]):
                        raise ValueError("bad callback magic")
                    hello = read_json(conn, MAX_CALLBACK_HELLO_FRAME, deadline)
                    if hmac.compare_digest(str(hello.get("token", "")).encode(), token.encode()) and hello.get("id") == self.peer_id:
                        conn.settimeout(10)
                        self.hello = hello
                        return conn
                    raise ValueError("callback token mismatch")
                except (OSError, ValueError):
                    conn.close()
        raise ConnectionError(f"{self.peer_udp[0]} did not connect directly or back within {CALLBACK_WINDOW:.0f} s")


# ---------------------------------------------------------------- receive
def handle(conn: socket.socket, out: Path, ident: Identity, log=print) -> None:
    with conn:
        # One deadline for the hello and the first frames (spec §3, §7.2): a peer trickling a
        # byte every 29 s cannot hold one of the capped connection slots.
        deadline = time.monotonic() + RECEIVER_HANDSHAKE_DEADLINE
        hello = read_exact(conn, 5, deadline)
        if hello[:4] != MAGIC:
            return
        if hello[4] == VERSION_V1 and not ident.v0:
            try:
                stream, info, first = respond(conn, ident, deadline)
            except Refused as e:
                log(f"WARNING: {e}")
                return
        elif hello[4] == VERSION:
            if ident.require_encryption:  # refused before the offer is read
                refuse_unread(conn, "encryption_required", deadline)
                return
            stream, info = conn, {"encrypted": False}
            first = read_json(stream, deadline=deadline)
        else:
            return  # a v0 node closes on any other version (the sender then falls back)
        conn.settimeout(30)
        offer = first if isinstance(first, dict) else {}
        sender = offer.get("sender") if isinstance(offer.get("sender"), dict) else {}
        if not info["encrypted"] and sender.get("id") in ident.peers:
            write_json(stream, {"accept": False, "reason": "declined"})  # specific reason stays local
            log(f"refused plaintext offer from {sender.get('name')}: that device encrypts")
            return
        kind, data = judge(first, info, ident.links if LINKS_MODE else None)  # spec §8.3 order
        if kind == "reject":
            if data == "link_unknown":
                event(log, event="link_unknown", id=offer["link"]["id"], peer=info["peer"]["name"])
            write_json(stream, {"accept": False, "reason": data})
            return
        if kind == "blocked":
            write_json(stream, {"accept": False, "reason": "declined"})  # specific reason stays local
            log(f"WARNING: the key of {info['peer']['name']} has changed: offer refused")
            return
        if kind != "ask_files":
            handle_link_offer(stream, offer, kind, data, info, ident, out, log)
            return
        files, names = offer["files"], data
        log(f"offer from {sender.get('name')}: {describe(info)}")
        # This tool accepts automatically, so it never remembers keys on accept (TOFU needs a
        # person's yes, spec §7.5); keys are remembered when it sends or verifies.
        write_json(stream, {"accept": True})
        saved = receive_files(stream, files, names, out, sender.get("name"), log)
        if info["encrypted"]:
            note_channel_files(offer, saved, None, ident, log)


def refuse_unread(conn: socket.socket, reason: str, deadline: float) -> None:
    """Answers `reason` without reading the offer, then discards what the sender still writes
    (at most one JSON frame, by `deadline`): closing with unread bytes would reset the
    connection and could drop the Decision before the sender reads it."""
    write_json(conn, {"accept": False, "reason": reason})
    try:
        conn.shutdown(socket.SHUT_WR)
        left = MAX_FRAME + 4
        while left > 0:
            wait = deadline - time.monotonic()
            if wait <= 0:
                break
            conn.settimeout(wait)
            chunk = conn.recv(min(CHUNK, left))
            if not chunk:
                break
            left -= len(chunk)
    except OSError:
        pass


def note_channel_files(offer: dict, saved: list, link_id: str | None, ident: Identity, log) -> None:
    """Spec §8.5: a delivered files offer with a `channel` becomes a "files" inbox entry of
    that channel (published names, no contents) on nodes with links."""
    channel = offer.get("channel")
    if channel is None or not LINKS_MODE or not saved:
        return
    sender = offer["sender"]
    e = ident.inbox.push(sender["id"], sender["name"], link_id, "files", "", channel=channel, names=saved)
    event(log, event="files", **e)


def receive_files(stream, files: list, names: list, out: Path, sender_name, log, note: str = "") -> list:
    """The file loop of spec §3 after an accepting Decision, then the Result. Returns the
    published names when every file arrived (else [])."""
    out.mkdir(parents=True, exist_ok=True)
    failed, saved = [], []
    for f, name in zip(files, names):
        part, w = create_part(out, name)
        h = hashlib.sha256()
        remaining = int(f["size"])
        try:
            with w:
                while remaining:
                    chunk = stream.recv(min(CHUNK, remaining))
                    if not chunk:
                        raise ConnectionError("closed mid-file")
                    h.update(chunk)
                    w.write(chunk)
                    remaining -= len(chunk)
            if read_exact(stream, 32) == h.digest():
                final = publish_no_replace(part, out, name)
                saved.append(final.name)
            else:
                failed.append(name)
                part.unlink()
        except BaseException:
            part.unlink(missing_ok=True)
            raise
    result = {"ok": True} if not failed else {"ok": False, "error": "hash mismatch: " + ", ".join(failed)}
    write_json(stream, result)
    log(f"received {len(files) - len(failed)}/{len(files)} file(s) from {sender_name}{note}")
    return [] if failed else saved


def event(log, **fields) -> None:
    """One JSON line per link/message event on the receiver (tests parse them)."""
    log(json.dumps(fields, ensure_ascii=False))


def handle_link_offer(stream, offer: dict, kind: str, data, info: dict, ident: Identity, out: Path, log) -> None:
    """Spec §8.3 after `judge` (a v1 offer with `link` and/or `message`). This tool "asks the
    user" through --accept-links / --accept-messages (declined without them)."""
    peer, key = info["peer"], info["public"]
    link, message = offer.get("link"), offer.get("message")
    no = lambda reason: write_json(stream, {"accept": False, "reason": reason})  # noqa: E731

    def deliver(found: dict | None) -> None:
        link_id = found["id"] if found else None
        if link_id:
            ident.links.touch(link_id)  # an accepted session keeps the link alive (§8.4)
        write_json(stream, {"accept": True})
        e = ident.inbox.push(peer["id"], peer["name"], link_id, message_kind(message), message["text"],
                             channel=offer.get("channel") or "")
        write_json(stream, {"ok": True})
        event(log, event="message", **e)

    if kind == "ask_message":
        return deliver(data) if ident.accept_messages else no("declined")
    if kind == "deliver":
        return deliver(data)
    lid = link["id"]
    if kind == "ask_link":
        view, msg_view, ai = data
        if not ident.accept_links:
            event(log, event="link_declined", id=lid, peer=peer["name"])
            return no("declined")
        if not ident.links.insert({"id": lid, "peer_id": peer["id"], "peer_name": peer["name"], "key": key,
                                   "dir": view, "msg": msg_view, "ai": ai}):
            return no("busy")
        write_json(stream, {"accept": True})
        write_json(stream, {"ok": True})
        event(log, event="link_opened", id=lid, peer=peer["name"], peer_id=peer["id"], dir=view, msg=msg_view,
              ai=ai)
        return
    if kind == "close":
        if ident.links.close_from(lid, key):
            event(log, event="link_closed", id=lid, peer=peer["name"])
        write_json(stream, {"accept": True})
        write_json(stream, {"ok": True})
        return
    found, names = data  # "link_files": no question (spec §8.3)
    ident.links.touch(lid)
    write_json(stream, {"accept": True})
    saved = receive_files(stream, offer["files"], names, out, peer["name"], log, note=f" on link {lid}")
    note_channel_files(offer, saved, lid, ident, log)


def _handle_logged(conn: socket.socket, out: Path, ident: Identity) -> None:
    try:
        handle(conn, out, ident)
    except (OSError, ValueError, KeyError) as e:
        print(f"connection failed: {e}", file=sys.stderr)


def receive(out: Path, port: int, ident: Identity, announce: bool = True, udp_port: int = DISCOVERY_PORT) -> None:
    srv = socket.create_server(("0.0.0.0", port), reuse_port=hasattr(socket, "SO_REUSEPORT"))
    port = srv.getsockname()[1]
    if announce:
        threading.Thread(target=announcer, args=(ident, port, out, udp_port), daemon=True).start()
    print(f"receiving as {ident.device['name']!r} on port {port} into {out}", flush=True)
    if not ident.v0:
        print(f"fingerprint {ident.fingerprint}", flush=True)
    limit = ConnectionLimit()
    while True:
        conn, (ip, *_) = srv.accept()
        if not limit.acquire(ip):
            conn.close()
            continue

        def run(conn=conn, ip=ip) -> None:
            try:
                _handle_logged(conn, out, ident)
            finally:
                limit.release(ip)

        threading.Thread(target=run, daemon=True).start()


# ---------------------------------------------------------------- discovery
def msg(kind: str, device: dict, port: int, **extra: str) -> bytes:
    crypto = {} if V0_MODE else {"crypto": CRYPTO_VERSION, **({"links": LINKS_VERSION} if LINKS_MODE else {})}
    return json.dumps({"hoppy": VERSION, "type": kind, **device, "port": port, **extra, **crypto},
                      separators=(",", ":"), ensure_ascii=False).encode()


def decode(data: bytes) -> dict | None:
    """Valid v0 discovery datagram or None (spec §2 rule 5, §6)."""
    try:
        m = json.loads(data)
    except ValueError:
        return None
    if not isinstance(m, dict) or m.get("hoppy") != VERSION or m.get("type") not in ("announce", "query", "bye", "callback"):
        return None
    port, ident = m.get("port"), m.get("id")
    if not isinstance(port, int) or isinstance(port, bool) or not 0 <= port <= 65535 or not isinstance(ident, str) or not ident:
        return None
    if m["type"] == "callback":
        to = m.get("to")
        if port == 0 or not valid_token(m.get("token")) or not isinstance(to, str) or not to:
            return None
    return m


def udp_socket(bind_port: int) -> socket.socket:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM, socket.IPPROTO_UDP)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    if hasattr(socket, "SO_REUSEPORT"):
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    s.bind(("0.0.0.0", bind_port))
    if bind_port == DISCOVERY_PORT:
        mreq = struct.pack("4s4s", socket.inet_aton(MCAST), socket.inet_aton("0.0.0.0"))
        s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, mreq)
    return s


def broadcast(s: socket.socket, payload: bytes) -> None:
    for target in (MCAST, "255.255.255.255"):
        try:
            s.sendto(payload, (target, DISCOVERY_PORT))
        except OSError:
            pass


def announcer(ident: Identity, port: int, out: Path | None = None, udp_port: int = DISCOVERY_PORT) -> None:
    device = ident.device
    s = udp_socket(udp_port)
    s.settimeout(0.5)
    limiter = CallbackLimiter()
    broadcast(s, msg("query", device, port))
    next_announce = 0.0
    while True:
        if time.monotonic() >= next_announce:
            broadcast(s, msg("announce", device, port))
            next_announce = time.monotonic() + 5
        try:
            data, addr = s.recvfrom(2048)
        except socket.timeout:
            continue
        m = decode(data)
        if not m or m["id"] == device["id"]:
            continue
        if m["type"] == "bye":
            ident.links.bye(m["id"])  # spec §8.4
        else:  # a valid announce, query or callback (any `to`): a sign of life of its `id` (§8.4)
            ident.links.saw(m["id"])
        if m["type"] == "query":
            s.sendto(msg("announce", device, port), addr)
        elif (m["type"] == "callback" and out is not None and port and m["to"] == device["id"]
              and is_local_address(addr[0]) and limiter.admit(addr[0], m["token"])):
            # Connect to the datagram's source IP, never to an address from the JSON.
            threading.Thread(target=answer_callback, daemon=True,
                             args=(addr[0], m["port"], m["token"], ident, out, limiter)).start()


def peers(wait: float, seeds: list[str], protected: frozenset = frozenset()) -> dict:
    device = me()
    s = udp_socket(0)  # send-only node (spec §2 rule 6)
    s.settimeout(0.2)
    payload = msg("query", device, 0)
    broadcast(s, payload)
    for seed in seeds:
        host, _, p = seed.partition(":")
        s.sendto(payload, (host, int(p or DISCOVERY_PORT)))
    found: dict = {}
    end = time.monotonic() + wait
    while time.monotonic() < end:
        try:
            data, addr = s.recvfrom(2048)
        except socket.timeout:
            continue
        m = decode(data)
        if m and m["type"] in ("announce", "query") and m["port"]:
            remember_peer(found, m["id"], {**m, "ip": addr[0]}, protected)
    return found


def ip_key(ip: str) -> str:
    """Source IP for the per-IP cap: IPv4-mapped IPv6 (`::ffff:a.b.c.d`) is the IPv4 address."""
    try:
        a = ipaddress.ip_address(ip.split("%")[0])
    except ValueError:
        return ip
    mapped = getattr(a, "ipv4_mapped", None)
    return str(mapped or a)


def remember_peer(table: dict, peer_id: str, entry: dict, protected: frozenset = frozenset()) -> bool:
    """Spec §2 rule 7 (this short-lived listing has no expiry); `entry["ip"]` is the source IP.
    An unprotected id is ignored when MAX_PEERS_PER_IP other ids came from its IP (a listed id
    heard again from the same IP is refreshed; loopback is exempt). At MAX_PEERS the dict order is the order heard:
    a new id evicts the unprotected peer heard least recently; if only protected peers are
    left, an unprotected id is ignored (a protected one replaces the oldest). True if recorded."""
    ip = ip_key(entry["ip"])
    old = table.get(peer_id)
    loopback = ip.startswith("127.") or ip == "::1"  # this machine (tests, several nodes): exempt
    if peer_id not in protected and not loopback and not (old and ip_key(old["ip"]) == ip):
        if sum(1 for k, e in table.items() if k != peer_id and ip_key(e["ip"]) == ip) >= MAX_PEERS_PER_IP:
            return False
    if old is None:
        while len(table) >= MAX_PEERS:
            victim = next((k for k in table if k not in protected), None)
            if victim is None:
                if peer_id not in protected:
                    return False
                victim = next(iter(table))
            del table[victim]
    table.pop(peer_id, None)
    table[peer_id] = entry
    return True


# ---------------------------------------------------------------- selftest
def selftest_peer_table() -> int:
    """Spec §2 rule 7: total cap, per-IP cap (IPv4-mapped = IPv4), protected peers."""
    bad = 0

    def nth(i: int) -> dict:
        return {"ip": f"10.0.{i // 250}.{1 + i % 250}"}

    def fail(what: str) -> None:
        nonlocal bad
        bad += 1
        print(f"FAIL peer table: {what}")

    table: dict = {}
    for i in range(MAX_PEERS + 3):  # 3 too many: p1, p2, p3 go
        remember_peer(table, f"p{i}", nth(i))
        if i == 5:
            remember_peer(table, "p0", nth(0))  # heard again: now newer than p1…p5
    if len(table) != MAX_PEERS or "p0" not in table or "p3" in table or "p4" not in table:
        fail("cap")
    table = {}
    one = {"ip": "192.168.1.5"}
    for i in range(MAX_PEERS_PER_IP):
        remember_peer(table, f"a{i}", one)
    if remember_peer(table, "extra", one) or remember_peer(table, "mapped", {"ip": "::ffff:192.168.1.5"}):
        fail("per-IP cap")
    if not remember_peer(table, "a0", {"ip": "::ffff:192.168.1.5"}) or list(table)[-1] != "a0":
        fail("refresh of a listed id")
    if not remember_peer(table, "known", one, frozenset({"known"})):
        fail("protected id exempt from the per-IP cap")
    lo = ["127.0.0.1"] * 8 + ["::1", "::ffff:127.0.0.1"]
    if not all(remember_peer(table, f"lo{i}", {"ip": ip}) for i, ip in enumerate(lo)):
        fail("loopback exempt from the per-IP cap")
    table = {}
    known = frozenset({"trusted"})
    remember_peer(table, "trusted", {"ip": "192.168.1.2"}, known)
    remember_peer(table, "stranger", {"ip": "192.168.1.3"}, known)
    for i in range(300):
        remember_peer(table, f"fake-{i}", nth(i), known)
    if len(table) != MAX_PEERS or "trusted" not in table or "stranger" in table or "fake-299" not in table:
        fail("protected peer through a flood")
    everyone = frozenset(f"k{i}" for i in range(MAX_PEERS)) | {"k-new"}
    table = {}
    for i in range(MAX_PEERS):
        remember_peer(table, f"k{i}", nth(i), everyone)
    if remember_peer(table, "fake", {"ip": "10.9.9.9"}, everyone) or "fake" in table:
        fail("all protected: unprotected newcomer ignored")
    if not remember_peer(table, "k-new", {"ip": "10.9.9.9"}, everyone) or "k0" in table:
        fail("all protected: protected newcomer replaces the oldest")
    return bad


def selftest() -> int:
    vectors = json.loads((ROOT / "docs" / "test-vectors.json").read_text())
    bad = 0
    for case in vectors["sanitize"]:
        got = sanitize(case["input"])
        if got != case["output"]:
            bad += 1
            print(f"FAIL sanitize({case['input']!r}) = {got!r}, want {case['output']!r}")
    # Spec §4: lone surrogates are not names; every result (+ part suffix + clash counter)
    # fits 255 bytes and 255 UTF-16 units.
    if sanitize("a\ud800.txt") is not None:
        bad += 1
        print("FAIL sanitize accepted a lone surrogate")
    for unit in ("a", "è", "日", "🐰", "👩‍💻"):
        for ext in ("", ".txt", ".日本語", ".🐰🐰🐰🐰🐰"):
            out = sanitize(unit * 400 + ext) or ""
            worst = out + " (4294967295).hoppy-part"
            if not out or len(out.encode()) > MAX_NAME_BYTES or len(worst.encode()) > 255 \
                    or len(worst.encode("utf-16-le")) // 2 > 255:
                bad += 1
                print(f"FAIL sanitize length for {unit!r}{ext!r}: {len(out.encode())} bytes")
    bad += selftest_peer_table()
    sizes = vectors["offer_sizes"]
    if sizes["max_bytes"] != MAX_OFFER_BYTES:
        bad += 1
        print("FAIL offer_sizes max_bytes")
    for case in sizes["cases"]:
        for encrypted in (False, True):
            got = offer_shape(json.loads(case["json"]), encrypted)
            if got != case["reason"]:
                bad += 1
                print(f"FAIL offer size {case['json'][-60:]} encrypted={encrypted}: {got}, want {case['reason']}")
    ex = vectors["offer_example"]
    for name, content in ex["files_content_utf8"].items():
        if hashlib.sha256(content.encode()).hexdigest() != ex["sha256_hex"][name]:
            bad += 1
            print(f"FAIL sha256 vector for {name}")
    cb = vectors["callback_example"]
    m = decode(cb["datagram_json"].encode())
    if not m or m["type"] != "callback":
        bad += 1
        print("FAIL callback datagram vector rejected")
    else:
        dev = {k: m[k] for k in ("id", "name", "platform")}
        global V0_MODE
        V0_MODE, saved = True, V0_MODE
        if msg("callback", dev, m["port"], token=m["token"], to=m["to"]).decode() != cb["datagram_json"]:
            bad += 1
            print("FAIL callback datagram encoding")
        V0_MODE = saved
    for raw in cb["invalid_datagrams"]:
        if decode(raw.encode()) is not None:
            bad += 1
            print(f"FAIL accepted invalid callback datagram {raw}")
    h = json.loads(cb["hello_json"])
    if callback_hello(h["id"], h["token"], crypto=False).hex() != cb["hello_hex"]:
        bad += 1
        print("FAIL callback hello bytes")
    if decode(msg("callback", me(), 1, token="ab" * 16, to="x")) is None or valid_token("AB" * 16):
        bad += 1
        print("FAIL token validation")
    lim = CallbackLimiter()
    a = "10.0.0.1"
    checks = [lim.admit(a, "t1", 0), not lim.admit(a, "t2", 0)]
    lim.release(a)
    checks += [lim.admit(a, "t1", 0)]  # failed connect: same token may retry
    lim.mark_used("t1", 0)
    lim.release(a)
    checks += [not lim.admit(a, "t1", 0)]  # connected back: re-sends ignored
    for i in range(MAX_CALLBACKS_PER_MINUTE - 2):
        checks.append(lim.admit(a, f"t{i + 3}", 0))
        lim.release(a)
    checks += [not lim.admit(a, "fresh", 0)]  # per-IP cap
    checks += [lim.admit(f"10.0.1.{i}", f"u{i}", 0)
               for i in range(MAX_CALLBACKS_PER_MINUTE_TOTAL - MAX_CALLBACKS_PER_MINUTE)]
    checks += [not lim.admit("10.0.2.1", "v", 0), lim.admit("10.0.2.1", "v", 61)]  # global cap
    checks += [not lim.admit("10.0.2.2", "t1", 61), lim.admit("10.0.2.2", "t1", 181)]
    checks += [callback_listener_checks()]
    checks += [is_local_address(a) for a in ("127.0.0.1", "192.168.1.2", "100.64.0.1", "fe80::1", "fd00::1")]
    checks += [not is_local_address(a) for a in ("8.8.8.8", "100.128.0.1", "2001:db8::1")]
    if not all(checks):
        bad += 1
        print(f"FAIL callback limits/addresses: {checks}")
    if not receiver_limit_checks():
        bad += 1
        print("FAIL connection caps / no-overwrite publish")
    bad += rfc_checks()
    bad += v1_checks(vectors["v1"])
    bad += links_checks(vectors["links"])
    print("selftest:", "OK" if not bad else f"{bad} failure(s)")
    return 1 if bad else 0


def receiver_limit_checks() -> bool:
    """Connection caps and no-overwrite publish under parallel receives (Rust/Kotlin: same tests)."""
    import tempfile
    lim = ConnectionLimit()
    checks = [all(lim.acquire("192.168.1.9") for _ in range(MAX_CONNECTIONS_PER_IP))]
    checks += [not lim.acquire("192.168.1.9"), not lim.acquire("::ffff:192.168.1.9")]
    checks += [all(lim.acquire(f"10.0.0.{i}") for i in range(MAX_CONNECTIONS - MAX_CONNECTIONS_PER_IP))]
    checks += [not lim.acquire("10.9.9.9")]
    lim.release("192.168.1.9")
    checks += [lim.acquire("10.9.9.9")]
    with tempfile.TemporaryDirectory() as tmp:
        d = Path(tmp)
        (d / "a.txt").write_text("already here")
        n = 12
        barrier = threading.Barrier(n)
        got: list[Path] = []

        def one(i: int) -> None:
            part = d / f"part{i}"
            part.write_text(f"content {i}")
            barrier.wait()
            got.append(publish_no_replace(part, d, "a.txt"))

        threads = [threading.Thread(target=one, args=(i,)) for i in range(n)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        checks += [len(set(got)) == n, (d / "a.txt").read_text() == "already here",
                   sorted(p.read_text() for p in got) == sorted(f"content {i}" for i in range(n)),
                   len(list(d.iterdir())) == n + 1]
        # Plaintext disabled: refused right after the v0 hello, before any offer is sent.
        a, b = socket.socketpair()
        strict = Identity(me("selftest-rx"), require_encryption=True)
        t = threading.Thread(target=handle, args=(b, d, strict, lambda *_: None), daemon=True)
        t.start()
        a.settimeout(5)
        a.sendall(MAGIC + bytes([VERSION]))
        checks += [read_json(a).get("reason") == "encryption_required"]
        a.close()
        t.join(5)
    return all(checks)


def rfc_checks() -> int:
    """Known-answer tests of the primitives (RFC 7748 §5.2/§6.1, RFC 8439 §2.5.2/§2.8.2,
    RFC 4231 case 2, RFC 5869 case 1)."""
    bad = 0

    def check(label: str, got: bytes, want_hex: str) -> None:
        nonlocal bad
        if got.hex() != want_hex:
            bad += 1
            print(f"FAIL {label}: {got.hex()}")

    check("x25519 rfc7748 5.2", x25519(
        bytes.fromhex("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4"),
        bytes.fromhex("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")),
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552")
    alice = bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
    bob = bytes.fromhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
    check("x25519 alice pub", x25519_public(alice), "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    check("x25519 shared", x25519(alice, x25519_public(bob)),
          "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
    check("poly1305 rfc8439 2.5.2", poly1305(
        bytes.fromhex("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b"),
        b"Cryptographic Forum Research Group"), "a8061dc1305136c6c22b8baf0c0127a9")
    key = bytes(range(0x80, 0xA0))
    nonce = bytes.fromhex("070000004041424344454647")
    aad = bytes.fromhex("50515253c0c1c2c3c4c5c6c7")
    pt = (b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, "
          b"sunscreen would be it.")
    sealed = aead_encrypt(key, nonce, aad, pt)
    check("aead rfc8439 2.8.2 tag", sealed[-16:], "1ae10b594f09e26a7e902ecbd0600691")
    check("aead rfc8439 2.8.2 ct[:16]", sealed[:16], "d31a8d34648e60db7b86afbc53ef7ec2")
    if aead_decrypt(key, nonce, aad, sealed) != pt:
        bad += 1
        print("FAIL aead roundtrip")
    try:
        aead_decrypt(key, nonce, aad, sealed[:-1] + bytes([sealed[-1] ^ 1]))
        bad += 1
        print("FAIL aead accepted a bad tag")
    except ValueError:
        pass
    check("hmac rfc4231 case 2", hmac_sha256(b"Jefe", b"what do ya want for nothing?"),
          "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
    check("hkdf rfc5869 case 1", hkdf_rfc5869(bytes(range(13)), b"\x0b" * 22, bytes(range(0xF0, 0xFA)), 42),
          "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865")
    check("base32 rfc4648", base32(b"foobar").encode(), b"MZXW6YTBOI".hex())
    return bad


def v1_checks(want: dict) -> int:
    """Regenerates the v1 vectors and compares them with docs/test-vectors.json, then runs
    an in-memory session and a few parser checks."""
    bad = 0
    got = v1_vectors()
    for key in got:
        if got[key] != want.get(key):
            bad += 1
            print(f"FAIL v1 vector {key!r} differs (python3 tools/hoppy_ref.py vectors --v1)")
    for i, row in enumerate(want["sas_emoji"]):
        e = row["emoji"]
        if len(e) != 1 or row["codepoints"] != f"U+{ord(e):04X}" or not unicodedata.name(e, ""):
            bad += 1
            print(f"FAIL emoji row {i}: must be one named code point")
    if len({r["emoji"] for r in want["sas_emoji"]}) != 64 or len({r["it"] for r in want["sas_emoji"]}) != 64 \
            or len({r["en"] for r in want["sas_emoji"]}) != 64:
        bad += 1
        print("FAIL emoji table: 64 distinct emoji and names")
    neg = want["negative"]
    hs_v, keys = want["handshake"], want["keys"]

    def fresh() -> tuple[NoiseXX, NoiseXX]:
        i = NoiseXX(True, bytes.fromhex(keys["initiator"]["static_private"]),
                    bytes.fromhex(keys["initiator"]["ephemeral_private"]))
        r = NoiseXX(False, bytes.fromhex(keys["responder"]["static_private"]),
                    bytes.fromhex(keys["responder"]["ephemeral_private"]))
        r.read_msg1(i.write_msg1(hs_v["msg1_payload"].encode()))
        return i, r

    def rejects(label: str, fn) -> None:
        nonlocal bad
        try:
            fn()
        except ValueError:
            return
        bad += 1
        print(f"FAIL accepted negative vector {label}")

    def bad_commit() -> None:
        i, r = fresh()
        i.read_msg2(r.write_msg2(hs_v["msg2_payload"].encode()))
        _, n = parse_identity(r.read_msg3(bytes.fromhex(neg["msg3_bad_commitment_hex"])))
        their = bytes.fromhex(json.loads(hs_v["msg1_payload"])["commit"])
        if not hmac.compare_digest(commit(n), their):
            raise ValueError("SAS commitment mismatch")

    def tampered3() -> None:
        i, r = fresh()
        i.read_msg2(r.write_msg2(hs_v["msg2_payload"].encode()))
        r.read_msg3(bytes.fromhex(neg["msg3_tampered_hex"]))

    def tampered2() -> None:
        i, r = fresh()
        r.write_msg2(hs_v["msg2_payload"].encode())
        i.read_msg2(bytes.fromhex(neg["msg2_tampered_hex"]))

    class Buf:
        def __init__(self, b: bytes) -> None:
            self.b = b

        def recv(self, n: int) -> bytes:
            out, self.b = self.b[:n], self.b[n:]
            return out

        def settimeout(self, t) -> None:
            pass

    rejects("msg1_low_order", lambda: NoiseXX(False, os.urandom(32)).read_msg1(bytes.fromhex(neg["msg1_low_order_hex"])))
    rejects("msg2_tampered", tampered2)
    rejects("msg3_tampered", tampered3)
    rejects("msg3_bad_commitment", bad_commit)
    rejects("frame_too_long", lambda: read_frame(Buf(bytes.fromhex(neg["handshake_frame_too_long_hex"]) + b"x" * 2049),
                                                 MAX_HANDSHAKE_MESSAGE))
    for name in ("transport_empty_hex", "transport_short_hex"):
        ns = NoiseSocket(Buf(bytes.fromhex(neg[name])), CipherState(), CipherState(b"\x00" * 32))
        rejects(name, lambda: ns.recv(1))
    for pt in neg["low_order_points"]:
        if not is_low_order(bytes.fromhex(pt)):
            bad += 1
            print(f"FAIL low-order point accepted {pt}")
    if is_low_order(bytes.fromhex(keys["initiator"]["static_public"])):
        bad += 1
        print("FAIL a valid key was called low-order")
    g = HandshakeGuard()
    checks = [g.admit("a", 0)] + [g.record_abort("a", 0) > 0 for _ in range(MAX_ABORTS_PER_IP)]
    checks += [not g.admit("a", 1), g.admit("b", 1), not g.admit("a", 59), g.admit("a", 61)]
    for k in range(MAX_ABORTS_TOTAL):
        g.record_abort(f"10.0.0.{k}", 100)
    checks += [not g.admit("c", 100), g.admit("c", 161)]
    if not all(checks):
        bad += 1
        print(f"FAIL handshake guard: {checks}")
    if display_text("a\u202eb\u200d\x07 ", 10) != "ab\u200d":
        bad += 1
        print("FAIL display_text")
    rejects("id with bidi", lambda: parse_identity(b'{"id":"x\\u202e","name":"n","platform":"p","nonce":"' + b"00" * 32 + b'"}'))
    rejects("non-string name", lambda: parse_identity(b'{"id":"x","name":1,"platform":"p","nonce":"' + b"00" * 32 + b'"}'))
    # Tampering and replay are rejected by the transport.
    a = NoiseXX(True, os.urandom(32))
    b = NoiseXX(False, os.urandom(32))
    b.read_msg1(a.write_msg1(b"{}"))
    a.read_msg2(b.write_msg2(b"{}"))
    b.read_msg3(a.write_msg3(b"{}"))
    (atx, _), (_, brx) = a.split(), b.split()
    c1 = atx.encrypt(b"", b"hello")
    for bad_msg in (c1[:-1] + bytes([c1[-1] ^ 1]),):
        try:
            CipherState(brx.k).decrypt(b"", bad_msg)
            bad += 1
            print("FAIL tampered transport message accepted")
        except ValueError:
            pass
    if brx.decrypt(b"", c1) != b"hello":
        bad += 1
        print("FAIL transport roundtrip")
    try:
        brx.decrypt(b"", c1)  # replay: counter moved on
        bad += 1
        print("FAIL replayed transport message accepted")
    except ValueError:
        pass
    return bad


def _vec_secret(label: str) -> bytes:
    return hashlib.sha256(f"hoppy-v1-vector {label}".encode()).digest()


def v1_vectors() -> dict:
    """Deterministic v1 vectors (spec §7): fixed keys/nonces → exact bytes."""
    dev_i = {"id": "00000000-0000-4000-8000-000000000001", "name": "Phone", "platform": "android"}
    dev_r = {"id": "00000000-0000-4000-8000-000000000002", "name": "PC", "platform": "windows"}
    keys = {}
    for who, dev in (("initiator", dev_i), ("responder", dev_r)):
        s = _vec_secret(f"{who} static")
        keys[who] = {"device": dev, "static_private": s.hex(), "static_public": x25519_public(s).hex(),
                     "fingerprint": fingerprint(x25519_public(s)),
                     "ephemeral_private": _vec_secret(f"{who} ephemeral").hex(),
                     "sas_nonce": _vec_secret(f"{who} nonce").hex()}
    ki, kr = keys["initiator"], keys["responder"]
    i = NoiseXX(True, bytes.fromhex(ki["static_private"]), bytes.fromhex(ki["ephemeral_private"]))
    r = NoiseXX(False, bytes.fromhex(kr["static_private"]), bytes.fromhex(kr["ephemeral_private"]))
    n_i, n_r = bytes.fromhex(ki["sas_nonce"]), bytes.fromhex(kr["sas_nonce"])
    p1 = json.dumps({"commit": commit(n_i).hex()}, separators=(",", ":")).encode()
    p2, p3 = identity_payload(dev_r, n_r), identity_payload(dev_i, n_i)
    m1 = i.write_msg1(p1)
    r.read_msg1(m1)
    m2 = r.write_msg2(p2)
    h2 = r.h
    i.read_msg2(m2)
    m3 = i.write_msg3(p3)
    r.read_msg3(m3)
    (itx, irx), (rtx, rrx) = i.split(), r.split()
    offer = json.dumps({"sender": dev_i, "files": [{"name": "a.txt", "size": 5}]}, separators=(",", ":")).encode()
    accept = b'{"accept":true}'
    transport = []
    for frm, cs, body in (("initiator", itx, offer), ("responder", rtx, accept)):
        plain = struct.pack(">I", len(body)) + body
        transport.append({"from": frm, "nonce": 0, "plaintext_hex": plain.hex(),
                          "message_hex": frame(cs.encrypt(b"", plain)).hex()})
    sas = sas_render(sas_value(h2, n_i, n_r))
    # Negative cases: a responder/initiator in the state of the positive run must reject these.
    other = NoiseXX(True, bytes.fromhex(ki["static_private"]), bytes.fromhex(ki["ephemeral_private"]))
    other_r = NoiseXX(False, bytes.fromhex(kr["static_private"]), bytes.fromhex(kr["ephemeral_private"]))
    other_r.read_msg1(other.write_msg1(p1))
    other.read_msg2(other_r.write_msg2(p2))
    bad_commit_msg3 = other.write_msg3(identity_payload(dev_i, _vec_secret("initiator other nonce")))
    flip = lambda m, i: m[:i] + bytes([m[i] ^ 1]) + m[i + 1:]  # noqa: E731
    p25519 = P25519.to_bytes(32, "little")
    negative = {
        "_comment": "Each must be rejected. msg2/msg3 cases: by the side that reads them, in the state of the "
                    "positive handshake above (same keys and payloads). frame cases: by any reader.",
        "msg1_low_order_hex": ("00" * 32) + p1.hex(),
        "msg2_tampered_hex": flip(m2, len(m2) - 1).hex(),
        "msg3_tampered_hex": flip(m3, 40).hex(),
        "msg3_bad_commitment_hex": bad_commit_msg3.hex(),
        "handshake_frame_too_long_hex": struct.pack(">H", MAX_HANDSHAKE_MESSAGE + 1).hex(),
        "transport_empty_hex": frame(CipherState(_hkdf2(i.ck, b"")[0]).encrypt(b"", b"")).hex(),
        "transport_short_hex": "000501020304 05".replace(" ", ""),
        "low_order_points": [
            "00" * 32, "01" + "00" * 31,
            "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
            "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
            (int.from_bytes(p25519, "little") - 1).to_bytes(32, "little").hex(), p25519.hex(),
            (int.from_bytes(p25519, "little") + 1).to_bytes(32, "little").hex(),
        ],
        "busy_reply_hex": "0000",
    }
    code = "00112233445566778899aabbccddeeff"
    hello_json = json.dumps({"id": dev_r["id"], "token": code, "crypto": 1}, separators=(",", ":"))
    return {
        "_comment": "Spec §7 (protocol v1). Generated by `python3 tools/hoppy_ref.py vectors --v1`; Rust "
                    "(crypto.rs, session.rs, protocol.rs) and the Python selftest check every field. Private "
                    "keys here are test-only values derived from fixed labels.",
        "keys": keys,
        "handshake": {
            "protocol_name": NOISE_NAME.decode(), "prologue_hex": PROLOGUE.hex(),
            "msg1_payload": p1.decode(), "msg2_payload": p2.decode(), "msg3_payload": p3.decode(),
            "msg1_hex": m1.hex(), "msg2_hex": m2.hex(), "msg3_hex": m3.hex(),
            "h2_hex": h2.hex(), "h_hex": i.h.hex(),
        },
        "sas": {k: sas[k] for k in ("value", "emoji", "text", "it", "en")},
        "transport": transport,
        "sas_values": [{k: sas_render(v)[k] for k in ("value", "emoji", "text")}
                       for v in (0, 1, 63, 64, 0x123456, 9_999_999, 0xFFFFFF)],
        "discovery": {
            "announce_json": json.dumps({"hoppy": 0, "type": "announce", **dev_r, "port": 47471, "crypto": 1},
                                        separators=(",", ":")),
            "callback_json": json.dumps({"hoppy": 0, "type": "callback", **dev_i, "port": 50123, "token": code,
                                         "to": dev_r["id"], "crypto": 1}, separators=(",", ":")),
            "callback_hello_json": hello_json,
            "lenient_crypto": [
                {"value": v, "crypto": lenient_crypto(v)}
                for v in (True, False, -1, 1.5, "1", None, {"v": 2}, 300, 2, 0)
            ],
            "callback_hello_hex": (CALLBACK_MAGIC + b"\x00" + struct.pack(">I", len(hello_json))
                                   + hello_json.encode()).hex(),
        },
        "negative": negative,
        "sas_emoji": [{"index": n, "emoji": e, "codepoints": f"U+{ord(e):04X}", "it": it, "en": en}
                      for n, (e, it, en) in enumerate(SAS_EMOJI)],
    }


def callback_listener_checks() -> bool:
    """Sender side of spec §6 step 3 on loopback: oversized, non-object and slow hellos are
    closed cleanly; a connection from another IP (127.0.0.2) is closed unread."""
    sender = Identity(me("selftest-tx"))
    rx_udp = udp_socket(0)
    rx_udp.settimeout(3)
    cb = callback_connect(("127.0.0.1", rx_udp.getsockname()[1]), sender)
    result: dict = {}
    t = threading.Thread(target=lambda: result.update(conn=_try(cb.__enter__)), daemon=True)
    t.start()
    rx = me("selftest-rx")
    ok = True
    try:
        _, s_addr = rx_udp.recvfrom(2048)  # the sender's unicast query
        rx_udp.sendto(msg("announce", rx, 1), s_addr)
        while True:
            m = decode(rx_udp.recvfrom(2048)[0])
            if m and m["type"] == "callback":
                break
        target = ("127.0.0.1", m["port"])

        def closed_quickly(payload: bytes, src: str = "127.0.0.1", within: float = 1.5) -> bool:
            c = socket.socket()
            try:
                c.bind((src, 0))
            except OSError:
                return True  # no 127.0.0.2 here (macOS): skip
            c.connect(target)
            c.sendall(payload)
            c.settimeout(5)
            t0 = time.monotonic()
            try:
                rest = c.recv(1)
            except OSError:
                rest = b""
            c.close()
            return rest == b"" and time.monotonic() - t0 < within

        hdr = CALLBACK_MAGIC + bytes([VERSION])
        ok &= closed_quickly(hdr + struct.pack(">I", MAX_CALLBACK_HELLO_FRAME + 1))
        ok &= closed_quickly(hdr + struct.pack(">I", 5) + b"[1,2]")
        ok &= closed_quickly(hdr + struct.pack(">I", 3) + b'"x"')
        ok &= closed_quickly(callback_hello(rx["id"], m["token"]), src="127.0.0.2")
        ok &= closed_quickly(hdr + b"\0\0", within=CALLBACK_HELLO_TIMEOUT + 1.5)  # stalls
        good = socket.create_connection(target)
        good.sendall(callback_hello(rx["id"], m["token"]))
        t.join(5)
        ok &= isinstance(result.get("conn"), socket.socket) and cb.hello.get("crypto") == CRYPTO_VERSION
        good.close()
    except (OSError, ValueError) as e:
        print(f"callback listener check: {e}")
        ok = False
    finally:
        rx_udp.close()
        cb.__exit__(None, None, None)
    return ok


def _try(fn):
    try:
        return fn()
    except (OSError, ConnectionError) as e:
        return e


def links_vectors() -> dict:
    """Spec §8 vectors: capability fields and which Offers are valid (v1 session)."""
    dev_i = {"id": "00000000-0000-4000-8000-000000000001", "name": "Phone", "platform": "android"}
    dev_r = {"id": "00000000-0000-4000-8000-000000000002", "name": "PC", "platform": "windows"}
    lid = "00112233445566778899aabbccddeeff"
    j = lambda o: json.dumps(o, separators=(",", ":"), ensure_ascii=False)  # noqa: E731
    offer = lambda files=(), **extra: j({"sender": dev_i, "files": list(files), **extra})  # noqa: E731
    a_txt = [{"name": "a.txt", "size": 5}]
    op = lambda o, **kw: {"op": o, "id": lid, **kw}  # noqa: E731
    text = lambda t, kind="text": {"kind": kind, "text": t}  # noqa: E731
    valid = [
        offer(link=op("open", dir="both", ai="ask")),
        offer(link=op("open", dir="send", ai="off")),
        offer(link=op("open", dir="recv", ai="auto")),
        offer(link=op("close")),
        offer(a_txt, link=op("use")),
        offer(link=op("use"), message=text("ciao 🐰")),
        offer(message=text("Summarise the file I sent", "prompt")),
        offer(message=text("é" * (MAX_MESSAGE_BYTES // 2))),  # exactly 65 536 bytes, 32 768 characters
        # Spec §8.6: separate directions (member order op, id, dir, ai, msg).
        offer(link=op("open", dir="send", ai="ask", msg="both")),  # files one way, messages both
        offer(link=op("open", dir="none", ai="auto", msg="both")),  # messages only
        offer(link=op("open", dir="both", ai="ask", msg="none")),  # files only (ai unused)
        offer(link=op("open", dir="recv", ai="off", msg="send")),  # ai off refuses messages anyway
        offer(link=op("open", dir="none", ai="ask", msg="recv")),
        offer(link=op("open", dir="both", ai="auto", msg="both")),  # msg equal to dir
    ]
    lenient = [
        {"json": offer(message={"kind": "shout", "text": "hi"}), "message_kind": "text"},
        {"json": offer(message={"text": "hi"}), "message_kind": "text"},
        {"json": offer(message={"kind": 7, "text": "hi"}), "message_kind": "text"},
        {"json": offer(link={**op("close"), "future": 1}), "message_kind": None},
        {"json": offer(channel=None, message=text("hi")), "message_kind": "text"},  # null = default channel
        {"json": offer(link=op("open", dir="both", ai="ask", msg=None)), "message_kind": None},  # null msg = dir
    ]
    # Spec §8.5 channels. Field order: sender, files, link, channel, message.
    channel_valid = [
        offer(link=op("use"), channel="hoppy-website", message=text("ciao", "prompt")),
        offer(channel="A.b_c-9", message=text("hi")),
        offer(a_txt, channel="docs"),
        offer(a_txt, link=op("use"), channel="x" * MAX_CHANNEL_LEN),
        offer(channel=".", message=text("hi")),
    ]
    channel_bad = [
        offer(channel="", message=text("hi")),
        offer(channel="x" * (MAX_CHANNEL_LEN + 1), message=text("hi")),
        offer(channel="a b", message=text("hi")),
        offer(channel="a/b", message=text("hi")),
        offer(channel="caffè", message=text("hi")),
        offer(channel="ｈｏｐｐｙ", message=text("hi")),
        offer(channel="a\nb", message=text("hi")),
        offer(channel=5, message=text("hi")),
        offer(channel=True, message=text("hi")),
        offer(channel=["a"], message=text("hi")),
        offer(channel={"name": "a"}, message=text("hi")),
        offer(a_txt, channel="a b"),
        offer(link=op("open", dir="both", ai="ask"), channel="a"),
        offer(link=op("close"), channel="a"),
        offer(channel="a"),
        offer(a_txt, channel="a", message=text("hi")),
    ]
    bad = [
        offer(a_txt, link=op("open", dir="both", ai="ask")),
        offer(link=op("open", dir="both", ai="ask"), message=text("hi")),
        offer(link=op("open", ai="ask")),
        offer(link=op("open", dir="both")),
        offer(a_txt, link=op("close")),
        offer(link=op("close"), message=text("hi")),
        offer(link=op("close", dir="both")),
        offer(link=op("use", ai="auto")),
        offer(link=op("use", dir="send")),
        offer(link=op("use")),
        offer(a_txt, link=op("use"), message=text("hi")),
        offer(a_txt, message=text("hi")),
        offer(message=text("")),
        offer(message=text("é" * (MAX_MESSAGE_BYTES // 2 + 1))),  # 65 538 bytes, only 32 769 characters
        offer(message={"kind": "text", "text": 5}),
        offer(message="hi"),
        offer(link="use"),
        offer(link=op("reopen")),
        offer(link=op("open", dir="sideways", ai="ask")),
        offer(link=op("open", dir="both", ai="maybe")),
        offer(link={"op": "use", "id": lid.upper()}),
        offer(link={"op": "use", "id": lid[:-1]}),
        offer(link={"op": "use", "id": 1}),
        offer(link={"op": "use"}),
        offer(link={"id": lid}),
        offer(),
        # Spec §8.6.
        offer(link=op("open", dir="none", ai="ask")),  # dir none needs msg
        offer(link=op("open", dir="none", ai="ask", msg=None)),
        offer(link=op("open", dir="none", ai="ask", msg="none")),  # allows nothing
        offer(link=op("open", dir="none", ai="off", msg="both")),  # allows nothing (ai off)
        offer(link=op("open", dir="none", ai="off", msg="none")),
        offer(link=op("open", dir="both", ai="ask", msg="sideways")),
        offer(link=op("open", dir="both", ai="ask", msg="BOTH")),
        offer(link=op("open", dir="both", ai="ask", msg=1)),
        offer(link=op("open", dir="both", ai="ask", msg=["both"])),
        offer(link=op("open", ai="ask", msg="both")),  # dir is still required
        offer(link=op("close", msg="both")),
        offer(link=op("use", msg="both")),
        offer(a_txt, link=op("use", msg="send")),
        offer(link=op("use", msg="both"), message=text("hi")),
    ]
    # Lone surrogates are not UTF-8 (spec §8.2): the JSON escape is written by hand, since
    # Python strings could carry them but no UTF-8 encoder can.
    for surrogate in ("\\ud800", "\\udc00", "a\\ud83d"):
        bad.append(offer(message=text("SURROGATE")).replace("SURROGATE", surrogate))
    code = "00112233445566778899aabbccddeeff"
    return {
        "_comment": "Spec §8 (links and messages). Generated by `python3 tools/hoppy_ref.py vectors --links`. "
                    "valid_offers / lenient_offers pass in a v1 session (valid_offers also re-serialize to the "
                    "same bytes); every invalid_offers entry is answered with its reason; invalid_in_v0 are "
                    "valid in v1 but invalid_offer in a v0 session; dir_views maps the opener's `dir` (and "
                    "`msg`, §8.6) to the receiver's view; callback_json is a §6 callback datagram from a node with links; "
                    "receiver_cases is the §8.3 decision table (link table, v1 session, offer -> accept / ask / "
                    "reason; a link_table entry may carry `msg`, the messages direction from the receiver's view, "
                    "absent = `dir`), run by every implementation. Separate directions (spec §8.6) are covered by "
                    "valid_offers, lenient_offers, invalid_offers, dir_views and receiver_cases. Channels (spec §8.5, field order sender, files, "
                    "link, channel, message): channel_valid_offers pass in a v1 session and re-serialize to the "
                    "same bytes; channel_invalid_offers are answered with their reason; channel_invalid_in_v0 "
                    "are valid in v1 but invalid_offer in a v0 session; channel_receiver_cases has the format of "
                    "receiver_cases.",
        "announce_json": j({"hoppy": 0, "type": "announce", **dev_r, "port": 47471, "crypto": 1,
                            "links": LINKS_VERSION}),
        "callback_hello_json": j({"id": dev_r["id"], "token": code, "crypto": 1, "links": LINKS_VERSION}),
        "callback_json": j({"hoppy": 0, "type": "callback", **dev_i, "port": 50123, "token": code,
                            "to": dev_r["id"], "crypto": 1, "links": LINKS_VERSION}),
        "valid_offers": valid,
        "lenient_offers": lenient,
        "invalid_offers": [{"json": b, "reason": "invalid_offer"} for b in bad],
        "invalid_in_v0": [valid[0], valid[5], valid[6]],
        "lenient_links": [{"value": v, "links": lenient_links(v)}
                          for v in (True, False, -1, 1.5, "1", None, {"v": 2}, 300, 2, 0)],
        "dir_views": dict(DIR_VIEW),
        "receiver_cases": receiver_cases(dev_i, lid, offer, op, text, a_txt),
        "channel_valid_offers": channel_valid,
        "channel_invalid_offers": [{"json": b, "reason": "invalid_offer"} for b in channel_bad],
        "channel_invalid_in_v0": [channel_valid[1], channel_valid[2]],
        "channel_receiver_cases": channel_receiver_cases(dev_i, lid, offer, op, text, a_txt),
    }


def channel_receiver_cases(dev_i: dict, lid: str, offer, op, text, a_txt: list) -> list:
    """Spec §8.5: a channel changes no §8.3 decision (same format as receiver_cases)."""
    k_tx = "11" * 32

    def lk(d="both", ai="ask") -> dict:
        return {"id": lid, "peer_id": dev_i["id"], "peer_key": k_tx, "dir": d, "ai": ai}

    cases = [
        ("plain files on a channel ask", [], offer(a_txt, channel="c"), "ask"),
        ("no link table: plain files on a channel still ask", None, offer(a_txt, channel="c"), "ask"),
        ("no link table: message on a channel", None, offer(channel="c", message=text("hi")), "declined"),
        ("message on a channel without a link asks", [], offer(channel="c", message=text("hi")), "ask"),
        ("files on a link and a channel", [lk()], offer(a_txt, link=op("use"), channel="c"), "accept"),
        ("message on a link and a channel, ai auto", [lk(ai="auto")],
         offer(link=op("use"), channel="c", message=text("hi")), "accept"),
        ("message on a link and a channel, ai off", [lk(ai="off")],
         offer(link=op("use"), channel="c", message=text("hi")), "declined"),
        ("a channel does not bypass link_unknown", [], offer(a_txt, link=op("use"), channel="c"), "link_unknown"),
        ("a channel does not bypass the direction", [lk(d="send")],
         offer(link=op("use"), channel="c", message=text("hi")), "link_direction"),
        ("an invalid channel is a shape error first", [lk(ai="auto")],
         offer(link=op("use"), channel="", message=text("hi")), "invalid_offer"),
        ("open with a channel", [], offer(link=op("open", dir="both", ai="ask"), channel="c"), "invalid_offer"),
    ]
    return [{"name": name, "link_table": table, "session_id": dev_i["id"], "session_key": k_tx,
             "session_trust": "known", "offer_json": raw, "expect": want} for name, table, raw, want in cases]


def receiver_cases(dev_i: dict, lid: str, offer, op, text, a_txt: list) -> list:
    """Spec §8.3 decision table for `judge` (Rust `links::judge`, Kotlin `LinkRules.judge`):
    a link table (null = no links on this node; `dir` from the receiver's view), the v1
    session (handshake id, static key, trust state), the offer and the expected answer:
    "accept" (without asking), "ask" or the Decision reason."""
    k_tx, k_other, k_evil = "11" * 32, "22" * 32, "33" * 32
    other = "00000000-0000-4000-8000-000000000009"

    def lk(i=lid, peer=dev_i["id"], key=k_tx, d="both", ai="ask", msg=None) -> dict:
        return {"id": i, "peer_id": peer, "peer_key": key, "dir": d, "ai": ai, **({"msg": msg} if msg else {})}

    full = [lk(f"{n + 1:032x}", f"00000000-0000-4000-8000-0000000001{n:02d}", k_other) for n in range(MAX_LINKS)]
    bad_name = [{"name": "..", "size": 1}]
    use_files, use_bad = offer(a_txt, link=op("use")), offer(bad_name, link=op("use"))
    use_msg = offer(link=op("use"), message=text("hi"))
    opening = offer(link=op("open", dir="send", ai="ask"))
    cases = [
        ("plain files ask", [], None, None, offer(a_txt), "ask"),
        ("plain files with a bad name", [], None, None, offer(bad_name), "invalid_offer"),
        ("no link table: plain files still ask", None, None, None, offer(a_txt), "ask"),
        ("no link table: open", None, None, None, opening, "declined"),
        ("no link table: use", None, None, None, use_files, "declined"),
        ("no link table: message", None, None, None, offer(message=text("hi")), "declined"),
        ("open asks", [], None, None, opening, "ask"),
        ("open with the table full", full, None, None, opening, "busy"),
        ("open replaces the same device's link when full", full[:-1] + [lk(f"{99:032x}")], None, None, opening, "ask"),
        ("open with an id held by another device", [lk(peer=other, key=k_other)], None, None, opening, "busy"),
        ("open with the id of this device's link", [lk()], None, None, opening, "ask"),
        ("close of an unknown link", [], None, None, offer(link=op("close")), "accept"),
        ("close of a known link", [lk()], None, None, offer(link=op("close")), "accept"),
        ("close of another device's link", [lk(peer=other, key=k_other)], None, None, offer(link=op("close")), "accept"),
        ("use of an unknown link", [], None, None, use_files, "link_unknown"),
        ("use of another device's link", [lk(peer=other, key=k_other)], None, None, use_files, "link_unknown"),
        ("use against the direction", [lk(d="send")], None, None, use_files, "link_direction"),
        ("files on a link", [lk(d="recv")], None, None, use_files, "accept"),
        ("files on a link with a bad name", [lk()], None, None, use_bad, "invalid_offer"),
        ("link_unknown before bad names", [], None, None, use_bad, "link_unknown"),
        ("link_direction before bad names", [lk(d="send")], None, None, use_bad, "link_direction"),
        ("message on a link, ai off", [lk(ai="off")], None, None, use_msg, "declined"),
        ("message on a link, ai ask", [lk(ai="ask")], None, None, use_msg, "ask"),
        ("message on a link, ai auto", [lk(ai="auto")], None, None, use_msg, "accept"),
        ("message against the direction", [lk(d="send", ai="auto")], None, None, use_msg, "link_direction"),
        ("message without a link", [], None, None, offer(message=text("hi")), "ask"),
        ("KeyChanged before the link rules", [lk(ai="auto")], None, "key_changed", use_msg, "declined"),
        ("KeyChanged before link_unknown", [], None, "key_changed", use_files, "declined"),
        ("shape before KeyChanged", [], None, "key_changed", offer(a_txt, link=op("open", dir="both", ai="ask")),
         "invalid_offer"),
        ("a linked id with another key: use", [lk(ai="auto")], k_evil, "new", use_msg, "declined"),
        ("a linked id with another key: close", [lk()], k_evil, "new", offer(link=op("close")), "declined"),
        ("a linked id with another key: plain files", [lk()], k_evil, "new", offer(a_txt), "declined"),
        ("the sender is not the handshake's id", [lk()], None, None, use_files, "invalid_offer"),
        # Spec §8.6: separate directions for files (`dir`) and messages (`msg`).
        ("open with separate directions asks", [], None, None,
         offer(link=op("open", dir="send", ai="ask", msg="both")), "ask"),
        ("open for messages only asks", [], None, None, offer(link=op("open", dir="none", ai="auto", msg="both")), "ask"),
        ("open allowing nothing", [], None, None, offer(link=op("open", dir="none", ai="ask", msg="none")),
         "invalid_offer"),
        ("open for messages only with ai off", [], None, None,
         offer(link=op("open", dir="none", ai="off", msg="both")), "invalid_offer"),
        ("messages-only link: files", [lk(d="none", msg="both", ai="auto")], None, None, use_files, "link_direction"),
        ("messages-only link: message", [lk(d="none", msg="both", ai="auto")], None, None, use_msg, "accept"),
        ("files-only link: message", [lk(d="both", msg="none", ai="auto")], None, None, use_msg, "link_direction"),
        ("files-only link: files", [lk(d="both", msg="none", ai="auto")], None, None, use_files, "accept"),
        ("files only to the peer, messages both: message", [lk(d="send", msg="both", ai="auto")], None, None,
         use_msg, "accept"),
        ("files only to the peer, messages both: files", [lk(d="send", msg="both", ai="auto")], None, None,
         use_files, "link_direction"),
        ("files from the peer, messages only to it: message", [lk(d="recv", msg="send", ai="auto")], None, None,
         use_msg, "link_direction"),
        ("files from the peer, messages only to it: files", [lk(d="recv", msg="send", ai="auto")], None, None,
         use_files, "accept"),
        ("messages direction before ai off", [lk(d="both", msg="send", ai="off")], None, None, use_msg,
         "link_direction"),
        ("ai off refuses what the messages direction allows", [lk(d="none", msg="recv", ai="off")], None, None,
         use_msg, "declined"),
        ("messages direction, ai ask", [lk(d="send", msg="recv", ai="ask")], None, None, use_msg, "ask"),
        ("a bad name after the files direction", [lk(d="none", msg="both", ai="auto")], None, None, use_bad,
         "link_direction"),
    ]
    out = []
    for name, table, key, trust, raw, want in cases:
        sid = other if name.startswith("the sender is not") else dev_i["id"]
        out.append({"name": name, "link_table": table, "session_id": sid, "session_key": key or k_tx,
                    "session_trust": trust or "known", "offer_json": raw, "expect": want})
    return out


def run_receiver_case(case: dict) -> str:
    """`judge` on one receiver_cases entry: "accept", "ask" or the reason."""
    table = None
    if case["link_table"] is not None:
        table = LinkTable()
        for l in case["link_table"]:
            if not table.insert({**l, "peer_name": "P", "key": bytes.fromhex(l["peer_key"])}):
                raise ValueError(f"cannot build the table of {case['name']}")
    info = {"encrypted": True, "peer": {"id": case["session_id"], "name": "P"},
            "public": bytes.fromhex(case["session_key"]), "trust": case["session_trust"]}
    try:
        offer = json.loads(case["offer_json"])
    except ValueError:
        return "invalid_offer"
    return verdict_summary(judge(offer, info, table))


def links_checks(want: dict) -> int:
    """Regenerates the links vectors, then checks the offer rules, the capability fields and
    the in-memory link table/inbox."""
    bad = 0

    def fail(msg: str) -> None:
        nonlocal bad
        bad += 1
        print(f"FAIL links: {msg}")

    got = links_vectors()
    for key in got:
        if got[key] != want.get(key):
            fail(f"vector {key!r} differs (python3 tools/hoppy_ref.py vectors --links)")
    for raw in want["valid_offers"] + [c["json"] for c in want["lenient_offers"]]:
        if offer_shape(json.loads(raw), True) is not None:
            fail(f"rejected valid offer {raw[:120]}")
    for c in want["lenient_offers"]:
        m = json.loads(c["json"]).get("message")
        if (message_kind(m) if m is not None else None) != c["message_kind"]:
            fail(f"message kind of {c['json']}")
    for c in want["invalid_offers"]:
        if offer_shape(json.loads(c["json"]), True) != c["reason"]:
            fail(f"accepted invalid offer {c['json'][:120]}")
    for raw in want["invalid_in_v0"] + want["channel_invalid_in_v0"]:
        if offer_shape(json.loads(raw), False) != "invalid_offer":
            fail(f"v0 session accepted {raw}")
    for raw in want["channel_valid_offers"]:
        if offer_shape(json.loads(raw), True) is not None:
            fail(f"rejected valid channel offer {raw[:120]}")
        if json.dumps(json.loads(raw), separators=(",", ":"), ensure_ascii=False) != raw:
            fail(f"channel offer does not round-trip {raw[:120]}")
    for c in want["channel_invalid_offers"]:
        if offer_shape(json.loads(c["json"]), True) != c["reason"]:
            fail(f"accepted invalid channel offer {c['json'][:120]}")
    for c in want["channel_receiver_cases"]:
        if (got_case := run_receiver_case(c)) != c["expect"]:
            fail(f"channel receiver case {c['name']!r}: {got_case}, expected {c['expect']}")
    for c in want["lenient_links"]:
        if lenient_links(c["value"]) != c["links"]:
            fail(f"lenient links {c['value']!r}")
    a = json.loads(want["announce_json"])
    dev = {k: a[k] for k in ("id", "name", "platform")}
    if msg("announce", dev, a["port"]).decode() != want["announce_json"]:
        fail("announce encoding")
    h = json.loads(want["callback_hello_json"])
    hello = callback_hello(h["id"], h["token"], crypto=True)
    if hello[9:].decode() != want["callback_hello_json"]:
        fail("callback hello encoding")
    cb = decode(want["callback_json"].encode())
    if cb is None or lenient_links(cb.get("links")) != LINKS_VERSION:
        fail("callback datagram with links")
    elif msg("callback", {k: cb[k] for k in ("id", "name", "platform")}, cb["port"], token=cb["token"],
             to=cb["to"]).decode() != want["callback_json"]:
        fail("callback datagram encoding")
    if len(want["receiver_cases"]) < 30:
        fail("receiver_cases is too short")
    for c in want["receiver_cases"]:
        if (got_case := run_receiver_case(c)) != c["expect"]:
            fail(f"receiver case {c['name']!r}: {got_case}, expected {c['expect']}")
    # Link table: one per peer, 8 in total, 60 s idle, close needs the key, bye ends it.
    t = LinkTable()
    for i in range(MAX_LINKS):
        t.insert({"id": f"{i:032x}", "peer_id": f"p{i}", "peer_name": "P", "key": b"k", "dir": "both", "ai": "ask"})
    checks = [not t.has_room_for("new"), t.has_room_for("p1"),
              not t.insert({"id": "f" * 32, "peer_id": "new", "peer_name": "N", "key": b"k", "dir": "both", "ai": "off"}),
              t.insert({"id": "e" * 32, "peer_id": "p1", "peer_name": "P", "key": b"k", "dir": "send", "ai": "off"}),
              t.get(f"{1:032x}") is None, t.get("e" * 32)["dir"] == "send",
              not t.close_from("e" * 32, b"x"), t.close_from("e" * 32, b"k"), not t.close_from("e" * 32, b"k"),
              # an id held by another device is never replaced (busy)
              not t.insert({"id": f"{4:032x}", "peer_id": "p5", "peer_name": "P", "key": b"k", "dir": "both", "ai": "ask"}),
              t.get(f"{4:032x}")["peer_id"] == "p4"]
    t.bye("p2")
    checks += [t.get(f"{2:032x}") is None]
    now = time.monotonic()
    t.saw("p3", now + 50)
    t.prune(now + 61)
    checks += [t.get(f"{3:032x}") is not None, len(t.links) == 1]
    inbox = Inbox()
    for i in range(300):
        inbox.push("p", "P", None, "text", f"m{i}")
    checks += [len(inbox.entries) == INBOX_MAX_MESSAGES, inbox.entries[0]["seq"] == 300 - INBOX_MAX_MESSAGES + 1]
    # Channels (spec §8.5): a reader takes only its channel, and each entry only once.
    inbox = Inbox()
    inbox.push("p", "P", None, "text", "a1", channel="a")
    inbox.push("p", "P", None, "prompt", "b1", channel="b")
    inbox.push("p", "P", None, "files", "", channel="a", names=["x.txt"])
    inbox.push("p", "P", None, "text", "d1")
    took_a = inbox.take("a")
    checks += [[e["seq"] for e in took_a] == [1, 3], inbox.take("a") == [], [e["text"] for e in inbox.take("b")] == ["b1"],
               [e["text"] for e in inbox.take("")] == ["d1"], len(inbox.entries) == 4, took_a[1]["names"] == ["x.txt"]]
    if not all(checks):
        fail(f"table/inbox {checks}")
    return bad


def vectors(v1: bool = False) -> None:
    if v1:
        print(json.dumps(v1_vectors(), indent=2, ensure_ascii=False))
        return
    ex = json.loads((ROOT / "docs" / "test-vectors.json").read_text())["offer_example"]
    body = ex["offer_json"].encode()
    print("hello  ", (MAGIC + bytes([VERSION])).hex(" ").upper())
    print("length ", struct.pack(">I", len(body)).hex(" ").upper(), f"({len(body)} bytes of JSON)")
    for name, content in ex["files_content_utf8"].items():
        print("content", content.encode().hex(" ").upper())
        print("sha256 ", hashlib.sha256(content.encode()).hexdigest().upper())


def main() -> int:
    global V0_MODE
    # Log lines must reach a redirected stdout at once (interop.sh waits for them in files);
    # without this they sit in the block buffer unless PYTHONUNBUFFERED happens to be set.
    sys.stdout.reconfigure(line_buffering=True)
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument("--v0", action="store_true", help="behave like a v0 (old, unencrypted) node")
    common.add_argument("--key", type=Path, help="device key file (created if missing; default: in memory)")
    common.add_argument("--trust", type=Path, help="trust store JSON file (default: in memory)")
    common.add_argument("--require-encryption", action="store_true", help="refuse plaintext sessions")
    common.add_argument("--no-links", action="store_true", help="behave like a v1 node without links (spec §8)")
    common.add_argument("--name")
    common.add_argument("--id", help="device id (default: random per run; links need the same id and --key)")
    target = argparse.ArgumentParser(add_help=False)
    target.add_argument("target")
    target.add_argument("--no-direct", action="store_true", help="skip the TCP connect, use a callback (spec §6)")
    target.add_argument("--peer-udp", help="receiver discovery address HOST:PORT (default HOST:47470)")
    target.add_argument("--udp-port", type=int, default=0,
                        help="local discovery port for the callback; 47470 also catches the receiver's multicast announces")
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("selftest")
    vp = sub.add_parser("vectors")
    vp.add_argument("--v1", action="store_true", help="print the v1 vectors (JSON for docs/test-vectors.json)")
    vp.add_argument("--links", action="store_true", help="print the links vectors (spec §8, JSON for docs/test-vectors.json)")
    p = sub.add_parser("peers")
    p.add_argument("--wait", type=float, default=3)
    p.add_argument("--seed", action="append", default=[])
    p.add_argument("--protect", action="append", default=[], metavar="ID",
                   help="keep this device id listed through an id flood (spec §2 rule 7)")
    r = sub.add_parser("receive", parents=[common])
    r.add_argument("dir", type=Path)
    r.add_argument("--port", type=int, default=TRANSFER_PORT)
    r.add_argument("--no-announce", action="store_true")
    r.add_argument("--udp-port", type=int, default=DISCOVERY_PORT, help="discovery port to bind (tests)")
    r.add_argument("--accept-links", action="store_true", help="accept every link opening (tests only)")
    r.add_argument("--accept-messages", action="store_true",
                   help="accept messages that would ask a person (tests only)")
    s = sub.add_parser("send", parents=[common, target])
    s.add_argument("files", nargs="+", type=Path)
    s.add_argument("--link", help="send on this link (spec §8: the receiver does not ask; "
                                  "the peer's pinned key is not checked here, the receiver checks it)")
    s.add_argument("--channel", help="channel label (spec §8.5; encrypted sessions only)")
    lo = sub.add_parser("link-open", parents=[common, target], help="open a link (spec §8)")
    lo.add_argument("--dir", choices=("send", "recv", "both", "none"), default="both",
                    help="files direction, seen from this side (none needs --msg, spec §8.6)")
    lo.add_argument("--msg", choices=("send", "recv", "both", "none"),
                    help="messages direction, seen from this side (default: same as --dir; spec §8.6, "
                         "for peers with links >= 2)")
    lo.add_argument("--ai", choices=("off", "ask", "auto"), default="ask")
    lc = sub.add_parser("link-close", parents=[common, target], help="close a link (spec §8)")
    lc.add_argument("link_id", metavar="ID")
    ms = sub.add_parser("msg", parents=[common, target], help="send a text message (spec §8)")
    ms.add_argument("text")
    ms.add_argument("--link", help="send on this link")
    ms.add_argument("--kind", choices=("text", "prompt"), default="text")
    ms.add_argument("--channel", help="channel label (spec §8.5)")
    ab = sub.add_parser("abort-handshakes", help="play a code-guessing attacker (spec §7.3)")
    ab.add_argument("target")
    ab.add_argument("count", type=int)
    a = ap.parse_args()

    if a.cmd == "selftest":
        return selftest()
    if a.cmd == "vectors":
        if a.links:
            print(json.dumps(links_vectors(), indent=2, ensure_ascii=False))
            return 0
        vectors(a.v1)
        return 0
    if a.cmd == "peers":
        for m in peers(a.wait, a.seed, frozenset(a.protect)).values():
            crypto = "v1" if (lenient_crypto(m.get("crypto")) or 0) >= 1 else "v0"
            links = " links" if (lenient_links(m.get("links")) or 0) >= MIN_LINKS_VERSION else ""
            print(f"{m['name']:<24} {m['platform']:<8} {crypto} {m['ip']}:{m['port']}  {m['id']}{links}")
        return 0
    if a.cmd == "abort-handshakes":
        h, _, prt = a.target.rpartition(":")
        print(json.dumps(abort_handshakes(h, int(prt), a.count)))
        return 0
    global LINKS_MODE
    V0_MODE = a.v0
    LINKS_MODE = not (a.v0 or a.no_links)
    ident = Identity(me(a.name, a.id), a.key, a.trust, v0=a.v0, require_encryption=a.require_encryption)
    if a.cmd == "receive":
        ident.accept_links, ident.accept_messages = a.accept_links, a.accept_messages
        receive(a.dir, a.port, ident, announce=not a.no_announce, udp_port=a.udp_port)
        return 0
    paths: list[Path] = []
    extra: dict = {}
    if a.cmd == "send":
        paths = a.files
        if a.link:
            extra = {"link": {"op": "use", "id": a.link}}
        if a.channel is not None:
            extra["channel"] = a.channel
    elif a.cmd == "link-open":
        extra = {"link": {"op": "open", "id": os.urandom(16).hex(), "dir": a.dir, "ai": a.ai,
                          **({"msg": a.msg} if a.msg is not None else {})}}  # order: op, id, dir, ai, msg
    elif a.cmd == "link-close":
        extra = {"link": {"op": "close", "id": a.link_id}}
    elif a.cmd == "msg":
        extra = {**({"link": {"op": "use", "id": a.link}} if a.link else {}),
                 **({"channel": a.channel} if a.channel is not None else {}),
                 "message": {"kind": a.kind, "text": a.text}}  # field order of spec §8.5
    host, _, port = a.target.rpartition(":") if a.target.count(":") == 1 else (a.target, "", "")
    host = host or a.target
    uhost, _, uport = (a.peer_udp or host).rpartition(":") if a.peer_udp else (host, "", "")
    try:
        result = send_to(host, int(port or TRANSFER_PORT), paths, ident, (uhost or host, int(uport or DISCOVERY_PORT)),
                         udp_port=a.udp_port, direct=not a.no_direct, extra=extra or None)
    except (OSError, ValueError, ConnectionError) as e:
        print(json.dumps({"ok": False, "error": str(e)}))
        return 1
    if a.cmd == "link-open" and result.get("ok"):
        lk = extra["link"]
        result["link"] = {"id": lk["id"], "dir": lk["dir"], "msg": lk.get("msg", lk["dir"]), "ai": lk["ai"],
                          "peer": result.get("peer")}
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    sys.exit(main())

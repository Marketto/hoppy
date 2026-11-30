#!/usr/bin/env bash
# Cross-implementation test: Rust CLI <-> Python reference, both directions, plus discovery,
# the callback fallback (spec §6), protocol v1 (spec §7: encryption, same SAS on both
# ends, fallback to/from v0 nodes), links/messages (spec §8, legs L1–L5 and, with Kotlin,
# KL1–KL4; the Rust sender side runs as the hoppy-core example `link_peer`), channels
# (spec §8.5, legs C1–C2 and, with Kotlin, KC1–KC3: two channels never mix) and separate
# directions for files and messages (spec §8.6, legs S1–S4, Python ↔ Rust). Run from the repo
# root: tools/interop.sh
#
# The Python reference encrypts in pure Python (~1 MB/s): its encrypted legs use a 256 KB
# file. The Kotlin legs (K1–K9, with HOPPY_KT_CP) run the Android core against both, encrypted,
# plus its fallback to a v0 (old) app and the aborted-handshake limit.
set -euo pipefail
export LC_ALL=C.UTF-8  # JVM needs a UTF-8 locale for non-ASCII file names

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PYTHONUNBUFFERED=1  # receivers' logs are read from files while they run
REF="python3 -u $ROOT/tools/hoppy_ref.py"
cargo build -q --manifest-path "$ROOT/Cargo.toml" -p hoppy
cargo build -q --manifest-path "$ROOT/Cargo.toml" -p hoppy-core --example link_peer
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
BIN="$TARGET/debug/hoppy"
LINK_PEER="$TARGET/debug/examples/link_peer"
WORK="$(mktemp -d)"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; rm -rf "$WORK"; }
trap cleanup EXIT

head -c 3000000 /dev/urandom > "$WORK/blob.bin"
head -c 262144 /dev/urandom > "$WORK/small.bin"
printf 'ciao' > "$WORK/nota 🐰.txt"
export HOPPY_CONFIG_DIR="$WORK/cfg"
export HOPPY_TEST=1  # honours the test-only consent bypasses (--accept-links, …)
"$BIN" name "InteropRust" >/dev/null

# On failure, the tail of every log of this run (CI shows the last lines as an annotation).
fail() {
  echo "   FAIL: $*" >&2
  for f in "$WORK"/*.log "$WORK"/*.json; do
    [[ -f $f ]] || continue
    echo "--- $(basename "$f") (last 15 lines)" >&2
    tail -n 15 "$f" >&2
  done
  exit 1
}
# The SAS (4 emoji, spec §7.6) in a line of output: the first run of exactly 4 symbol code
# points standing alone (the 🔒 marker and "🐰" in file names are single code points).
sas() { python3 -c 'import re, sys; m = re.search(r"(?<!\S)[\u2300-\U0001FFFF]{4}(?!\S)", sys.stdin.read()); print(m.group(0) if m else "")'; }
# Waits until FILE has a line matching PATTERN (background receivers print asynchronously).
wait_for() {
  for _ in $(seq 1 50); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.1; done
  fail "no '$2' in $1: $(cat "$1" 2>/dev/null)"
}

echo "1/10 Rust → Python (encrypted, same code on both screens)"
$REF receive "$WORK/py-in" --port 47481 --no-announce >"$WORK/py-in.log" 2>&1 &
PIDS+=($!); sleep 0.7
"$BIN" send --to 127.0.0.1:47481 "$WORK/small.bin" "$WORK/nota 🐰.txt" >"$WORK/rs-send.log"
cmp "$WORK/small.bin" "$WORK/py-in/small.bin"
cmp "$WORK/nota 🐰.txt" "$WORK/py-in/nota 🐰.txt"
grep -q "🔒 encrypted" "$WORK/rs-send.log" || fail "Rust sender did not encrypt"
wait_for "$WORK/py-in.log" "offer from"
RS_CODE="$(sas < "$WORK/rs-send.log")"
PY_CODE="$(grep "offer from" "$WORK/py-in.log" | sas)"
[[ -n "$RS_CODE" && "$RS_CODE" == "$PY_CODE" ]] || fail "codes differ: Rust '$RS_CODE', Python '$PY_CODE'"
echo "   code $RS_CODE on both"

echo "2/10 Python → Rust (encrypted)"
"$BIN" receive --yes --port 47482 --dir "$WORK/rs-in" >"$WORK/rs-in.log" &
PIDS+=($!); sleep 0.7
$REF send 127.0.0.1:47482 "$WORK/small.bin" >"$WORK/py-send.json" 2>"$WORK/py-send.log"
sleep 0.3
cmp "$WORK/small.bin" "$WORK/rs-in/small.bin"
grep -q '"encrypted": true' "$WORK/py-send.json" || fail "Python sender did not encrypt: $(cat "$WORK/py-send.json")"
PY_CODE="$(sas < "$WORK/py-send.log")"
wait_for "$WORK/rs-in.log" "🔒 encrypted"
RS_CODE="$(grep "🔒 encrypted" "$WORK/rs-in.log" | tail -1 | sas)"
[[ -n "$RS_CODE" && "$RS_CODE" == "$PY_CODE" ]] || fail "codes differ: Python '$PY_CODE', Rust '$RS_CODE'"

echo "3/10 discovery: Python sees the Rust receiver (v1)"
if $REF peers --wait 2 --seed 127.0.0.1:47470 | grep InteropRust | grep -q " v1 "; then
  echo "   found"
else
  fail "Rust receiver not discovered as v1"
fi

# Callback (spec §6): the sender skips or fails the direct TCP connect and the receiver
# connects back after a `callback` datagram on its discovery port.
echo "4/10 callback: Rust sender → Python receiver connects back (encrypted)"
$REF receive "$WORK/py-cb" --port 47581 --udp-port 47590 --name InteropPy >/dev/null 2>&1 &
PIDS+=($!)
"$BIN" receive --yes --port 47584 --udp-port 47591 --dir "$WORK/rs-cb" >/dev/null &
PIDS+=($!); sleep 0.7
"$BIN" send --seed 127.0.0.1:47590 --to InteropPy --no-direct \
  "$WORK/small.bin" "$WORK/nota 🐰.txt" >"$WORK/rs-cb-send.log"
cmp "$WORK/small.bin" "$WORK/py-cb/small.bin"
cmp "$WORK/nota 🐰.txt" "$WORK/py-cb/nota 🐰.txt"
grep -q "🔒 encrypted" "$WORK/rs-cb-send.log" || fail "callback session not encrypted"

echo "5/10 callback: Python sender (direct refused) → Rust receiver connects back (encrypted)"
$REF send 127.0.0.1:1 "$WORK/small.bin" --peer-udp 127.0.0.1:47591 >"$WORK/py-cb.json" 2>/dev/null
sleep 0.3
cmp "$WORK/small.bin" "$WORK/rs-cb/small.bin"
grep -q '"encrypted": true' "$WORK/py-cb.json" || fail "callback session not encrypted"

echo "6/10 v1 → v0: Rust sender, old (v0) Python receiver: plaintext, flagged"
$REF receive "$WORK/py-v0" --port 47485 --no-announce --v0 >/dev/null 2>&1 &
PIDS+=($!); sleep 0.7
"$BIN" send --to 127.0.0.1:47485 "$WORK/nota 🐰.txt" >"$WORK/rs-v0.log"
cmp "$WORK/nota 🐰.txt" "$WORK/py-v0/nota 🐰.txt"
grep -q "NOT encrypted" "$WORK/rs-v0.log" || fail "plaintext not flagged"

echo "7/10 v0 → v1: old (v0) Python sender → Rust receiver: accepted, flagged"
$REF send 127.0.0.1:47482 "$WORK/nota 🐰.txt" --v0 >/dev/null 2>&1
sleep 0.3
cmp "$WORK/nota 🐰.txt" "$WORK/rs-in/nota 🐰.txt"
wait_for "$WORK/rs-in.log" "NOT encrypted"

echo "8/10 callback + v0: Rust sender → old (v0) Python receiver connects back: plaintext"
$REF receive "$WORK/py-v0cb" --port 47585 --udp-port 47593 --name InteropPyOld --v0 >/dev/null 2>&1 &
PIDS+=($!); sleep 0.7
"$BIN" send --seed 127.0.0.1:47593 --to InteropPyOld --no-direct "$WORK/nota 🐰.txt" >"$WORK/rs-v0cb.log"
cmp "$WORK/nota 🐰.txt" "$WORK/py-v0cb/nota 🐰.txt"
grep -q "NOT encrypted" "$WORK/rs-v0cb.log" || fail "plaintext not flagged"

echo "9/10 v1 Python sender → old (v0) Python receiver (reference falls back too)"
$REF send 127.0.0.1:47485 "$WORK/small.bin" >"$WORK/py-v0.json" 2>/dev/null
cmp "$WORK/small.bin" "$WORK/py-v0/small.bin"
grep -q '"encrypted": false' "$WORK/py-v0.json" || fail "fallback not flagged"

echo "10/10 aborted handshakes (code guessing) are limited on both receivers"
"$BIN" receive --yes --port 47486 --udp-port 47594 --dir "$WORK/rs-ab" >"$WORK/rs-ab.log" &
PIDS+=($!)
$REF receive "$WORK/py-ab" --port 47487 --no-announce --name InteropPyAb >"$WORK/py-ab.log" 2>&1 &
PIDS+=($!); sleep 0.7
OUT="$($REF abort-handshakes 127.0.0.1:47486 7)"
[[ "$OUT" == '{"served": 5, "refused": 2}' ]] || fail "Rust receiver: $OUT"
wait_for "$WORK/rs-ab.log" "broken off right after the handshake"
OUT="$($REF abort-handshakes 127.0.0.1:47487 7)"
[[ "$OUT" == '{"served": 5, "refused": 2}' ]] || fail "Python receiver: $OUT"
if "$BIN" send --to 127.0.0.1:47487 "$WORK/nota 🐰.txt" >"$WORK/rs-busy.log" 2>&1; then
  fail "a refused receiver must not get a plaintext fallback"
fi
grep -q "busy" "$WORK/rs-busy.log" || fail "no busy: $(cat "$WORK/rs-busy.log")"

# Links (spec §8): the receivers run WITHOUT --yes; --accept-links/--accept-messages stand in
# for the person who accepts the link once. The Python sender keeps one identity (--key/--id)
# across processes, as a link is bound to the device id and key.
echo "L1/5 links: Python opens a link with the Rust receiver (asked once)"
"$BIN" receive --port 47681 --udp-port 47690 --dir "$WORK/rs-link" --accept-links --accept-messages \
  >"$WORK/rs-link.log" &
PIDS+=($!); sleep 0.7
PYK=(--key "$WORK/py-link-key.json" --id interop-py-link --name InteropPyLink)
$REF peers --wait 2 --seed 127.0.0.1:47690 | grep InteropRust | grep -q " links$" \
  || fail "Rust receiver does not advertise links"
$REF link-open 127.0.0.1:47681 --dir both --ai ask "${PYK[@]}" >"$WORK/py-link-open.json" 2>/dev/null \
  || fail "link-open: $(cat "$WORK/py-link-open.json")"
LINK="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["link"]["id"])' "$WORK/py-link-open.json")"
wait_for "$WORK/rs-link.log" "Link $LINK opened with InteropPyLink"

echo "L2/5 links: files on the link arrive without a question"
$REF send 127.0.0.1:47681 "$WORK/nota 🐰.txt" --link "$LINK" "${PYK[@]}" >"$WORK/py-link-send.json" 2>/dev/null \
  || fail "send --link: $(cat "$WORK/py-link-send.json")"
sleep 0.3
cmp "$WORK/nota 🐰.txt" "$WORK/rs-link/nota 🐰.txt"

echo "L3/5 links: a prompt on the link reaches the Rust inbox"
$REF msg 127.0.0.1:47681 "ciao dal python" --link "$LINK" --kind prompt "${PYK[@]}" >"$WORK/py-msg.json" 2>/dev/null \
  || fail "msg: $(cat "$WORK/py-msg.json")"
wait_for "$WORK/rs-link.log" "prompt #1 from InteropPyLink: ciao dal python"

echo "L4/5 links: close, then the old link is link_unknown"
$REF link-close 127.0.0.1:47681 "$LINK" "${PYK[@]}" >/dev/null 2>&1 || fail "link-close"
wait_for "$WORK/rs-link.log" "Link with InteropPyLink ended (ClosedByPeer)"
if $REF send 127.0.0.1:47681 "$WORK/small.bin" --link "$LINK" "${PYK[@]}" >"$WORK/py-stale.json" 2>/dev/null; then
  fail "a closed link still accepted files"
fi
grep -q '"declined": "link_unknown"' "$WORK/py-stale.json" || fail "no link_unknown: $(cat "$WORK/py-stale.json")"
[[ ! -e "$WORK/rs-link/small.bin" ]] || fail "file arrived on a closed link"

echo "L5/5 links: the Rust core opens a link with the Python receiver (files, prompt, close, link_unknown)"
$REF receive "$WORK/py-link" --port 47682 --udp-port 47691 --name InteropPyLinkRx --accept-links --accept-messages \
  >"$WORK/py-link.log" 2>&1 &
PIDS+=($!); sleep 0.7
"$LINK_PEER" 127.0.0.1:47691 InteropPyLinkRx "$WORK/small.bin" --channels >"$WORK/rs-link-peer.log" \
  || fail "link_peer: $(cat "$WORK/rs-link-peer.log")"
cmp "$WORK/small.bin" "$WORK/py-link/small.bin"
for want in '"event": "link_opened"' '"text": "hello from rust"' '"event": "link_closed"' '"event": "link_unknown"'; do
  wait_for "$WORK/py-link.log" "$want"
done

# Channels (spec §8.5): each AI session reads only its channel; a message is taken once.
echo "C1/2 channels: Rust → Python, messages and files filed under their channel"
wait_for "$WORK/py-link.log" '"channel": "chan-a", "kind": "prompt", "text": "to chan-a"'
wait_for "$WORK/py-link.log" '"channel": "chan-b", "kind": "prompt", "text": "to chan-b"'
wait_for "$WORK/py-link.log" '"event": "files", .*"channel": "chan-a", "kind": "files", .*"names": \["small (1).bin"\]'
grep -q '"channel": "", "kind": "prompt", "text": "hello from rust"' "$WORK/py-link.log" \
  || fail "a message without a channel must land in the default channel"

echo "C2/2 channels: Python → Rust, \`hoppy msg recv --channel\` takes only its channel, once"
$REF link-open 127.0.0.1:47681 --dir both --ai auto "${PYK[@]}" >"$WORK/py-chan-open.json" 2>/dev/null \
  || fail "link-open: $(cat "$WORK/py-chan-open.json")"
CLINK="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["link"]["id"])' "$WORK/py-chan-open.json")"
for c in chan-a chan-b; do
  $REF msg 127.0.0.1:47681 "py to $c" --link "$CLINK" --kind prompt --channel "$c" "${PYK[@]}" \
    >"$WORK/py-chan-msg.json" 2>/dev/null || fail "msg --channel $c: $(cat "$WORK/py-chan-msg.json")"
done
$REF send 127.0.0.1:47681 "$WORK/nota 🐰.txt" --link "$CLINK" --channel chan-a "${PYK[@]}" \
  >"$WORK/py-chan-send.json" 2>/dev/null || fail "send --channel: $(cat "$WORK/py-chan-send.json")"
wait_for "$WORK/rs-link.log" "prompt #[0-9]* from InteropPyLink (channel chan-b): py to chan-b"
chan_recv() {  # CHANNEL OUT: the channel's unread entries as JSON (taken by this call)
  "$BIN" msg recv --channel "$1" --wait 5 --json >"$2" || fail "msg recv --channel $1: $(cat "$2")"
}
chan_check() {  # FILE PYTHON-ASSERTION over m = the list of messages
  python3 -c 'import json, sys; m = json.load(open(sys.argv[1]))["messages"]; assert eval(sys.argv[2]), m' "$1" "$2" \
    || fail "$1: $2: $(cat "$1")"
}
chan_recv chan-a "$WORK/rs-chan-a.json"
if ! grep -q '"kind":"files"\|"kind": "files"' "$WORK/rs-chan-a.json"; then  # the files note comes after the Result
  chan_recv chan-a "$WORK/rs-chan-a2.json"
  python3 -c 'import json, sys; a, b = (json.load(open(f)) for f in sys.argv[1:3]); a["messages"] += b["messages"]; json.dump(a, open(sys.argv[1], "w"))' \
    "$WORK/rs-chan-a.json" "$WORK/rs-chan-a2.json"
fi
chan_check "$WORK/rs-chan-a.json" '[x["text"] for x in m if x["kind"] == "prompt"] == ["py to chan-a"]'
chan_check "$WORK/rs-chan-a.json" '[x["names"] for x in m if x["kind"] == "files"] == [["nota 🐰 (1).txt"]]'
chan_check "$WORK/rs-chan-a.json" 'all(x["channel"] == "chan-a" for x in m)'
chan_recv chan-b "$WORK/rs-chan-b.json"
chan_check "$WORK/rs-chan-b.json" '[(x["channel"], x["text"]) for x in m] == [("chan-b", "py to chan-b")]'
"$BIN" msg recv --channel chan-a --json >"$WORK/rs-chan-a3.json" || fail "msg recv again"
chan_check "$WORK/rs-chan-a3.json" 'm == []'

# Separate directions for files and messages (spec §8.6). Each open replaces the previous
# link with the same device (one per peer).
echo "S1/4 directions: Python opens a messages-only link with the Rust receiver (files refused)"
$REF link-open 127.0.0.1:47681 --dir none --msg both --ai auto "${PYK[@]}" >"$WORK/py-split1.json" 2>/dev/null \
  || fail "link-open --dir none --msg both: $(cat "$WORK/py-split1.json")"
SLINK="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["link"]["id"])' "$WORK/py-split1.json")"
wait_for "$WORK/rs-link.log" "Link $SLINK opened with InteropPyLink (no files; messages both ways, delivered without asking)"
if $REF send 127.0.0.1:47681 "$WORK/nota 🐰.txt" --link "$SLINK" "${PYK[@]}" >"$WORK/py-split1-send.json" 2>/dev/null; then
  fail "files went on a messages-only link"
fi
grep -q '"declined": "link_direction"' "$WORK/py-split1-send.json" || fail "no link_direction: $(cat "$WORK/py-split1-send.json")"
$REF msg 127.0.0.1:47681 "only words" --link "$SLINK" --kind prompt "${PYK[@]}" >"$WORK/py-split1-msg.json" 2>/dev/null \
  || fail "msg on a messages-only link: $(cat "$WORK/py-split1-msg.json")"
wait_for "$WORK/rs-link.log" "prompt #[0-9]* from InteropPyLink: only words"

echo "S2/4 directions: Python opens files-one-way + messages-both with the Rust receiver"
$REF link-open 127.0.0.1:47681 --dir send --msg both --ai auto "${PYK[@]}" >"$WORK/py-split2.json" 2>/dev/null \
  || fail "link-open --dir send --msg both: $(cat "$WORK/py-split2.json")"
SLINK="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["link"]["id"])' "$WORK/py-split2.json")"
wait_for "$WORK/rs-link.log" "Link $SLINK opened with InteropPyLink (files only to this device without a question per file; messages both ways"
printf 'split' > "$WORK/split.txt"
$REF send 127.0.0.1:47681 "$WORK/split.txt" --link "$SLINK" "${PYK[@]}" >"$WORK/py-split2-send.json" 2>/dev/null \
  || fail "files on a files-one-way link: $(cat "$WORK/py-split2-send.json")"
cmp "$WORK/split.txt" "$WORK/rs-link/split.txt"
$REF msg 127.0.0.1:47681 "words too" --link "$SLINK" --kind prompt "${PYK[@]}" >"$WORK/py-split2-msg.json" 2>/dev/null \
  || fail "msg on a files-one-way link: $(cat "$WORK/py-split2-msg.json")"
wait_for "$WORK/rs-link.log" "prompt #[0-9]* from InteropPyLink: words too"

echo "S3/4 directions: the Rust core opens a messages-only link with the Python receiver"
"$LINK_PEER" 127.0.0.1:47691 InteropPyLinkRx "$WORK/split.txt" --dirs none,both >"$WORK/rs-split3.log" \
  || fail "link_peer --dirs none,both: $(cat "$WORK/rs-split3.log")"
wait_for "$WORK/py-link.log" '"event": "link_opened", .*"dir": "none", "msg": "both", "ai": "auto"'
wait_for "$WORK/py-link.log" '"text": "split hello from rust"'
# link_peer itself fails unless the receiver answered link_direction to the file.
[[ ! -e "$WORK/py-link/split.txt" ]] || fail "a file arrived on a messages-only link"

echo "S4/4 directions: the Rust core opens files-one-way + messages-both with the Python receiver"
"$LINK_PEER" 127.0.0.1:47691 InteropPyLinkRx "$WORK/split.txt" --dirs send,both >"$WORK/rs-split4.log" \
  || fail "link_peer --dirs send,both: $(cat "$WORK/rs-split4.log")"
wait_for "$WORK/py-link.log" '"event": "link_opened", .*"dir": "recv", "msg": "both", "ai": "auto"'
cmp "$WORK/split.txt" "$WORK/py-link/split.txt"

if [[ -n "${HOPPY_KT_CP:-}" ]]; then
  # Classpath of the compiled Android :core module + its tests (CI sets this, see tools/dev.py).
  # The Kotlin core speaks v1 (phase 2 of ADR 0010): every leg is encrypted unless noted.
  KT="java -cp $HOPPY_KT_CP app.hoppy.core.InteropMainKt"
  # Key + trust store shared by every Kotlin process, like the app's filesDir.
  export HOPPY_KT_DIR="$WORK/kt-cfg"
  mkdir -p "$HOPPY_KT_DIR"
  # Waits until FILE has more than N lines matching PATTERN.
  wait_more() {
    for _ in $(seq 1 50); do (( $(grep -c "$2" "$1" 2>/dev/null || true) > $3 )) && return 0; sleep 0.1; done
    fail "no new '$2' in $1: $(cat "$1" 2>/dev/null)"
  }

  echo "K1/9 Kotlin(Android core) → Rust (encrypted, same code on both screens)"
  N="$(grep -c "🔒 encrypted" "$WORK/rs-in.log" || true)"
  $KT send 127.0.0.1 47482 "$WORK/nota 🐰.txt" >"$WORK/kt-send.log" || fail "$(cat "$WORK/kt-send.log")"
  cmp "$WORK/nota 🐰.txt" "$WORK/rs-in/nota 🐰 (1).txt"
  grep -q "session 🔒 encrypted" "$WORK/kt-send.log" || fail "Kotlin sender did not encrypt: $(cat "$WORK/kt-send.log")"
  wait_more "$WORK/rs-in.log" "🔒 encrypted" "$N"
  KT_CODE="$(sas < "$WORK/kt-send.log")"
  RS_CODE="$(grep "🔒 encrypted" "$WORK/rs-in.log" | tail -1 | sas)"
  [[ -n "$KT_CODE" && "$KT_CODE" == "$RS_CODE" ]] || fail "codes differ: Kotlin '$KT_CODE', Rust '$RS_CODE'"
  echo "   code $KT_CODE on both"

  echo "K2/9 Rust → Kotlin (encrypted, same code)"
  $KT receive "$WORK/kt-in" 47483 47592 >"$WORK/kt-in.log" 2>&1 &
  PIDS+=($!)
  wait_for "$WORK/kt-in.log" "receiving on"
  "$BIN" send --to 127.0.0.1:47483 "$WORK/blob.bin" >"$WORK/rs-kt.log"
  sleep 0.3
  cmp "$WORK/blob.bin" "$WORK/kt-in/blob.bin"
  grep -q "🔒 encrypted" "$WORK/rs-kt.log" || fail "Rust → Kotlin not encrypted: $(cat "$WORK/rs-kt.log")"
  RS_CODE="$(sas < "$WORK/rs-kt.log")"
  KT_CODE="$(grep "offer from InteropRust" "$WORK/kt-in.log" | tail -1 | sas)"
  [[ -n "$RS_CODE" && "$RS_CODE" == "$KT_CODE" ]] || fail "codes differ: Rust '$RS_CODE', Kotlin '$KT_CODE'"

  echo "K3/9 discovery: Kotlin sees the Rust receiver as v1"
  $KT peers 47470 | grep InteropRust | grep -q " v1 " || fail "Rust receiver not discovered as v1 by Kotlin"

  echo "K4/9 callback: Kotlin sender → Rust receiver connects back (encrypted)"
  $KT send-peer 47591 --no-direct "$WORK/nota 🐰.txt" >"$WORK/kt-cb.log" || fail "$(cat "$WORK/kt-cb.log")"
  sleep 0.3
  cmp "$WORK/nota 🐰.txt" "$WORK/rs-cb/nota 🐰.txt"
  grep -q "session 🔒 encrypted" "$WORK/kt-cb.log" || fail "callback session not encrypted"

  echo "K5/9 callback: Rust sender → Kotlin receiver connects back (encrypted)"
  "$BIN" send --seed 127.0.0.1:47592 --to InteropKotlin --no-direct "$WORK/nota 🐰.txt" >"$WORK/rs-ktcb.log"
  sleep 0.3
  cmp "$WORK/nota 🐰.txt" "$WORK/kt-in/nota 🐰.txt"
  grep -q "🔒 encrypted" "$WORK/rs-ktcb.log" || fail "callback session not encrypted"

  echo "K6/9 callback: Python sender (direct refused) → Kotlin receiver connects back (encrypted)"
  $REF send 127.0.0.1:1 "$WORK/small.bin" --peer-udp 127.0.0.1:47592 >"$WORK/py-ktcb.json" 2>/dev/null
  sleep 0.3
  cmp "$WORK/small.bin" "$WORK/kt-in/small.bin"
  grep -q '"encrypted": true' "$WORK/py-ktcb.json" || fail "callback session not encrypted"

  echo "K7/9 Python ↔ Kotlin direct (encrypted, same code)"
  $REF send 127.0.0.1:47483 "$WORK/nota 🐰.txt" >"$WORK/py-kt.json" 2>"$WORK/py-kt.log"
  sleep 0.3
  cmp "$WORK/nota 🐰.txt" "$WORK/kt-in/nota 🐰 (1).txt"
  PY_CODE="$(sas < "$WORK/py-kt.log")"
  KT_CODE="$(grep "offer from" "$WORK/kt-in.log" | tail -1 | sas)"
  [[ -n "$PY_CODE" && "$PY_CODE" == "$KT_CODE" ]] || fail "codes differ: Python '$PY_CODE', Kotlin '$KT_CODE'"
  $REF receive "$WORK/py-kt-in" --port 47489 --no-announce >"$WORK/py-kt-in.log" 2>&1 &
  PIDS+=($!); sleep 0.7
  $KT send 127.0.0.1 47489 "$WORK/small.bin" >"$WORK/kt-py.log" || fail "$(cat "$WORK/kt-py.log")"
  cmp "$WORK/small.bin" "$WORK/py-kt-in/small.bin"
  wait_for "$WORK/py-kt-in.log" "offer from"
  KT_CODE="$(sas < "$WORK/kt-py.log")"
  PY_CODE="$(grep "offer from" "$WORK/py-kt-in.log" | sas)"
  [[ -n "$KT_CODE" && "$KT_CODE" == "$PY_CODE" ]] || fail "codes differ: Kotlin '$KT_CODE', Python '$PY_CODE'"

  echo "K8/9 v1 ↔ v0: Kotlin with an old (v0) Python app: plaintext both ways, flagged"
  $KT send 127.0.0.1 47485 "$WORK/small.bin" >"$WORK/kt-v0.log" || fail "$(cat "$WORK/kt-v0.log")"
  cmp "$WORK/small.bin" "$WORK/py-v0/small (1).bin"
  grep -q "session NOT encrypted" "$WORK/kt-v0.log" || fail "plaintext not flagged"
  $REF send 127.0.0.1:47483 "$WORK/small.bin" --v0 >/dev/null 2>&1
  sleep 0.3
  cmp "$WORK/small.bin" "$WORK/kt-in/small (1).bin"
  grep "offer from" "$WORK/kt-in.log" | tail -1 | grep -q "NOT encrypted" || fail "v0 offer not flagged"

  echo "K9/9 aborted handshakes are limited on the Kotlin receiver; busy never falls back"
  OUT="$($REF abort-handshakes 127.0.0.1:47483 7)"
  [[ "$OUT" == '{"served": 5, "refused": 2}' ]] || fail "Kotlin receiver: $OUT"
  wait_for "$WORK/kt-in.log" "broken off right after the handshake"
  if $KT send 127.0.0.1 47483 "$WORK/nota 🐰.txt" >"$WORK/kt-busy.log" 2>&1; then
    fail "a refused receiver must not get a plaintext fallback"
  fi
  grep -q "ReceiverBusyException" "$WORK/kt-busy.log" || fail "no busy: $(cat "$WORK/kt-busy.log")"

  # Links (spec §8) with the Kotlin core. The Rust (L1) and Python (L5) link receivers are
  # still running; the Kotlin link receiver is a fresh process (K9 left kt-in refusing).
  # `--accept-links` is a test-only bypass: HOPPY_TEST=1 must be set for every Rust receiver.
  export HOPPY_TEST=1
  echo "KL1/4 links: Kotlin opens a link with the Rust receiver (files unasked, prompt, close, link_unknown)"
  $KT link 47690 both auto "$WORK/small.bin" >"$WORK/kt-link-rs.log" 2>&1 || fail "$(cat "$WORK/kt-link-rs.log")"
  cmp "$WORK/small.bin" "$WORK/rs-link/small.bin"
  wait_for "$WORK/rs-link.log" "opened with InteropKotlin"
  wait_for "$WORK/rs-link.log" "prompt #[0-9]* from InteropKotlin: hello from kotlin"
  wait_for "$WORK/rs-link.log" "Link with InteropKotlin ended (ClosedByPeer)"
  grep -q 'stale Declined(reason=link_unknown) dropped=true' "$WORK/kt-link-rs.log" || fail "no link_unknown: $(cat "$WORK/kt-link-rs.log")"
  $KT msg 47690 "kotlin says hi" >"$WORK/kt-msg-rs.log" 2>&1 || fail "$(cat "$WORK/kt-msg-rs.log")"
  wait_for "$WORK/rs-link.log" "text #[0-9]* from InteropKotlin: kotlin says hi"

  echo "KL2/4 links: the Rust core opens a link with the Kotlin receiver"
  $KT receive "$WORK/kt-link" 47683 47692 >"$WORK/kt-link.log" 2>&1 &
  PIDS+=($!)
  wait_for "$WORK/kt-link.log" "receiving on"
  "$LINK_PEER" 127.0.0.1:47692 InteropKotlin "$WORK/small.bin" >"$WORK/rs-link-kt.log" \
    || fail "link_peer → Kotlin: $(cat "$WORK/rs-link-kt.log")"
  cmp "$WORK/small.bin" "$WORK/kt-link/small.bin"
  for want in "link open dir=both ai=auto from InteropRustLink" "link files 1 (not asked)" "message prompt link hello from rust"; do
    wait_for "$WORK/kt-link.log" "$want"
  done

  echo "KL3/4 links: Python opens a link with the Kotlin receiver (files, prompt, close, link_unknown)"
  $REF link-open 127.0.0.1:47683 --dir both --ai ask "${PYK[@]}" >"$WORK/py-link-kt.json" 2>/dev/null \
    || fail "link-open → Kotlin: $(cat "$WORK/py-link-kt.json")"
  KLINK="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["link"]["id"])' "$WORK/py-link-kt.json")"
  wait_for "$WORK/kt-link.log" "link open dir=both ai=ask from InteropPyLink"
  $REF send 127.0.0.1:47683 "$WORK/nota 🐰.txt" --link "$KLINK" "${PYK[@]}" >"$WORK/py-link-kt-send.json" 2>/dev/null \
    || fail "send --link → Kotlin: $(cat "$WORK/py-link-kt-send.json")"
  sleep 0.3
  cmp "$WORK/nota 🐰.txt" "$WORK/kt-link/nota 🐰.txt"
  $REF msg 127.0.0.1:47683 "ciao dal python" --link "$KLINK" --kind prompt "${PYK[@]}" >"$WORK/py-msg-kt.json" 2>/dev/null \
    || fail "msg → Kotlin: $(cat "$WORK/py-msg-kt.json")"
  wait_for "$WORK/kt-link.log" "message prompt link ciao dal python"
  $REF link-close 127.0.0.1:47683 "$KLINK" "${PYK[@]}" >/dev/null 2>&1 || fail "link-close → Kotlin"
  if $REF msg 127.0.0.1:47683 "after close" --link "$KLINK" "${PYK[@]}" >"$WORK/py-stale-kt.json" 2>/dev/null; then
    fail "a closed link still accepted a message on the Kotlin receiver"
  fi
  grep -q '"declined": "link_unknown"' "$WORK/py-stale-kt.json" || fail "no link_unknown: $(cat "$WORK/py-stale-kt.json")"

  echo "KL4/4 links: Kotlin opens a link with the Python receiver (files, prompt, close, link_unknown)"
  N="$(grep -c '"event": "link_unknown"' "$WORK/py-link.log" || true)"
  $KT link 47691 both auto "$WORK/nota 🐰.txt" >"$WORK/kt-link-py.log" 2>&1 || fail "$(cat "$WORK/kt-link-py.log")"
  cmp "$WORK/nota 🐰.txt" "$WORK/py-link/nota 🐰.txt"
  for want in '"event": "link_opened", "id": "[0-9a-f]*", "peer": "InteropKotlin"' '"text": "hello from kotlin"' \
              '"event": "link_closed", "id": "[0-9a-f]*", "peer": "InteropKotlin"'; do
    wait_for "$WORK/py-link.log" "$want"
  done
  wait_more "$WORK/py-link.log" '"event": "link_unknown"' "$N"
  grep -q 'stale Declined(reason=link_unknown) dropped=true' "$WORK/kt-link-py.log" || fail "no link_unknown: $(cat "$WORK/kt-link-py.log")"

  # Channels (spec §8.5) with the Kotlin core: two channels never mix.
  echo "KC1/3 channels: Rust and Python → Kotlin"
  "$LINK_PEER" 127.0.0.1:47692 InteropKotlin "$WORK/small.bin" --channels >"$WORK/rs-chan-kt.log" \
    || fail "link_peer --channels → Kotlin: $(cat "$WORK/rs-chan-kt.log")"
  wait_for "$WORK/kt-link.log" '"event":"inbox","channel":"chan-a","kind":"prompt",.*"text":"to chan-a"'
  wait_for "$WORK/kt-link.log" '"event":"inbox","channel":"chan-b","kind":"prompt",.*"text":"to chan-b"'
  wait_for "$WORK/kt-link.log" "finished 1 error=null channel=chan-a"
  grep '"text":"to chan-a"' "$WORK/kt-link.log" | grep -q '"channel":"chan-b"' && fail "chan-a message filed under chan-b"
  $REF link-open 127.0.0.1:47683 --dir both --ai auto "${PYK[@]}" >"$WORK/py-chan-kt.json" 2>/dev/null \
    || fail "link-open → Kotlin: $(cat "$WORK/py-chan-kt.json")"
  KCLINK="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["link"]["id"])' "$WORK/py-chan-kt.json")"
  $REF msg 127.0.0.1:47683 "py chan-b" --link "$KCLINK" --channel chan-b "${PYK[@]}" >"$WORK/py-chan-kt-msg.json" 2>/dev/null \
    || fail "msg --channel → Kotlin: $(cat "$WORK/py-chan-kt-msg.json")"
  wait_for "$WORK/kt-link.log" '"event":"inbox","channel":"chan-b","kind":"text",.*"text":"py chan-b"'

  echo "KC2/3 channels: Kotlin → Rust, \`hoppy msg recv --channel\` keeps them apart"
  for c in chan-a chan-b; do
    $KT msg 47690 "kt to $c" --channel "$c" >"$WORK/kt-chan-msg.log" 2>&1 || fail "$(cat "$WORK/kt-chan-msg.log")"
  done
  wait_for "$WORK/rs-link.log" "from InteropKotlin (channel chan-b): kt to chan-b"
  chan_recv chan-a "$WORK/rs-kt-chan-a.json"
  chan_check "$WORK/rs-kt-chan-a.json" '[x["text"] for x in m] == ["kt to chan-a"]'
  chan_recv chan-b "$WORK/rs-kt-chan-b.json"
  chan_check "$WORK/rs-kt-chan-b.json" '[x["text"] for x in m] == ["kt to chan-b"]'

  echo "KC3/3 channels: Kotlin → Python (message and files on a link)"
  $KT msg 47691 "kt to py" --channel chan-a >"$WORK/kt-chan-py.log" 2>&1 || fail "$(cat "$WORK/kt-chan-py.log")"
  wait_for "$WORK/py-link.log" '"channel": "chan-a", "kind": "text", "text": "kt to py"'
  N="$(grep -c '"event": "files"' "$WORK/py-link.log" || true)"
  $KT link 47691 both auto --channel chan-b "$WORK/nota 🐰.txt" >"$WORK/kt-chan-link-py.log" 2>&1 \
    || fail "$(cat "$WORK/kt-chan-link-py.log")"
  wait_more "$WORK/py-link.log" '"event": "files", .*"channel": "chan-b"' 0
fi
echo "interop OK"

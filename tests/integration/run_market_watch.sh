#!/usr/bin/env bash
# Headless sway integration test for `little_oil market-watch`.
#
# Starts sway with the headless backend and the pixman renderer, opens
# `examples/fake_poe.rs` in market mode (drawing a synthetic exchange order
# book), and drives the real binary end to end:
#
#   1. configure a market_watch region over the fake tooltip and one market
#      (Divine Orb / Chaos Orb),
#   2. run `little_oil market-watch` and let its capture loop settle, OCR the
#      frame, parse the two tables, verify both item names, log the reading
#      and stop after one reading,
#   3. check readings.jsonl, the saved frame PNG and that no input was sent,
#   4. run `little_oil market-watch record`, close the window once the book was
#      seen, and check the line it adds to books.jsonl and that it pauses
#      without the game.
#
# Requires sway, swaymsg, python3, the OCR models (downloaded on first use),
# and a writable /dev/uinput (little_oil opens it at startup).
#
# Environment:
#   LITTLE_OIL_BIN  little_oil binary   (default target/debug/little_oil)
#   FAKE_POE_BIN    fake_poe binary     (default target/debug/examples/fake_poe)
# Missing binaries are built with `cargo build --bin little_oil --example fake_poe`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
LITTLE_OIL="${LITTLE_OIL_BIN:-$ROOT/target/debug/little_oil}"
FAKE_POE="${FAKE_POE_BIN:-$ROOT/target/debug/examples/fake_poe}"

# Market panel offset and size inside the window (fake_poe market layout).
MARKET_X=40
MARKET_Y=40
MARKET_W=1000
MARKET_H=620

WORK=""
SWAY_PID=""
FAKE_PID=""
RECORD_PID=""

cleanup() {
  local status=$?
  [ -n "$FAKE_PID" ] && kill "$FAKE_PID" 2>/dev/null || true
  [ -n "$RECORD_PID" ] && kill "$RECORD_PID" 2>/dev/null || true
  [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
  if [ -n "$WORK" ] && [ "$status" -ne 0 ]; then
    echo "--- diagnostics (work dir: $WORK)" >&2
    for f in sway.log fake.out fake.err little_oil.out little_oil.err; do
      [ -f "$WORK/$f" ] || continue
      echo "--- $f (tail)" >&2
      tail -n 40 "$WORK/$f" >&2 || true
    done
  fi
  if [ -n "$WORK" ] && [ "$status" -eq 0 ]; then
    rm -rf "$WORK"
  fi
  exit "$status"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

wait_for() {
  local pattern=$1 file=$2 tries=$3
  for _ in $(seq 1 "$tries"); do
    grep -qE -- "$pattern" "$file" 2>/dev/null && return 0
    sleep 0.1
  done
  return 1
}

for tool in sway swaymsg python3 cargo; do
  command -v "$tool" >/dev/null || fail "$tool is not on PATH"
done

if [ ! -w /dev/uinput ]; then
  fail "/dev/uinput is not writable — little_oil opens a uinput device at startup.
  Run: sudo modprobe uinput && sudo chmod 666 /dev/uinput"
fi

if [ ! -x "$LITTLE_OIL" ] || [ ! -x "$FAKE_POE" ]; then
  echo "== building little_oil and fake_poe"
  (cd "$ROOT" && cargo build --bin little_oil --example fake_poe)
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/little_oil_market.XXXXXX")"
mkdir -p "$WORK/run" "$WORK/cfg/little_oil" "$WORK/bin"
chmod 700 "$WORK/run"
install -m 755 "$ROOT/tests/integration/bin/niri" "$WORK/bin/niri"

export XDG_RUNTIME_DIR="$WORK/run"
export XDG_CONFIG_HOME="$WORK/cfg"
export PATH="$WORK/bin:$PATH"

cat > "$WORK/sway.conf" <<'CONF'
output HEADLESS-1 resolution 1920x1080 position 0 0 bg #000000 solid_color
for_window [title="Path of Exile"] floating enable
CONF

echo "== starting headless sway"
WLR_BACKENDS=headless WLR_RENDERER=pixman \
  sway -c "$WORK/sway.conf" --unsupported-gpu >"$WORK/sway.log" 2>&1 &
SWAY_PID=$!

shopt -s nullglob
WAYLAND_SOCKET=""
for _ in $(seq 1 200); do
  for f in "$XDG_RUNTIME_DIR"/wayland-*; do
    case "$f" in *.lock) continue ;; esac
    WAYLAND_SOCKET=$f
  done
  [ -n "$WAYLAND_SOCKET" ] && break
  sleep 0.05
done
[ -n "$WAYLAND_SOCKET" ] || fail "sway did not create a Wayland socket"
WAYLAND_DISPLAY="$(basename "$WAYLAND_SOCKET")"
export WAYLAND_DISPLAY

SWAYSOCK=""
for _ in $(seq 1 200); do
  for f in "$XDG_RUNTIME_DIR"/sway-ipc.*.sock; do
    SWAYSOCK=$f
  done
  [ -n "$SWAYSOCK" ] && break
  sleep 0.05
done
[ -n "$SWAYSOCK" ] || fail "sway did not create its IPC socket"
export SWAYSOCK
swaymsg -t get_version >/dev/null || fail "swaymsg cannot talk to sway"

echo "== starting fake_poe in market mode"
echo 0 > "$WORK/items"
LIBGL_ALWAYS_SOFTWARE=1 FAKE_POE_ITEMS="$WORK/items" FAKE_POE_MARKET=1 \
  "$FAKE_POE" >"$WORK/fake.out" 2>"$WORK/fake.err" &
FAKE_PID=$!
wait_for '^READY$' "$WORK/fake.out" 300 || fail "fake_poe never painted its first frame"

for _ in $(seq 1 100); do
  GEOMETRY="$(swaymsg -t get_tree -r | python3 -c '
import json, sys

def walk(node):
    yield node
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        yield from walk(child)

for node in walk(json.load(sys.stdin)):
    if node.get("name") == "Path of Exile":
        rect, window_rect = node["rect"], node["window_rect"]
        print(
            rect["x"] + window_rect["x"],
            rect["y"] + window_rect["y"],
            window_rect["width"],
            window_rect["height"],
        )
        break
' 2>/dev/null)" || GEOMETRY=""
  [ -n "$GEOMETRY" ] && break
  sleep 0.05
done
[ -n "$GEOMETRY" ] || fail "the fake window never appeared in sway's tree"
swaymsg '[title="Path of Exile"] focus' >/dev/null || fail "sway could not focus the fake window"
read -r ORIGIN_X ORIGIN_Y CLIENT_W CLIENT_H <<<"$GEOMETRY"
[ "$CLIENT_W" -ge $((MARKET_X + MARKET_W)) ] || fail "window too narrow (${CLIENT_W}px)"
[ "$CLIENT_H" -ge $((MARKET_Y + MARKET_H)) ] || fail "window too short (${CLIENT_H}px)"

python3 - "$XDG_CONFIG_HOME/little_oil/config.json" \
  "$((ORIGIN_X + MARKET_X))" "$((ORIGIN_Y + MARKET_Y))" <<'PY'
import json
import sys

path, rx, ry = sys.argv[1], *map(int, sys.argv[2:4])
config = {
    # Else a shell inside Hyprland makes little_oil ask that for the focus.
    "desktop": "sway",
    "focus_clicks": 0,
    "pointer_scale": 1.0,
    "market_watch": {
        "region": {"x": rx, "y": ry, "width": 1000, "height": 620},
        "markets": [{"want": "Divine Orb", "have": "Chaos Orb"}],
        "interval_ms": 100,
        "settle_frames": 1,
        "readings_per_market": 1,
        "ocr_scale": 1,
        "save_frames": True,
    },
}
with open(path, "w") as f:
    json.dump(config, f, indent=1)
PY

echo "== little_oil market-watch"
if ! timeout 180 "$LITTLE_OIL" market-watch \
  >"$WORK/little_oil.out" 2>"$WORK/little_oil.err"; then
  fail "market-watch exited non-zero: $(cat "$WORK/little_oil.out" "$WORK/little_oil.err")"
fi

python3 - "$XDG_CONFIG_HOME/little_oil/market_watch" "$WORK/fake.out" <<'PY'
import json
import os
import sys

out_dir, fake_out = sys.argv[1], sys.argv[2]
lines = open(os.path.join(out_dir, "readings.jsonl")).read().splitlines()
assert len(lines) == 1, f"expected 1 reading, got {len(lines)}"
reading = json.loads(lines[0])
assert reading["market"] == {"want": "Divine Orb", "have": "Chaos Orb"}
assert reading["verified"] is True, "both item names were not verified"
frame = reading["frame"]
assert frame and os.path.exists(os.path.join(out_dir, frame)), frame

book = reading["book"]
truth = {
    "available": {
        (1.0, 27.40, 50, False),
        (1.0, 27.44, 18, False),
        (1.0, 27.50, 66, False),
        (1.0, 27.57, 56, False),
        (1.0, 27.60, 25, False),
        (1.0, 27.60, 15120, True),
    },
    "competing": {
        (1.0, 27.40, 2000, False),
        (1.0, 27.38, 1533, False),
        (1.0, 27.37, 1177, False),
        (1.0, 27.36, 903, False),
        (1.0, 27.36, 684, False),
        (1.0, 27.36, 1431668, True),
    },
}
read = 0
for side in ("available", "competing"):
    for level in book[side]:
        key = (*level["ratio"], level["stock"], level["beyond"])
        assert key in truth[side], f"misread {side} level {level}"
        read += 1
    assert len(book[side]) <= 6
assert read + book["unparsed_rows"] == 12, (read, book["unparsed_rows"])
assert read >= 8, f"only {read} of 12 levels read"

fake = open(fake_out).read().splitlines()
assert not any(line.startswith("CLICK ") for line in fake), "market watch sent input"
print(f"   verified reading: {read}/12 levels read, {book['unparsed_rows']} unread, 0 misread")
PY

echo "== little_oil market-watch record"
"$LITTLE_OIL" market-watch record >"$WORK/record.out" 2>"$WORK/record.err" &
RECORD_PID=$!
wait_for '^Reading' "$WORK/record.out" 600 || fail "record mode never saw the book: $(cat "$WORK/record.out" "$WORK/record.err")"
grep -q '^CLICK ' "$WORK/fake.out" && fail "record mode sent input"
# The book is saved once it is gone from the screen.
kill "$FAKE_PID"
FAKE_PID=""
wait_for '^Saved' "$WORK/record.out" 600 || fail "record mode never saved the book: $(cat "$WORK/record.out" "$WORK/record.err")"
wait_for '^Paused: the game is not in front' "$WORK/record.out" 50 || fail "record mode did not pause without the game"
kill "$RECORD_PID"

python3 - "$XDG_CONFIG_HOME/little_oil/market_watch" <<'PY'
import json
import os
import sys

out_dir = sys.argv[1]
lines = open(os.path.join(out_dir, "books.jsonl")).read().splitlines()
recorded, derived = map(json.loads, lines)
assert "derived" not in recorded and derived["derived"] is True, lines
assert recorded["market"] == {"want": "Divine Orb", "have": "Chaos Orb"}, recorded["market"]
assert recorded["reads"] >= 3, recorded["reads"]
assert os.path.exists(os.path.join(out_dir, recorded["frame"]))
assert os.path.exists(os.path.join(out_dir, "panel.json")), "the panel was not learned"
stocks = {
    "available": {27.40: {50}, 27.44: {18}, 27.50: {66}, 27.57: {56}, 27.60: {25, 15120}},
    "competing": {27.40: {2000}, 27.38: {1533}, 27.37: {1177}, 27.36: {903, 684, 1431668}},
}
read = 0
for side, truth in stocks.items():
    for level in recorded["book"][side]:
        assert level["stock"] in truth.get(level["ratio"][1], ()), f"misread {side} {level}"
        read += 1
assert read >= 8, f"only {read} of 12 levels read"


def turned(levels):
    return [{**level, "ratio": level["ratio"][::-1]} for level in levels]


book, reverse = recorded["book"], derived["book"]
assert derived["market"] == {"want": "Chaos Orb", "have": "Divine Orb"}, derived["market"]
assert reverse["available"] == turned(book["competing"]), lines
assert reverse["competing"] == turned(book["available"]), lines
assert derived["id"] != recorded["id"]
for key in ("ts_ms", "frame", "reads", "version"):
    assert derived[key] == recorded[key], key
for b in (book, reverse):
    assert not b.get("available_empty") and not b.get("competing_empty"), lines
print(f"   recorded: {recorded['market']}, {read}/12 levels, {recorded['reads']} reads")
PY

echo "PASS: market-watch read a listed market and recorded a hovered one without input"

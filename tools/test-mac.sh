#!/bin/bash
# Runs the mixer with the installed driver, and separate programs that play and check tones. Nothing is audible: the
# physical output is muted, and the players only play to virtual outputs. The terminal needs microphone permission.
#   tools/test-mac.sh [seconds]
cd "$(dirname "$0")/.." || exit 1
seconds=${1:-20}
exe=target/release/busmix
dir=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$dir"' EXIT
cp $exe "$dir/busmix-player"
cp $exe "$dir/busmix-idle"
cat > "$dir/test.toml" <<'T'
[[input]]
source = { tone = 997.0 }
to = ["A1", "B1"]
[[input]]
source = { virtual = 1 }
to = ["A1", "B2"]
[[input]]
source = { app = "busmix-player" }
to = ["B3"]
# Where the captured program plays: must stay silent, as capturing mutes it
[[input]]
source = { virtual = 2 }
to = []
# Uses audio but plays nothing: capturing it must not fail and start over
[[input]]
source = { app = "busmix-idle" }
to = ["B3"]
[[output]]
bus = "A1"
device = "default"
mute = true
[[microphone]]
bus = "B1"
[[microphone]]
bus = "B2"
[[microphone]]
bus = "B3"
T
before=$($exe devices | grep -B0 default)
$exe play "Busmix In 1" --seconds $((seconds + 14)) > "$dir/p1" 2>&1 &
"$dir/busmix-player" play "Busmix In 2" --seconds $((seconds + 14)) > "$dir/p2" 2>&1 &
"$dir/busmix-idle" listen "Busmix B2" --seconds $((seconds + 14)) > /dev/null 2>&1 &
sleep 1
$exe run "$dir/test.toml" --plain --seconds $((seconds + 10)) > "$dir/mixer" 2>&1 &
sleep 2
pids=()
for b in B1 B2 B3; do
    $exe listen "Busmix $b" --settle 4 --seconds "$seconds" > "$dir/$b" 2>&1 &
    pids+=($!)
done
failed=0
i=0
for b in B1 B2 B3; do
    wait "${pids[$i]}"; code=$?
    [ $code = 0 ] || failed=1
    echo "$b exit $code: $(cat "$dir/$b")"
    i=$((i + 1))
done
wait
tail -10 "$dir/mixer"
if tail -10 "$dir/mixer" | grep -q "opened"; then echo "something was reopened"; failed=1; fi
cat "$dir/p1" "$dir/p2"
[ "$before" = "$($exe devices | grep default)" ] && echo "default devices unchanged"
exit $failed

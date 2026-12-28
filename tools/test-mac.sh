#!/bin/bash
# Runs the mixer with the installed driver, and separate programs that play and check tones. Nothing is audible: the
# physical output is muted, and the players only play to virtual outputs. The terminal needs microphone permission.
# The virtual devices are replaced by the test's, until your own mixer runs again.
#   tools/test-mac.sh [seconds] [sample rate] [buffer]
cd "$(dirname "$0")/.." || exit 1
seconds=${1:-20}
exe=${EXE:-target/release/busmix}
dir=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$dir"' EXIT
cp $exe "$dir/busmix-player"
cp $exe "$dir/busmix-idle"
printf '[sound]\nrate = %s\nbuffer = %s\n' "${2:-48000}" "${3:-480}" > "$dir/test.toml"
cat >> "$dir/test.toml" <<'T'
[[input]]
id = "tone"
name = "Tone"
to = ["muted", "b1"]
source = [{ from = { tone = 997.0 } }]
# What a program plays to a virtual output, through a bus into another bus
[[input]]
id = "in1"
name = "Busmix In 1"
to = ["muted", "group"]
source = [{ from = "output" }]
[[input]]
id = "app"
name = "Application"
to = ["b3"]
# The second one uses audio but plays nothing: capturing it must not fail and start over
source = [{ from = { app = "busmix-player" } }, { from = { app = "busmix-idle" } }]
# Where the captured program plays: must stay silent, as capturing mutes it
[[input]]
id = "in2"
name = "Busmix In 2"
source = [{ from = "output" }]
[[bus]]
id = "muted"
name = "Speakers"
device = "default"
mute = true
[[bus]]
id = "group"
name = "Group"
to = ["b2"]
[[bus]]
id = "b1"
name = "Busmix B1"
microphone = true
[[bus]]
id = "b2"
name = "Busmix B2"
microphone = true
[[bus]]
id = "b3"
name = "Busmix B3"
microphone = true
T
before=$($exe devices | grep -B0 default)
$exe run "$dir/test.toml" --plain --seconds $((seconds + 14)) > "$dir/mixer" 2>&1 &
sleep 2
$exe play "Busmix In 1" --seconds $((seconds + 10)) > "$dir/p1" 2>&1 &
"$dir/busmix-player" play "Busmix In 2" --seconds $((seconds + 10)) > "$dir/p2" 2>&1 &
"$dir/busmix-idle" listen "Busmix B2" --seconds $((seconds + 6)) > /dev/null 2>&1 &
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
tail -16 "$dir/mixer"
if tail -16 "$dir/mixer" | grep -q "opened"; then echo "something was reopened"; failed=1; fi
cat "$dir/p1" "$dir/p2"
[ "$before" = "$($exe devices | grep default)" ] && echo "default devices unchanged"
exit $failed

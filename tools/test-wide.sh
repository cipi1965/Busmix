#!/bin/bash
# Strips with 8 channels for a while on the Mac, like test-wide.ps1: a program plays another tone to each channel of a
# virtual output, and another one checks them all as a microphone, sample by sample. Beside that, 8 channels go through all
# effects, crossed in the matrix. Nothing is audible: the physical output is muted. Needs the installed driver, microphone
# permission for the terminal, and no other mixer. Yours brings its own virtual devices back.
#   tools/test-wide.sh [channels] [seconds]
cd "$(dirname "$0")/.." || exit 1
channels=${1:-8}
seconds=${2:-600}
exe=${EXE:-target/release/busmix}
dir=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$dir"' EXIT
sed "s/channels = 8/channels = $channels/" > "$dir/wide.toml" <<'T'
[[input]]
id = "wide-in"
name = "Wide In"
channels = 8
to = ["muted", "group"]
source = [{ from = "output" }]
[[input]]
id = "worked-on"
name = "Worked on"
channels = 8
to = ["muted"]
gate = { on = true }
equalizer = { on = true, cutting = true, low = 200.0, low_gain = -3.0, mid = 3000.0, mid_gain = 5.0, high = 9000.0, high_gain = 3.0 }
compressor = { on = true, threshold = -30.0, makeup = 6.0 }
source = [{ from = { tone = 440.0 } }]
[input.grids]
muted = [[1, 2, -6.0], [2, 1, -3.0]]
[[bus]]
id = "muted"
name = "Speakers"
channels = 8
device = "default"
outputs = [1, 2]
mute = true
[[bus]]
id = "group"
name = "Group"
channels = 8
to = ["wide-mic"]
[[bus]]
id = "wide-mic"
name = "Wide Mic"
channels = 8
microphone = true
T
used() { ps -o time= -p "$1" | awk -F'[:.]' '{ print ($1 * 60 + $2) + $3 / 100 }'; }
$exe run "$dir/wide.toml" --plain > "$dir/mixer" 2>&1 &
mixer=$!
sleep 5
$exe play "Wide In" --hz 431 --apart 170 --seconds $((seconds + 20)) > "$dir/player" 2>&1 &
sleep 3
before=$(used $mixer)
from=$SECONDS
$exe listen "Wide Mic" --hz 431 --apart 170 --settle 4 --seconds "$seconds" > "$dir/listener" 2>&1
code=$?
echo "$channels channels, $seconds s: exit $code, the mixer used $(echo "$(used $mixer) $before $((SECONDS - from))" | awk '{ printf "%.1f", 100 * ($1 - $2) / $3 }')% of a core"
cat "$dir/player"
grep -v "each second" "$dir/listener"
tail -9 "$dir/mixer"
exit $code

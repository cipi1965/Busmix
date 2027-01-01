# Controlling Busmix from other programs

WebSocket, by default at `ws://<address>:8426/`. Every message is a text with one JSON object that has a `type`. This is
protocol 1. New fields and message types can be added to it, so ignore what you don't know.

Levels are in dB with one decimal. -60 is silence.

## Connecting

Busmix speaks first:

    {"type": "hello", "app": "Busmix", "version": "0.7.0", "protocol": 1, "challenge": null}

Answer within 10 seconds. The name is shown in Busmix:

    {"type": "login", "name": "Companion", "proof": "5bdc..."}

`proof` is only needed if there's a `challenge`, which is so for other computers. It's the HMAC-SHA-256 of the challenge
(the text as it is) with the password as the key, in lower-case hexadecimal. In Node:

    createHmac('sha256', password).update(challenge).digest('hex')

With a wrong password, `{"type": "refused", "message": "..."}` comes after a second and the connection ends. Connections
with an `Origin` header are refused, as those are from web pages.

## What Busmix tells

After the login, and whenever strips are added, removed or moved, scenes are changed or chosen, or the settings of the sound or the faders change, there's all of it:

    {"type": "state", "rate": 48000, "buffer": 480, "most": 12.0, "inputs": [...], "buses": [...], "scenes": [...]}

    an input: {"id": "input2", "name": "Music", "level": -10.0, "mute": false, "channels": 2, "solo": false,
               "sources": [{"id": "app:com.spotify.client", "name": "Spotify", "level": 0.0, "mute": false, "problem": null}],
               "effects": {"noise": false, "gate": false, "equalizer": true, "compressor": false, "ducking": false},
               "sends": {"physical1": {"on": true, "level": 0.0}, "virtual1": {"on": false, "level": -18.0}},
               "plugins": [{"id": "...", "name": "LoudMax", "on": true, "problem": null}], "problem": null}
    a bus:    the same without solo, sources and effects, but with "physical": whether it plays to a device, and
              "bus_effects": {"noise": false, "equalizer": false, "compressor": false, "ducking": false, "limiter": true}

A bus also has `"delay": {"on": true, "all": 40.0, "channels": [0.0, 12.5]}`: how much later it plays, in milliseconds, and how
much more each of its channels. Every strip has `"loudness": {"on": false, "target": -23.0}`: whether its whole programme is
being measured, and how loud it should be in LUFS, or null. What's measured comes with the meters.

A bus that's a recorder also has `"recording": {"on": true, "seconds": 75, "file": "Recorder 2027-01-01 02.16.flac",
"problem": null}`. After it ended, these are about the last file; `problem` says why it couldn't start or go on.

Each of `scenes` is `{"id": "...", "name": "Show", "chosen": true}`. At most one is chosen: the last that was, whatever has
been changed since. Older versions don't have `scenes`.

`most` is how far up the faders of inputs and buses go: 6 to 36, as set in Busmix. Older versions don't say; there it's 12.

Inputs are `input1`, `input2` and so on, buses that play to a device `physical1`, and others `virtual1`. A strip keeps its
ID, whatever its name or place, until it's removed; then the next new one can get it. A bus also gets another one when it
becomes physical or virtual. `sends` has every bus something can go to, by ID. `problem` says why something isn't working.

`channels` is how many a strip has: 1, 2, 4, 6 or 8. If a strip or the bus has more than 2, or someone has changed which channels
go where, the send also has its crossings that are on, each with the strip's channel, the bus's channel, both counted from
1, and the level there:

    "sends": {"physical1": {"on": true, "level": 0.0, "crossings": [[1, 1, 0.0], [2, 2, 0.0], [3, 1, -3.0], [3, 2, -3.0]]}}

Without `crossings`, channel 1 goes to 1 and 2 to 2.

When something else changes, whoever did it, the strips it's on come again, whole, at most about 30 times a second:

    {"type": "changed", "inputs": [...], "buses": [...]}

## Setting things

    {"type": "set", "input": "input2", "level": -20}

First say what, with `input` or `bus` and an ID. For something of that strip, add one of:

- `"source"`: the ID of a source of the input
- `"send"`: the ID of a bus it goes to. With `"crossing": [3, 1]`, it's about the strip's channel 3 in the bus's channel 1.
- `"effect"`: `"noise"`, `"gate"` (inputs), `"equalizer"`, `"compressor"`, `"ducking"`, `"limiter"` or `"delay"` (buses)
- `"plugin"`: the ID of a plugin

Then say one or more of:

- `"level"`: -60 to `most` for a strip, to 12 for a source, and to 0 for a send and a crossing, which has steps of 0.5. More
  or less than that is taken as the nearest.
- `"by"`: dB to add to the level instead, such as -3
- `"fade"`: with either of these, the seconds to take, up to 3600. Something else that moves the level ends the fade.
- `"mute"`: strips and sources; `"solo"`: inputs; `"on"`: sends, crossings, effects and plugins. `true`, `false` or `"toggle"`
- `"ms"`: with the effect `"delay"`, how much later the bus plays, 0 to 1000. With `"channel": 2` it's how much more that channel
  does, counted from 1, 0 to 100.
- `"measure"`: strips. `true` starts to measure the loudness of the programme from nothing, `false` stops, and `"toggle"` does
  either.
- `"target"`: strips. How loud it should be, -60 to -1 LUFS, or 0 for no target.
- `"record"`: recorders. `true` starts a new file, `false` ends it, and `"toggle"` does either.

A send keeps its level while it's off, and setting the level doesn't turn it on. The same goes for a crossing, until
the strip or the bus gets another number of channels.

    {"type": "set", "input": "input2", "send": "virtual1", "on": "toggle"}
    {"type": "set", "bus": "physical1", "by": -60, "fade": 3}

A scene sets many things at once. Choose it by its ID or its name, or take the one after the chosen one:

    {"type": "scene", "scene": "Show"}
    {"type": "scene", "next": true}

Any message can have an `id`, a text or number that comes back in `{"type": "done", "id": 7}`. If it doesn't work, nothing
of it is done, and there's `{"type": "error", "id": 7, "message": "..."}`, also without an `id`.

## Meters

    {"type": "meters", "on": true}

From then on, 10 times a second or as often as is set in Busmix (5 to 50), the peaks of each channel of a strip since the
last ones, after the fader. There are as many as the strip has, so 2 or more:

    {"type": "meters", "inputs": {"input2": [-18.3, -17.9]}, "buses": {"physical1": [-20.0, -19.4]}}

Strips whose loudness is measured, or was, have that here too, also after it was stopped. Integrated, short-term (3 s) and
momentary (0.4 s) are in LUFS, the range in LU and the highest true peak in dBTP. Each is null while it's silent or too short:

    "loudness": {"physical1": {"seconds": 75, "integrated": -21.3, "short": -21.4, "momentary": -21.2, "range": 7.3, "peak": -3.2}}

## Limits

32 connections, and messages of 64 KB. Busmix pings every 5 seconds, which WebSocket libraries answer by themselves; one
that gives no sign of life for 16 seconds, or doesn't take what's sent for 2, is disconnected. All are when the port, the
password or who may connect is changed.

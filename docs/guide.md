# How Busmix works

What the window doesn't say by itself, and how things are called in the setup file. The [README](../README.md) is about
installing Busmix.

## The setup

The window keeps its setup in `~/Library/Application Support/Busmix` or `%APPDATA%\Busmix`. Only one mixer can run at a
time. `busmix run` also reads files from before buses had names.

Applications know a virtual device by the ID in the setup, so it can get another name while they use it.

## Buffer, sample rate and main output

The button at the bottom of the window sets the buffer and the sample rate (`[sound]` in the file: `rate = 48000`,
`buffer = 480`). The buffer is in samples of that rate; a device that can't have it takes the nearest size it can. The
virtual devices change their rate too, and real devices keep theirs and are converted.

A device can have a buffer of its own, chosen in the same place (`[sound.devices]` in the file, with the devices' IDs:
`"BuiltInSpeakerDevice" = 64`). An ASIO device has one for its inputs and outputs. The mixer works in the blocks of the
main output, so that one's size counts for the delay of everything. Versions up to 0.10.1 can't read such a file.

The other button there chooses the main output (`main = "<ID of a physical bus>"` in `[sound]`). It has the least delay,
and so have the inputs of the same device if that runs at the mixer's rate. A chosen one that returns becomes the main output
again.

Devices that come and go don't interrupt the others. An application that's recorded, and an input that has to be opened
another way, are opened a second time before the first one ends (not with ASIO, where a driver has only one user).

The main output is the clock: its audio callback runs the engine. It's the chosen physical bus or, without a choice or
while that one isn't connected, the first with a connected device. Every other device is joined by a `link`,
which resamples very slightly faster or slower to keep a constant delay. When another device becomes the main output, it
goes on exactly where the last one stopped, so the others don't notice; the two that change fade over to their new delay.
Should the main output not ask for sound in time, as when it's unplugged, a thread of the mixer's own stands in for it
about a millisecond later. Nothing on an audio thread locks, allocates or
waits.

## The window

Inputs are on the left, physical and virtual buses on the right, and each side scrolls by itself. Drag the line between them
to give one side more room, or choose it with Tab and use the left and right arrows. A double click puts it back where
Busmix had it: just after the last input, but not beyond the middle. It keeps its share of the window's width, as
`inputs_share` in `window.toml`, next to the setup. Versions up to 0.14.0 can't read a file with that, and use their defaults
for what's in it.

Drag a strip by its name to put it somewhere else among the inputs, the physical or the virtual buses; Escape puts it back.
"Move left" and "Move right" in the menu behind the name do the same. The buttons for the buses have the same order on all
strips, and so have lists and menus. Nothing about the sound changes, and the main output stays what it is.

On a Mac, the menu bar has the same things and their shortcuts: scenes (⌘1 to ⌘9, ⌘E for the next one, ⌘S to save changes),
a new input (⌘N), mute, record, the main output, keys and MIDI (⌘K) and settings (⌘,). What can't be done now is grey. These
shortcuts work while Busmix is in front; for ones that work everywhere, see [Keys and MIDI](#keys-and-midi).

## Faders and routes

A strip's bus buttons are also small faders: drag one sideways to make that route quieter (`levels` in the file, in dB
by bus ID). They go up to 0 dB; the strip's fader is for all its routes together.

A right click on a fader, or on the number below it, types the level: "-12.5" and Enter, or "off". It's the same for the
sliders in a strip's options, such as a threshold in dB, a time in ms or s, or a frequency as 3000 or 3k; on a point of the
equalizer, it's the gain. Escape leaves the value as it was, and Tab goes on to the next one in the options. With the
keyboard, Enter on a fader or slider does the same. A right click on a bus button opens the matrix instead.

Faders of inputs and buses go up to +12 dB. "Settings" at the bottom of the window changes that, from +6 to +36 (`most` under
`[faders]` in the file); those above a lower maximum come down to it. A higher one leaves less of the fader for levels
below 0 dB. Above that a bus can distort; its limiter, which comes after the fader, prevents it.

A physical bus's fader can also be its device's volume ("Fader sets the device's volume" in the bus's menu,
`device_volume = true` in the file). Then 0 dB is the device's 100 %, what's above that is done by the mixer, and the
system's volume and mute move the fader as well. When it's first asked, the device is turned down by 3 dB for a moment, as
some, like NDI's on the Mac, only claim to have a volume. ASIO devices have none.

## Busmix as the system's output

"Keep Busmix as the output" in Settings makes one of the mixer's virtual outputs the default output of the Mac or of
Windows, so that all sound comes through the mixer (`output = "<ID of an input that shows as an output>"` under `[sound]`
in the file). If there's no such input, turning it on adds "System audio". When you connect a device or choose one in the
system's sound menu, Busmix takes the default back, and buses set to "Default output" play on that device. Buses with a
device of their own stay there. Applications with their own choice of output keep it, and so do the Mac's alert sounds.
Music may still pause for a moment as a device is connected: the system changes the output first.

Meanwhile the volume buttons, and the system's volume, are the fader of the bus chosen at "Volume buttons control"
(`volume_buttons = "<bus ID>"`, or the main output without it). 0 dB is 100 %, and a fader above that shows as 100 % too.
Muting mutes the bus.

Turning it off or quitting Busmix gives the system the last real output back. If another program changes the output all
the time, Busmix gives up and says so there. On a Mac this needs the Busmix driver of this version.

## Applications that record a bus

"+ Add application" at the bottom of a virtual bus makes an application record that bus instead of the microphone,
without changing anything in the application (`heard_by` in the file). It says "Recording" while it does. Each application
records one bus at a time. Taking it out of the list or quitting Busmix gives back what it had before.

The application has to be set to "Default" in its own settings, and some only follow after a restart. One that's marked
"uses another microphone" has its own choice: choose the bus there, with "Show as a microphone in other apps" in the bus's
menu.

On Windows this changes the default microphone of that application, for calls too. Programs that use ASIO can't be
changed this way. One that records in the first second after it was opened may still have the microphone from before.

On a Mac, "Busmix Microphone" is the default input while a bus has applications. It gives each of them its bus, the
first two channels of it, and passes your microphone on to all others, which hear it a little later than without Busmix.
That microphone is open only while one of them records, so the first moment of a recording is missing there. It's the
default input as it was before, and follows when you choose another one in System Settings. "Microphone for all other
applications" in Settings chooses a fixed one (`microphone` under `[sound]` in the file). This needs the Busmix driver
of this version.

## Options

"Options" on a strip, one of its badges or its waveform opens a window with its effects, insert, plugins, matrix and
analyzer, loudness, and for a bus also its delay. The mixer goes on beside it. There's one such window: opened from another strip, it shows that one. In a larger
one the equalizer and the analyzer's pictures get the room. It closes with Escape, and together with the mixer's window.

## Meters and analyzer

Meters and waveforms show a strip after its fader, and a bus after its limiter too. The line on a meter is the highest level
of the last moments. "Peak" keeps the highest one until it's clicked, and is red from 0 dB on. The waveform on a strip is of
about three seconds, red where the sound reached 0 dB; a click on it opens the analyzer.

![The analyzer of an input, with its frequencies now, those of the last ten seconds, and the waveform](analyzer.png)

The analyzer shows the frequencies from 20 Hz to 20 kHz, with the highest since it was opened as a grey line. A tone at full
scale is at 0 dB. Of left and right the louder one counts, and more channels are added up to these two. Beside it, the
spectrogram has the frequencies of the last ten seconds, low ones at the bottom: brighter is louder. The mouse over one of
the two marks the same frequency in the other. "Freeze" stops the pictures, not the sound.

The frequencies are also behind the equalizer, there of the sound that leaves the equalizer, before compressor and fader.
They're only worked out while one of the two is open, so the spectrogram starts empty.

A bell of the equalizer can have a width (Q) of 0.3 to 16, where more is narrower. A shelf gets no steeper than 4.

## Loudness

![The loudness of a strip: the last five minutes as a graph, and the numbers beside it](loudness.png)

This tab measures how loud a strip is to people, in LUFS, as ITU-R BS.1770 and EBU R 128 say: after the fader, and on a bus
after its limiter. The filled area is the momentary loudness (the last 0.4 s) and the line the short-term one (3 s). Both
move while the tab is open. "Start" measures the whole programme: its integrated loudness, where quiet parts don't count, its
range, and the highest true peak, which can be between two samples. That goes on with the window closed until it's stopped,
on as many strips as wanted; "LUFS" on a strip says so. "Go on" continues a stopped one. The results are gone when Busmix
quits.

A target marks how loud it should be: -24 and -23 LUFS are for television in America and Europe, -16 is usual for podcasts and
-14 for music streaming. It changes nothing in the sound. It's kept in the setup, where it can have any value, as
`loudness_target = -18.0`. Of 5.1 and 7.1, the LFE doesn't count, and the surrounds at the sides count a bit more.

## Delay

A bus can play up to 1000 ms later, to fit a video, and each of its channels up to 100 ms more, for speakers that stand
further away. Numbers are typed in milliseconds or in metres, which are how far sound gets in that time at 20 °C. For a speaker
further back in the room, type how far it is from the one in front; then both are heard at once.

The delay is the last thing on the way out of a bus: to its device, to applications that record it, and to the network. Other
buses and recorders that it goes to get the sound without it, and meters, analyzer and loudness show the sound before it.
Changes fade over within 20 ms. In the setup it's in milliseconds, for the channels in their order:

    [[bus]]
    delay = { on = true, all = 40.0, channels = [0.0, 0.0, 35.0, 35.0] }

Versions up to 0.14.0 can't read a file with a delay of a bus or a target for loudness.

## Undo and redo

"Undo" and "Redo" at the bottom of the window, or ⌘Z and ⇧⌘Z (Ctrl+Z and Ctrl+Y on Windows), take back the last 100 things
done in Busmix's windows, one by one; rest the mouse on the button to see what it is. Dragging a fader is one step, and so are a
scene and a preset, however they were chosen. A strip that was removed comes back with all it had. Only what the step changed
goes back: a level that a controller has moved since stays. Not included are what controllers and devices change, recordings,
and what's set in plugins' own windows. The steps are forgotten when Busmix quits.

## Scenes

A scene keeps how the mixer is set, to have it like that again with one click: levels, mute and solo, where strips go, and effects
and delays. "Scenes" at the bottom of the window makes one and lists them. The arrow beside one says which of these it sets, and
in how many seconds levels get there; everything else changes at once. A level that's moved during that time stays where it's put.

Strips, their sources and devices aren't part of a scene. It doesn't touch a strip that was added after it was saved, nor levels and
effects that it's told to leave. When something was changed since, the button says so, and the list offers to save that.
Scenes are `[[scene]]` in the setup, and controllers can choose them too.

## Presets

"Presets" in the tab "Effects" uses the same effects on another strip: noise removal, gate, equalizer, compressor and limiter,
with their switches. Ducking, the insert and plugins stay as they are. A bus has no gate and an input no limiter, so those are
left out there. The ready-made ones are starting points: voices and instruments differ, so set at least the thresholds
of the gate and the compressor by the meters. Your own are in `presets.toml`, next to the setup but for all setups.

## Keys and MIDI

"Keys and MIDI" at the bottom of the window opens a window with what keys and MIDI controllers do. "+ Add" chooses what:
mute, solo, the level, where a strip goes, recording, scenes, and "is heard while held", which is push to talk (mute the strip
first). Then click under "Key" or "MIDI", and press the key or move the knob. Backspace instead takes it away, and Escape leaves it as
it was.

Keys work in every application, also while Busmix's window is closed, and nothing else gets them. So they need ⌃, ⌥ or ⌘ (Ctrl, Alt
or the Windows key), or have to be function keys. If another application has a key, Busmix says so; macOS doesn't always
notice that.

Busmix hears every MIDI device that's connected: notes, controls, programs and pitch bend, on any channel. A knob or fader
without a motor takes hold of a level once it passes where the level is, so that nothing jumps. With "Sends back", the
device gets the notes and controls that it sends itself, with what the mixer does: lights show what's muted, and motor faders
move. Programs aren't sent back. Devices need to send plain MIDI; a mode for one music program, such as Mackie Control, works
as far as its buttons and faders are notes and pitch bend. On Windows, most devices can only be used by one program at
a time.

In the setup, strips and scenes are given by their IDs:

```toml
[[control]]
do = { heard = "mic" }      # mute, heard, silent, solo, level, louder, quieter, record, scene
key = "ctrl-alt-m"

[[control]]
do = { level = "music" }
midi = { device = "nanoKONTROL2", channel = 1, signal = { control = 7 } }  # or note, program, "pitch-bend"

[[control]]
do = { send = ["mic", "call"] }
key = "f13"

[[control]]
do = "next-scene"
key = "ctrl-alt-right"

[midi]
sends_back = ["nanoKONTROL2"]
```

`busmix run` has the MIDI devices, but not the keys. Versions up to 0.14.0 can't read a file with scenes, keys or MIDI.

## Mono, upmix and downmix

Strips and buses can be mono or have 2, 4, 6 (5.1) or 8 (7.1) channels, set in the menu beside their name. Where a strip goes to a
bus with other channels, the tab "Matrix" of its options says how. Each way from a strip to a bus has its own choice.

A mono strip mixes left and right into one, each at half the level (-6 dB), so that what's in the middle stays as loud. For a
microphone at a single input of an interface, choose only that input beside the device's name. Otherwise it's mixed with the empty
one and only half as loud. A mono input is heard on both sides of a bus; to have it on one side, turn the other crossing down in the
matrix. A mono bus plays the same on both outputs of its device, or on one that's chosen. Applications, DAWs, VBAN and Sendspin get
two channels with the same sound. In the setup it's `channels = 1`; versions up to 0.16.0 can't read a file with that.

Downmix, from 6 or 8 channels to fewer, has three sets of levels. The matrix shows them, and each can still be changed.

- **Film**, as it is at first: centre and surrounds at -3 dB, LFE at -6 dB.
- **Standard**: the levels of ITU-R BS.775, without LFE.
- **Clear voices**: the centre louder than the rest.

"Adaptive" keeps the sound of each channel where the same sound is in several of them: what would cancel or sound hollow is
lined up first, band by band. It delays this way by about 11 ms. Without it, channels are only added up. A bus with 6 or 8
channels has the same choices for a device with fewer outputs, such as headphones: click the outputs beside its name.

Upmix, to 6 or 8 channels from fewer, is off at first.

- **All speakers** plays the same from each, without a delay.
- **Surround** moves voices and what else is in the middle to the centre, and half of the room around them to the sides and
  back. "Centre" says how much of the middle moves: at 0 % it stays left and right. It delays this way by about 21 ms. From
  6 to 8 channels it only shares the surround between the sides and the back, without a delay.

Each speaker then has a level. LFE is off at first, as the others have all the bass; turned on, it gets a copy of what's
below 120 Hz. In the setup file these are `mixes` of an input or bus, and `adaptive` of a bus for its device:

```toml
mixes = { living-room = { to = "surround", centre = 50 } }  # or "everywhere", "adaptive"
```

## Noise removal and ducking

Noise removal is RNNoise, a small neural network that knows voices, from the library `nnnoiseless`. It also takes music
away. Ducking hears its inputs after their effects and before their faders; one that's muted, or silent because of others'
solo, turns nothing down. In the file they are `noise` (`on`, `amount`) and `ducking` (`on`, `threshold`, `range`,
`attack`, `hold`, `release`, `listens_to` with the IDs of inputs, and for an input `acts_on` with those of buses, if it's
not all of them). Versions up to 0.10.1 can't read a file that has them, and 0.11.0 can't
read one with noise removal on a bus.

## Inserts

An insert (`insert` of an input or a bus in the file) goes through devices (`output` and `input`, with `outputs` and
`inputs` for the channels) or a DAW (`daw = true`). For a DAW on the Mac there are two virtual devices with the strip's
name, "... send" to record from and "... return" to play to; on Windows they are channels of Busmix's ASIO device. A DAW
that takes only one device needs both joined in Audio MIDI Setup. While the return's device is gone, or no program plays
to it, the strip plays its own sound, or nothing with `silent = true`. The strip is later by the way out and back, which
the panel can measure; others don't wait for it. It works on strips with 1 or 2 channels.

## Sendspin

Sendspin devices (`from = "sendspin"` as a source, `sendspin = true` on a bus) are one for each strip, with its name. They're
found over mDNS (`_sendspin._tcp`), listen on TCP ports from 8928, and only do something for servers that were paired with
the code in the strip's panel. The secrets are in `sendspin.toml`, next to the setup but not part of it; they go when the
strip stops being a device. Sound is stereo at 48 kHz without compression. What a server plays is timed so that the main
output plays it when it should: that counts the mixer's own buffers and what the device says about its delay, but not the
delay of plugins and inserts, for which the server can set one. Buses on other devices are off by their difference.

## VBAN

An input can play VBAN streams, and a bus can be sent as up to 8:

```toml
[vban]
port = 6980   # where streams come in, for all inputs

[[input]]
id = "games"
name = "Games"
source = [{ from = { vban = { name = "Stream1", address = "192.168.1.20" } }, delay = 20 }]

[[bus]]
id = "speakers"
name = "Speakers"
vban = { on = true, to = [{ address = "192.168.1.31", port = 6980, name = "Speakers", bits = 24 }] }
```

A stream is taken only from the address it was chosen from. `delay` is how long after it was sent a packet plays, 5 to
200 ms: less for a cable, more for Wi-Fi, which can hold packets back for so long that it takes 100 ms. Packets that come later than that are lost, which the stream's panel counts.
Busmix opens the port only while an input has a stream or the panel for choosing one is open; Windows may then ask
whether its firewall should let Busmix receive. Another program that receives VBAN on the same computer, such as
Voicemeeter, needs a port of its own.

A bus is sent after its fader and limiter, with all its channels, as 16 or 24 bit. VBAN gives no answer, so Busmix can't
tell whether anyone listens. It has no password and isn't encrypted either: use it on a network you trust. Only sound over
IPv4 is supported, not VBAN's text, MIDI or compressed streams. A stream that comes back to the bus it was sent from
makes a loop, which Busmix can't see.

## Recorders

"Add bus" beside the virtual buses can add a recorder: a bus that's written into files. What goes to it, its channels,
effects, fader and mute count for what's recorded, and it can go on to other buses. "Record" starts a new file, named after
the strip with date and time, and "Stop" ends it; the line below shows it in its folder, and the one with the format opens
the settings:

| Format | Quality | |
|---|---|---|
| WAV | 16 or 24 bit, or 32 bit float | Exact, at the mixer's sample rate. Above 4 GB it becomes RF64, which most programs open |
| FLAC | 16 or 24 bit | The same sound in less room |
| Opus | 96 to 256 kbit/s for each pair of channels | Always at 48 kHz |
| MP3 | 128 to 320 kbit/s | Only 1 or 2 channels, at 44.1 or 48 kHz. Mono takes half the kbit/s, as with Opus |

Files of 6 and 8 channels say which speakers they're for. The setup has it like this; without `folder`, it's `Busmix` in
your music:

```toml
[[bus]]
id = "tape"
name = "Recorder"
recorder = { format = "flac", quality = 24, folder = "/Volumes/Sound/Takes" }
```

Recording never starts by itself. Quitting Busmix, removing the strip, or changing its channels or the sample rate ends the
file; the format and the folder can't be changed meanwhile. If the computer stops, all but the last seconds can be
played. A disk that stands still for more than 4 seconds leaves silence of the same length, and the strip says so.

## Plugins

Plugins are looked for in the usual VST3 folders, and in `BUSMIX_VST3` if that's set. Each one is first tried in a
program of its own; `plugins.toml`, next to the setup, remembers how that went until the plugin changes.
`busmix-plugins` has to be next to the program that uses it. Not supported: VST2, instruments, side chains, plugins
that aren't stereo, and Intel plugins on Apple silicon.

A strip with plugins hands each block to `busmix-plugins` and takes the result with the next one, so its sound comes one
block later, plus what the plugins add. What isn't ready in time is heard without plugins. If the program ends or a
plugin hangs, the mixer starts it again with the last settings; after three times within ten minutes, that plugin stays
off until someone tries again.

## Remote control

Controllers such as Bitfocus Companion can connect over WebSocket once Remote is turned on at the bottom of the window, or
with `busmix run --remote`; [PROTOCOL.md](../crates/remote/PROTOCOL.md) says what they send and get. Who may
connect is in `remote.toml`, next to the setup: only this computer at first, and others with the password that's in it.

## Opening at login

The mixer has an icon in the Mac's menu bar or Windows' tray. "Settings" at the bottom of the window has "Open at login",
whether it then shows its window, and whether the close button hides it or quits; `window.toml`, next to the setup,
remembers that. `--background` starts it without a window.

## Updates

Busmix looks for a new version once a day, unless that's turned off in "Settings". It never interrupts: a button at the
bottom of the window and a line in the menu of its icon say that there's one. They open a window with what's new, where it
can be installed or skipped. Installing it asks for an administrator, and stops the sound until Busmix has opened again. On
Windows, close music programs that use Busmix as an ASIO device before that. The list of versions comes from GitHub;
nothing about the computer or the setup is sent.

## Applications on Windows

Windows can't mute an application that is being recorded. So one that's a source plays to the virtual output of its input
instead: the mixer chooses that for it, as Windows' volume mixer would. An input that doesn't show as an output gets one
for its applications, which Windows lists too. As Windows mixes what they play, it also sets how loud each one is, and
can't make it louder than it is: their faders end at 0 dB. An application returns to its earlier output when it's removed
or the mixer ends. One that looks for its output only when it starts has to be started again, and one with an output
chosen in its own settings stays there. Microsoft doesn't document how to do this: where it doesn't work, with "Also play
directly", and in a second input, the application is recorded, and heard wherever it plays too.

Windows makes a new output the default one. `default` in a configuration still means the last real one.

## ASIO on Windows

Devices with an ASIO driver are in the lists too, one at a time. Each driver is first tried by
`busmix-plugins`, a program of its own; one that crashes there isn't used until Busmix is started again. If the main
output is an ASIO device at the mixer's rate, its inputs are in the same block as its outputs, without any delay between.

In DAWs, Busmix is an ASIO device itself (64 bits), with the channels of all inputs that have the source "Output in DAWs"
and of all buses that show as a microphone in DAWs. Several can use it at once. What they play is in the mixer two
of their buffers later, or a little more if theirs are smaller than the mixer's.
The installer sets it up; by hand, as administrator and from a folder where it can stay:

    regsvr32 busmix_asio.dll

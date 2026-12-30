# Busmix (working name)

A virtual audio mixer for macOS and Windows. Inputs and buses are added, renamed and removed while it runs.

- **Inputs** each mix any number of sources: devices, single applications, and what applications play to the input
  itself, which can show as an output in their lists.
- **Physical buses** play to a device. **Virtual buses** can show as a microphone in other applications.
- Each input can have **noise removal** for voices, a **gate**, an **equalizer** (four bands, low cut and high cut) and a
  **compressor**, before its fader. Buses have all but the gate, and a **limiter** after their fader. Only noise removal adds
  a delay: 20 ms at 48 kHz, to that input.
- Inputs and buses can go down while chosen inputs are heard (**ducking**), such as music while somebody talks. An input
  does that in all buses or only in some.
- Inputs and buses can have an **insert**: the sound goes out to a device or a DAW, and what comes back goes on in the same
  strip. It comes after the compressor and before the plugins.
- Inputs and buses can have effect **plugins**: VST3, and Audio Units on the Mac. They come after the compressor and
  before the fader. One that crashes only leaves the sound without plugins for a moment.
- An input can be a **Sendspin** speaker, which Music Assistant and other servers play to in step with others, and a bus can
  be a Sendspin source, which they play elsewhere.
- Inputs go to any bus, and buses to any other bus, as long as nothing comes back to itself.

## Layout

| Crate | What it does |
|---|---|
| `crates/engine` | Mixing, gains, meters, and keeping devices with different clocks in step. No I/O. |
| `crates/io` | Devices, applications and virtual devices on both systems; `Session` opens them and reopens what fails. |
| `crates/mac-driver` | The virtual devices on macOS, an AudioServerPlugIn. Windows uses usbip-win2 instead. |
| `crates/plugin-host` | `busmix-plugins`, the program that runs the plugins and shows their windows. |
| `crates/plugin-link` | What the mixer and that program share: sound through shared memory, and messages. |
| `crates/asio` | The ASIO interface and a way to use its drivers, on Windows. `kit` has Steinberg's headers. |
| `crates/asio-driver` | `busmix_asio.dll`: Busmix as an ASIO device in DAWs. |
| `crates/daw-link` | What the mixer and that driver share: every channel in shared memory, at the engine's pace. |
| `crates/remote` | Remote control over WebSocket, for Bitfocus Companion and others. `PROTOCOL.md` describes it. |
| `crates/sendspin` | The Sendspin protocol: a device that servers find in the network, pair with, and play to or record. |
| `crates/cli` | `busmix`, which runs a mixer from a file. See `examples/`. |
| `crates/ui` | `busmix-ui`, the window, with GPUI. The design is `Busmix.figcraft`, pages "Version 2 - dynamic", "Mac app", "Effects", "Sound settings", "Plugins", "Route volumes", "Remote control", "Channels and ASIO", "Output matrix", "Insert", "Sendspin", "Open at login", "Device volume", "Ducking and noise removal", "Simpler strips", "Gate light" and "Noise removal on buses". `app` has what makes it a Mac app. |

The main output is the clock: its audio callback runs the engine. It's the chosen physical bus or, without a choice or
while that one isn't connected, the first with a connected device. Every other device is joined by a `link`,
which resamples very slightly faster or slower to keep a constant delay. Nothing on an audio thread locks, allocates or
waits.

Noise removal is RNNoise, a small neural network that knows voices, from the library `nnnoiseless`. It also takes music
away. Ducking hears its inputs after their effects and before their faders; one that's muted, or silent because of others'
solo, turns nothing down. In the file they are `noise` (`on`, `amount`) and `ducking` (`on`, `threshold`, `range`,
`attack`, `hold`, `release`, `listens_to` with the IDs of inputs, and for an input `acts_on` with those of buses, if it's
not all of them). Versions up to 0.10.1 can't read a file that has them, and 0.11.0 can't
read one with noise removal on a bus.

An insert (`insert` of an input or a bus in the file) goes through devices (`output` and `input`, with `outputs` and
`inputs` for the channels) or a DAW (`daw = true`). For a DAW on the Mac there are two virtual devices with the strip's
name, "... send" to record from and "... return" to play to; on Windows they are channels of Busmix's ASIO device. A DAW
that takes only one device needs both joined in Audio MIDI Setup. While the return's device is gone, or no program plays
to it, the strip plays its own sound, or nothing with `silent = true`. The strip is later by the way out and back, which
the panel can measure; others don't wait for it. It works on strips with 2 channels.

Sendspin devices (`from = "sendspin"` as a source, `sendspin = true` on a bus) are one for each strip, with its name. They're
found over mDNS (`_sendspin._tcp`), listen on TCP ports from 8928, and only do something for servers that were paired with
the code in the strip's panel. The secrets are in `sendspin.toml`, next to the setup but not part of it; they go when the
strip stops being a device. Sound is stereo at 48 kHz without compression. What a server plays is timed so that the main
output plays it when it should: that counts the mixer's own buffers and what the device says about its delay, but not the
delay of plugins and inserts, for which the server can set one. Buses on other devices are off by their difference.

A strip with plugins hands each block to `busmix-plugins` and takes the result with the next one, so its sound comes one
block later, plus what the plugins add. What isn't ready in time is heard without plugins. If the program ends or a
plugin hangs, the mixer starts it again with the last settings; after three times within ten minutes, that plugin stays
off until someone tries again.

## Using it

    cargo build --release
    ./target/release/busmix-ui
    ./target/release/busmix devices
    ./target/release/busmix run examples/call.toml

The window keeps its setup in `~/Library/Application Support/Busmix` or `%APPDATA%\Busmix`. Only one mixer can run at a
time. `busmix run` also reads files from before buses had names.

The button at the bottom of the window sets the buffer and the sample rate (`[sound]` in the file: `rate = 48000`,
`buffer = 480`). The buffer is in samples of that rate; a device that can't have it takes the nearest size it can. The
virtual devices change their rate too, and real devices keep theirs and are converted.

A device can have a buffer of its own, chosen in the same place (`[sound.devices]` in the file, with the devices' IDs:
`"BuiltInSpeakerDevice" = 64`). An ASIO device has one for its inputs and outputs. The mixer works in the blocks of the
main output, so that one's size counts for the delay of everything. Versions up to 0.10.1 can't read such a file.

The other button there chooses the main output (`main = "<ID of a physical bus>"` in `[sound]`). It has the least delay,
and so have the inputs of the same device if that runs at the mixer's rate. A chosen one that returns becomes the main
output again, which stops the sound for a moment.

A strip's bus buttons are also small faders: drag one sideways to make that route quieter (`levels` in the file, in dB
by bus ID). They go up to 0 dB; the strip's fader is for all its routes together.

A physical bus's fader can also be its device's volume ("Fader sets the device's volume" in the bus's menu,
`device_volume = true` in the file). Then 0 dB is the device's 100 %, what's above that is done by the mixer, and the
system's volume and mute move the fader as well. When it's first asked, the device is turned down by 3 dB for a moment, as
some, like NDI's on the Mac, only claim to have a volume. ASIO devices have none.

Controllers such as Bitfocus Companion can connect over WebSocket once Remote is turned on at the bottom of the window, or
with `busmix run --remote`; `crates/remote/PROTOCOL.md` says what they send and get. Who may connect is in `remote.toml`,
next to the setup: only this computer at first, and others with the password that's in it.

Applications know a virtual device by the ID in the setup, so it can get another name while they use it.

Plugins are looked for in the usual VST3 folders, and in `BUSMIX_VST3` if that's set. Each one is first tried in a
program of its own; `plugins.toml`, next to the setup, remembers how that went until the plugin changes.
`busmix-plugins` has to be next to the program that uses it. Not supported: VST2, instruments, side chains, plugins
that aren't stereo, and Intel plugins on Apple silicon.

`crates/ui/app/build.sh` makes `target/Busmix.app`. Sign it with a certificate (`SIGN=`), or macOS asks for the permissions again after
each build.

The mixer has an icon in the Mac's menu bar or Windows' tray. "Open at login" at the bottom of the window also sets
whether it then shows its window, and whether the close button hides it or quits; `window.toml`, next to the setup, remembers that. `--background` starts
it without a window.

**macOS** (14.2 or later) asks for permission to record the microphone and other applications; until then they're
silent. For the virtual devices, install the driver; this stops all sound for a second or two. The mixer then adds and
renames devices by itself, and they stay when it ends:

    crates/mac-driver/build.sh && sudo crates/mac-driver/install.sh
    sudo crates/mac-driver/install.sh remove

**Windows** (10 2004 or later, x64) needs [usbip-win2](https://github.com/vadimgrn/usbip-win2) for virtual devices.
Windows adds "(Busmix)" to the devices' names, and they go when the mixer ends.

Windows can't mute an application that is being recorded. So one that's a source plays to the virtual output of its input
instead: the mixer chooses that for it, as Windows' volume mixer would. An input that doesn't show as an output gets one
for its applications, which Windows lists too. As Windows mixes what they play, it also sets how loud each one is, and
can't make it louder than it is: their faders end at 0 dB. An application returns to its earlier output when it's removed
or the mixer ends. One that looks for its output only when it starts has to be started again, and one with an output
chosen in its own settings stays there. Microsoft doesn't document how to do this: where it doesn't work, with "Also play
directly", and in a second input, the application is recorded, and heard wherever it plays too.

Windows makes a new output the default one. `default` in a configuration still means the last real one.

**ASIO** (Windows): devices with an ASIO driver are in the lists too, one at a time. Each driver is first tried by
`busmix-plugins`, a program of its own; one that crashes there isn't used until Busmix is started again. If the main
output is an ASIO device at the mixer's rate, its inputs are in the same block as its outputs, without any delay between.

In DAWs, Busmix is an ASIO device itself (64 bits), with the channels of all inputs that have the source "Output in DAWs"
and of all buses that show as a microphone in DAWs. Several can use it at once. What they play is in the mixer two
of their buffers later, or a little more if theirs are smaller than the mixer's. Install it as administrator, from a folder where it can stay:

    regsvr32 busmix_asio.dll

## Building for Windows on a Mac

`./build-windows.sh` uses the Windows SDK that cargo-xwin caches, and `lld-link`. The window (`build --release -p
busmix-ui -p busmix-plugin-host`) also needs shaders compiled once on Windows, by `tools/compile-shaders.ps1`, in `target/win/shaders`.

## Packages

    SIGN="Developer ID Application: ..." SIGN_PACKAGE="Developer ID Installer: ..." NOTARY=<profile> packages/package-mac.sh
    SIGN_HOST=<ssh name of a Windows computer> packages/package-windows.sh
    packages/package-source.sh

They end up in `target/packages`. The Mac's has the app and the driver for Apple and Intel Macs; another one removes both.
Windows' has the window, the command line, the ASIO driver, and the official installer of usbip-win2 for computers that
don't have it. Busmix uses its low-latency mode: the usual one of 0.9.8.1 can crash Windows
([#209](https://github.com/vadimgrn/usbip-win2/issues/209)). Removing Busmix leaves setups and usbip-win2. Whoever gets a
package has a right to the source archive.

## Tests

    cargo build --release && cargo test --release                    everything quick; the plugin tests need the build
    cargo test --release -p busmix-io --test plugins -- --ignored real_plugins      all plugins of this computer
    cargo test --release -p busmix-io --test plugins -- --ignored long_run          silent, with BUSMIX_ONLY="LoudMax"
    cargo test --release -p busmix-engine -- --ignored               24 simulated hours for 8 pairs of devices (2 minutes)
    cargo test --release -p busmix-io --test session -- --ignored    unplugging, on the Mac's real output (silent)
    BUSMIX_BUNDLE=$PWD/target/Busmix.driver cargo test -p busmix-mac-driver    the built driver, without installing it
    cargo test -p busmix-ui                                          the window, with a simulated mouse
    cargo test --release -p busmix-io --test virtual_devices -- --ignored      renaming devices in use. Replaces yours
    tools/test-asio.ps1 exact|matrix|odd|bad|restart                 ASIO both ways on Windows, without a device; see there
    tools/test-wide.ps1 [-Channels 8] [-Seconds 600]                 strips with 8 channels on Windows, for 10 minutes
    tools/test-wide.sh [8] [600]                                     the same on the Mac. Replaces yours
    tools/test-mac.sh 60, tools/test-windows.ps1 -Seconds 60         the whole path, sample by sample. Replaces yours

## Not done yet

changing the order of strips, plugins on strips with more than two channels, VBAN. A release for
Windows needs its own USB product ID: the current one is for private tests.

## Licence

Copyright (C) 2026 Matteo Piccina. Busmix is free software under the [GNU General Public License, version 3](LICENSE), without any
warranty. `tools/licences.py` writes the licences of the libraries in it, and stops at one that may not fit. The Companion
module is a program of its own, under the MIT licence.

`crates/asio/kit` is from Steinberg's ASIO SDK, used under the same licence. ASIO is a registered trademark of Steinberg
Media Technologies GmbH.

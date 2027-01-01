<img src="crates/ui/app/icon.png" width="96" alt="">

# Busmix

A virtual audio mixer for macOS and Windows. Mix microphones, instruments, single applications and network audio, and send
the result to speakers, recordings and calls, each with its own mix.

![The window: inputs on the left, with buttons for the buses they go to, and physical and virtual buses on the right](docs/window.png)

## What it does

- **Inputs** each mix any number of sources: devices, single applications, and what applications play to the input itself,
  which can show as an output in their lists.
- **Physical buses** play to a device. **Virtual buses** can show as a microphone in other applications.
- **As many as you need.** Inputs and buses are added, renamed and removed while it runs. Inputs go to any bus, each at its
  own level, and buses to other buses.
- **Effects** on each input: noise removal for voices, a gate, an equalizer and a compressor. Buses have all but the gate, and
  a limiter.
- **Ducking**: music goes down while somebody talks, in all buses or only in some.
- **Meters** with the highest peak, the last seconds as a waveform on each strip, and an analyzer with its frequencies
  and a spectrogram.
- **Loudness** in LUFS as EBU R 128 measures it, with true peaks and a target.
- **Delay** for each bus and each of its channels, in milliseconds or metres, for speakers further away and for video.
- **Plugins**: VST3, and Audio Units on the Mac. They run in a program of their own, so one that crashes doesn't take the
  mixer with it.
- **Scenes** set levels, routes and effects with one click, and levels can fade.
- **Keys and MIDI**: push to talk, mute, levels and scenes from any application, or from a MIDI controller with lights and motor
  faders.
- **Undo** for everything done in the window, and **presets** for effects.
- **Recorders**: buses that are recorded as WAV, FLAC, Opus or MP3, with up to eight channels.
- **Inserts** through outboard gear or a DAW.
- **Up to eight channels** for each input and bus, with a matrix for what goes where.
- **Upmix and downmix** between stereo, 5.1 and 7.1: voices in the centre and the room behind, and back without cancelling.
- **Several devices at once**, each with its own clock and buffer, kept in step.
- **ASIO** on Windows: Busmix uses ASIO devices, and is one in DAWs.
- **[Sendspin](https://www.sendspin-audio.com)**: an input can be a speaker for Music Assistant and other servers, and a bus
  a source for them.
- **[VBAN](https://vb-audio.com/Voicemeeter/vban.htm)**: inputs play streams from Voicemeeter and other programs on the
  network, and buses are sent to them.
- **Remote control** over WebSocket, for Bitfocus Companion and others: see [the protocol](crates/remote/PROTOCOL.md).

![The effects of an input: noise removal, gate, equalizer, compressor and ducking](docs/effects.png)

## Installing

The installers are on the [releases page](../../releases).

**macOS** 14.2 or later, Apple silicon or Intel: open `Busmix-<version>.pkg`. It installs the app and the driver for the
virtual devices, which stops all sound for a second or two. macOS then asks for permission to record the microphone and other
applications; until you allow it, they're silent. `Busmix-<version>-uninstall.pkg` removes both.

**Windows** 10 2004 or later, 64 bits: open `Busmix-<version>-setup.exe`. For the virtual devices it also installs
[usbip-win2](https://github.com/vadimgrn/usbip-win2), if you don't have it. To remove Busmix, use Windows' settings; your
setups and usbip-win2 stay.

macOS and Windows warn about installers that aren't signed. The notes of each release say whether that's the case.

## First steps

1. Add an input and choose its source, such as your microphone.
2. Add a physical bus and choose the device to hear it on.
3. Press the bus's button on the input. Drag that button sideways to make only this route quieter.
4. For a call, add a virtual bus that shows as a microphone, and choose it in the call's settings.

"Options" on a strip opens a window with its effects, insert, plugins, matrix, analyzer and loudness, and a bus's delay.
[How Busmix works](docs/guide.md) has the details, such as buffers and delay, and what's different on Windows.

There's also a command line, which runs a mixer from a file; [`examples`](examples) has two. Only one mixer can run at a time.

    busmix devices
    busmix run examples/call.toml

## Building

With [Rust](https://rustup.rs), and Xcode or Visual Studio's C++ tools:

    cargo build --release --workspace
    ./target/release/busmix-ui

[Working on Busmix](docs/development.md) has the layout of the code, the tests, and how packages and releases are made.

## Not there yet

- Changing the order of strips
- Plugins on strips with more than two channels
- A USB product ID of its own for the virtual devices on Windows, which still use one meant for tests

## Licence

Copyright (C) 2026 Matteo Piccina. Busmix is free software under the [GNU General Public License, version 3](LICENSE), without
any warranty. Each release comes with its source, including that of the libraries, whose licences are installed with Busmix.

`crates/asio/kit` is from Steinberg's ASIO SDK, used under the same licence. ASIO is a registered trademark of Steinberg
Media Technologies GmbH.

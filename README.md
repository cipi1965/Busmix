# Busmix (working name)

A virtual audio mixer for macOS and Windows. Inputs and buses are added, renamed and removed while it runs.

- **Inputs** each mix any number of sources: devices, single applications, and what applications play to the input
  itself, which can show as an output in their lists.
- **Physical buses** play to a device. **Virtual buses** can show as a microphone in other applications.
- Each input can have a **gate**, an **equalizer** (low cut and three bands) and a **compressor**, before its fader. For now
  they're only set in the setup file: `[input.gate]`, `[input.equalizer]`, `[input.compressor]`, each with `on = true`.
- Inputs go to any bus, and buses to any other bus, as long as nothing comes back to itself.

## Layout

| Crate | What it does |
|---|---|
| `crates/engine` | Mixing, gains, meters, and keeping devices with different clocks in step. No I/O. |
| `crates/io` | Devices, applications and virtual devices on both systems; `Session` opens them and reopens what fails. |
| `crates/mac-driver` | The virtual devices on macOS, an AudioServerPlugIn. Windows uses usbip-win2 instead. |
| `crates/cli` | `busmix`, which runs a mixer from a file. See `examples/`. |
| `crates/ui` | `busmix-ui`, the window, with GPUI. The design is `Busmix.figcraft`, pages "Version 2 - dynamic", "Mac app", "Effects" and "Sound settings". `app` has what makes it a Mac app. |

The first physical bus with a connected device is the clock: its audio callback runs the engine. Every other device is joined by a `link`,
which resamples very slightly faster or slower to keep a constant delay. Nothing on an audio thread locks, allocates or
waits.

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

Applications know a virtual device by the ID in the setup, so it can get another name while they use it.

`crates/ui/app/build.sh` makes `target/Busmix.app`. On the Mac the mixer goes on in the menu bar when its window is
closed; `--background` starts it there. Sign it with a certificate (`SIGN=`), or macOS asks for the permissions again after
each build.

**macOS** (14.2 or later) asks for permission to record the microphone and other applications; until then they're
silent. For the virtual devices, install the driver; this stops all sound for a second or two. The mixer then adds and
renames devices by itself, and they stay when it ends:

    crates/mac-driver/build.sh && sudo crates/mac-driver/install.sh
    sudo crates/mac-driver/install.sh remove

**Windows** (10 2004 or later, x64) needs [usbip-win2](https://github.com/vadimgrn/usbip-win2) for virtual devices.
Windows can't mute an application that is being recorded: to hear it only through the mixer, let it play to an input that shows as
an output. Windows adds "(Busmix)" to the devices' names, and they go when the mixer ends.

Windows makes a new output the default one. `default` in a configuration still means the last real one.

## Building for Windows on a Mac

`./build-windows.sh` uses the Windows SDK that cargo-xwin caches, and `lld-link`. The window (`build --release -p
busmix-ui`) also needs shaders compiled once on Windows, by `tools/compile-shaders.ps1`, in `target/win/shaders`.

## Tests

    cargo test --release                                             everything quick
    cargo test --release -p busmix-engine -- --ignored               24 simulated hours for 8 pairs of devices (2 minutes)
    cargo test --release -p busmix-io -- --ignored                   unplugging, on the Mac's real output (silent)
    BUSMIX_BUNDLE=$PWD/target/Busmix.driver cargo test -p busmix-mac-driver    the built driver, without installing it
    cargo test -p busmix-ui                                          the window, with a simulated mouse
    cargo test --release -p busmix-io --test virtual_devices -- --ignored      renaming devices in use. Replaces yours
    tools/test-mac.sh 60, tools/test-windows.ps1 -Seconds 60         the whole path, sample by sample. Replaces yours

## Not done yet

more than two channels, changing the order of strips, tray icon on Windows, ASIO, VBAN, installers. A release for
Windows needs its own USB product ID: the current one is for private tests.

# Busmix (working name)

A virtual audio mixer for macOS and Windows: 8 inputs, 8 outputs, any input to any output.

- **Inputs:** audio devices, single applications, virtual outputs (`Busmix In 1` to `3`), test tones
- **Outputs:** audio devices on buses A1 to A5, virtual microphones on B1 to B3

## Layout

| Crate | What it does |
|---|---|
| `crates/engine` | Mixing, gains, meters, and keeping devices with different clocks in step. No I/O. |
| `crates/io` | Devices, applications and virtual devices on both systems; `Session` opens them and reopens what fails. |
| `crates/mac-driver` | The virtual devices on macOS, an AudioServerPlugIn. Windows uses usbip-win2 instead. |
| `crates/cli` | `busmix`, which runs a mixer from a file. See `examples/`. |
| `crates/ui` | `busmix-ui`, a prototype of the window, with GPUI. |

The first connected output is the clock: its audio callback runs the engine. Every other device is joined by a `link`,
which resamples very slightly faster or slower to keep a constant delay. Nothing on an audio thread locks, allocates or
waits.

## Using it

    cargo build --release
    ./target/release/busmix devices
    ./target/release/busmix run examples/call.toml

**macOS** (14.2 or later) asks for permission to record the microphone and other applications; until then they're
silent. For the virtual devices, install the driver; this stops all sound for a second or two:

    crates/mac-driver/build.sh && sudo crates/mac-driver/install.sh
    sudo crates/mac-driver/install.sh remove

**Windows** (10 2004 or later, x64) needs [usbip-win2](https://github.com/vadimgrn/usbip-win2) for virtual devices.
Windows can't mute an application that is being recorded: to hear it only through the mixer, let it play to `Busmix In`.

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
    tools/test-windows.ps1 -Seconds 600                              on Windows: the whole path, sample by sample

## Not done yet

EQ, compressor, gate, more than two channels, choosing devices in the window, tray icon, ASIO, VBAN, installers. A
release for Windows needs its own USB product ID: the current one is for private tests.

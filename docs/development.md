# Working on Busmix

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
| `crates/recorder` | Writing WAV, FLAC, Opus and MP3 files while the sound is playing. |
| `crates/remote` | Remote control over WebSocket, for Bitfocus Companion and others. [PROTOCOL.md](../crates/remote/PROTOCOL.md) describes it. |
| `crates/sendspin` | The Sendspin protocol: a device that servers find in the network, pair with, and play to or record. |
| `crates/vban` | The VBAN protocol: receiving streams, playing them in step with whoever sends them, and sending. |
| `crates/cli` | `busmix`, which runs a mixer from a file. See `examples/`. |
| `crates/ui` | `busmix-ui`, the window, with GPUI. `app` has what makes it a Mac app. |

## Building

    cargo build --release --workspace
    ./target/release/busmix-ui

Opus and LAME are in C, so this needs a C compiler and CMake.

A plain `cargo build` leaves the window out. `busmix-plugins` has to be next to the program that uses it.

`crates/ui/app/build.sh` makes `target/Busmix.app`. Sign it with a certificate (`SIGN=`), or macOS asks for the
permissions again after each build. The virtual devices on the Mac need the driver, which stops all sound for a second or two:

    crates/mac-driver/build.sh && sudo crates/mac-driver/install.sh
    sudo crates/mac-driver/install.sh remove

On Windows they need [usbip-win2](https://github.com/vadimgrn/usbip-win2).

### For Windows on a Mac

`./build-windows.sh` uses the Windows SDK that cargo-xwin caches, `lld-link`, and LLVM's `clang-cl`, all from Homebrew (`llvm`, `lld`, `cmake`). The window (`build --release -p
busmix-ui -p busmix-plugin-host`) also needs shaders compiled once on Windows, by `tools/compile-shaders.ps1`, in `target/win/shaders`.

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

`.github/workflows/ci.yml` runs the quick ones on macOS and Windows for each push to `main` and each pull request, with
`cargo fmt --check`, Clippy without any warnings, and `tools/licences.py`. The ignored ones need real devices, so run those
that a change is about yourself.

## Packages

    SIGN="Developer ID Application: ..." SIGN_PACKAGE="Developer ID Installer: ..." NOTARY=<profile> packages/package-mac.sh
    SIGN_HOST=<ssh name of a Windows computer> SIGN_SETTINGS=<file there> packages/package-windows.sh
    packages/package-source.sh

They end up in `target/packages`, unsigned without these settings. The Mac's has the app and the driver for Apple and
Intel Macs; another one removes both. Windows' has the window, the command line, the ASIO driver, and the official installer of usbip-win2 for computers that
don't have it. Busmix uses its low-latency mode: the usual one of 0.9.8.1 can crash Windows
([#209](https://github.com/vadimgrn/usbip-win2/issues/209)). Removing Busmix leaves setups and usbip-win2. Whoever gets a
package has a right to the source archive.

## Releases

1. Change the version in `Cargo.toml` and, twice, in `crates/ui/app/Info.plist`, run `cargo update --workspace`, and commit that.
2. Tag it and push the tag: `git tag v1.2.3 && git push origin v1.2.3`.

`.github/workflows/release.yml` then runs the tests, builds all packages and publishes them as a release, with checksums. It
stops if the tag and the version differ. Started by hand from the Actions page, it builds the packages without publishing
them.

These secrets of the repository sign the packages. Without them the release still works, but macOS blocks the packages until
someone allows them, and Windows warns about the installer.

| Secret | What it is |
|---|---|
| `MAC_CERTIFICATES` | A .p12 file, as base64, with the certificates "Developer ID Application" and "Developer ID Installer" and their keys |
| `MAC_CERTIFICATES_PASSWORD` | The password of that file |
| `NOTARY_KEY` | The text of an App Store Connect API key (.p8), with which Apple checks the packages |
| `NOTARY_KEY_ID`, `NOTARY_ISSUER` | The IDs of that key and of its issuer |
| `SPARKLE_KEY` | The private key for updates |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | An application in Microsoft Entra that may sign with Azure Artifact Signing |
| `WIN_SIGN_ENDPOINT`, `WIN_SIGN_ACCOUNT`, `WIN_SIGN_PROFILE` | Where it signs: `https://<region>.codesigning.azure.net`, the account and the certificate profile |

### Updates

[Sparkle](https://sparkle-project.org) is in the Mac app's bundle, and [WinSparkle](https://winsparkle.org) next to the
program on Windows; `tools/sparkle.sh` and `tools/winsparkle.sh` get them for the packages. A program without them has no
updates, nor has a Mac app with an ad hoc signature. Busmix reads `appcast.xml` or `appcast-windows.xml` of the latest
release, which `packages/appcast.sh` makes. Their text is the subjects of the commits since the version before.

On Windows, Busmix looks for updates itself, as WinSparkle would open a window with what it finds. The installer then runs
with `/UPDATE`: it waits for Busmix to end, asks nothing, and opens it again.

To try an update, another list can be set, for example of `python3 -m http.server`: on the Mac with
`defaults write dev.busmix.app SUFeedURL <address>`, on Windows as the value `List` in `HKCU\Software\Busmix\Updates`.
`FROM=<address> packages/appcast.sh` makes one for it.

The packages, and the list for the Mac, have to be signed with the key to `SUPublicEDKey` in `Info.plist`. If that key is lost,
nobody's Busmix takes an update any more, and everyone has to install the next version by hand. It was made with
`target/sparkle/bin/generate_keys --account busmix`, is in that Mac's keychain, and `-x <file>` writes it to a file for a backup.

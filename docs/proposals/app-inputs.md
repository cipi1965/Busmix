# Choosing what an application records

Status: analysis, nothing is built. Checked against 0.16.0.

## The request

Busmix can take what an application plays. This is the other way round: choose an application, and have it record one of
Busmix's buses instead of the microphone, without changing anything in the application.

## In short

- **No system lets one program write into another's recording.** What can be changed is which device an application
  gets, or what a virtual device gives to each application.
- **Windows: feasible with what's there.** Windows can keep a default input for each application, and Busmix already uses
  the same interface for outputs.
- **macOS: possible, but a larger step.** There's no such setting. Busmix's driver would have to give each application
  different sound, behind a microphone that's the default for the whole Mac.
- **Both only reach applications that use the default input.** One with a microphone chosen in its own settings keeps it.
- **Proposal:** Windows first. For the Mac, a small experiment before any decision.

## What there is today

A virtual bus can show as a microphone in other applications, and the user chooses it in each one. That works everywhere
an application lets the user choose, and stays the answer where the rest of this page doesn't work. The request is about
saving that step, and about applications without such a setting.

## Windows

Windows' settings have an input and an output for each application, and those come before the default device
([Microsoft][ms]). Microsoft doesn't document how to set them from a program. EarTrumpet's wrapper for it takes the direction,
and has the device path for recording too ([source][ear]). SoundVolumeView offers the same for "render/capture" devices
([manual][nir]).

`crates/io/src/windows/route.rs` already does this for outputs: it finds an application's processes, moves new ones,
remembers what was chosen before, and puts that back. For inputs it needs:

- `eCapture` in place of `eRender` in `Policy::get` and `Policy::set`, and the path's ending for recording devices,
  `{2eef81be-33fa-4800-9670-1cd474972c3f}`
- The bus's virtual microphone as the target. It must exist for as long as an application is sent to it, as the hidden
  outputs do now
- Inputs and outputs kept apart in the `moved-apps` file, so that each goes back by itself, and old files still read
- A list of applications that record: `apps::sessions` only looks at `eRender`
- A decision about the role for calls. For outputs Busmix leaves `eCommunications` alone, but call applications are the
  main use here, so it probably has to be set as well

What won't work: applications with a device chosen in their settings, those that use ASIO or open a device by its ID, and some that
only look for their input when they start. Busmix can notice this: if a process records, but not from our device, say so.

## macOS

Core Audio's process taps, which Busmix uses to capture applications, take what a process *sends out*. The process object
says whether a process is recording and with which devices, but these can only be read. The default input is one setting
for the whole Mac.

| Way | Works | Verdict |
|---|---|---|
| Load code into the application | Only where its signature and the system's protection allow it | No: fragile, and what malware does |
| Change the default input while the application starts | Sometimes; every other application is changed too | No |
| A microphone that gives each application something else | For all that use the default input, if the experiment succeeds | The only candidate |

### A microphone that differs by application

Core Audio tells a driver about each client of a device: `AudioServerPlugInClientInfo` has the process ID and the bundle
ID, and each `DoIOOperation` has the client's ID. Background Music's driver keeps track of its clients like this
([source][bgm]). Our driver gets both calls but ignores who it is (`client` and `do_io_operation` in `crates/mac-driver/src/abi.rs`).

So there could be one device, "Busmix Microphone", as the Mac's default input. Applications with a choice hear their bus,
all others the real microphone. That brings:

1. **Busmix is in the way of every recording.** The real microphone has to pass through it. If Busmix crashes, all
   applications using the default input record silence until it's back or the default is changed. Quitting must put the old
   default back.
2. **Delay** for applications that weren't chosen, too. To be measured.
3. **Bluetooth.** Headphones switch to their call mode while their microphone is open, so the real one may be open only
   while an application records that isn't routed.
4. **Who is recording?** Browsers and system services may record from a helper process with another bundle ID. Then one
   choice could miss an application, or cover several.
5. **A new driver version**, which has to be installed and stops all sound for a second or two.
6. **An open question:** a developer reports that the client's ID and process arrive empty on macOS Sequoia
   ([forum][forum]). Nothing official confirms it, and without them this way is dead.

## Privacy

Nothing here gets around a permission: the application still needs its own to record. The window should always show which
applications are being sent a bus, and removing one or quitting has to give back what was there before. People in a call
can't tell that they hear a bus, which is already true of a virtual microphone.

## How it could look

To be designed before any code. One idea is "Applications that record this" in the options of a virtual bus, with a list
like the one for sources. It fits Busmix better than a separate page, as the bus is what the application hears. Applications
that didn't follow would be marked, with the advice to choose the bus in their own settings.

## Steps

1. **Windows experiment:** set the input of a few applications by hand, in Windows' settings and with a small test program.
   Include a browser, a call application and a recorder; note who follows at once, after a restart, or never.
2. **Windows feature**, if most follow: design, then `route.rs`, the setup file, the window and the guide.
3. **Mac experiment:** a driver that only logs its clients, on the macOS versions Busmix supports. Is there a process ID and a
   bundle ID, and does each client get its own read? It replaces the installed driver, so not on a computer in use.
4. **Decide about the Mac** with that result. If it fails or the risk in point 1 is too high, Busmix could still list who is
   recording and say where to choose the bus.

## To decide

- Is it fine for this to be on Windows only at first?
- On the Mac, is it acceptable that every recording passes through Busmix?
- Should it also cover the role for calls on Windows, or only if the user asks for it?

## What was checked

Read: Busmix's code, the headers of the macOS SDK, and the pages linked here. Nothing was run. Point 4 about the Mac and
which applications follow on Windows are expectations, which the experiments have to confirm.

[ms]: https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/default-audio-endpoint-selection
[ear]: https://github.com/File-New-Project/EarTrumpet/blob/master/EarTrumpet/DataModel/WindowsAudio/Internal/AudioPolicyConfigService.cs
[nir]: https://www.nirsoft.net/utils/sound_volume_view.html
[bgm]: https://github.com/kyleneideck/BackgroundMusic/blob/master/BGMDriver/BGMDriver/DeviceClients/BGM_Clients.h
[forum]: https://developer.apple.com/forums/thread/756813

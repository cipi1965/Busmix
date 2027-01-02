//! Core Audio devices, and applications through process taps (macOS 14.2 and later).

use crate::stream::{Activity, Backend, InputFn, OutputFn, Shape, Stream, scratch};
use crate::volume::{NONE, Turns, Volume};
use crate::{App, Cable, Device, Result, Sound};
use busmix_engine::{Frame, MAX_BLOCK, now_ns};
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::*;
use objc2_foundation::{NSArray, NSNumber, NSString};
use std::ffi::{CStr, c_void};
use std::ptr::{NonNull, null};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

#[path = "mac/hear.rs"]
mod hear;
pub use hear::{HEARS, PASSES, Router, listeners, recorders, usual_microphone};

const SYSTEM: AudioObjectID = kAudioObjectSystemObject as u32;
const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
const INPUT: u32 = kAudioObjectPropertyScopeInput;
const OUTPUT: u32 = kAudioObjectPropertyScopeOutput;

fn check(status: i32, what: &str) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let code = status.to_be_bytes();
    let code = match std::str::from_utf8(&code) {
        Ok(text) if code.iter().all(u8::is_ascii_graphic) => format!("'{text}'"),
        _ => status.to_string(),
    };
    Err(format!("{what} failed: error {code}"))
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

/// A property's value as words, so that any structure in it is aligned; and its size in bytes.
fn raw(object: AudioObjectID, selector: u32, scope: u32) -> Option<(Vec<u64>, usize)> {
    let a = address(selector, scope);
    let mut size = 0u32;
    unsafe {
        if AudioObjectGetPropertyDataSize(object, NonNull::from(&a), 0, null(), NonNull::from(&mut size)) != 0 {
            return None;
        }
        let mut data = vec![0u64; (size as usize).div_ceil(8) + 1];
        let out = NonNull::new_unchecked(data.as_mut_ptr().cast());
        let status = AudioObjectGetPropertyData(object, NonNull::from(&a), 0, null(), NonNull::from(&mut size), out);
        (status == 0).then_some((data, size as usize))
    }
}

/// `T` must be plain data.
fn list<T: Copy>(object: AudioObjectID, selector: u32, scope: u32) -> Vec<T> {
    let Some((data, size)) = raw(object, selector, scope) else { return vec![] };
    unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<T>(), size / size_of::<T>()) }.to_vec()
}
fn get<T: Copy>(object: AudioObjectID, selector: u32, scope: u32) -> Option<T> {
    list(object, selector, scope).first().copied()
}
fn text(object: AudioObjectID, selector: u32) -> Option<String> {
    let raw: *mut CFString = get(object, selector, GLOBAL)?;
    Some(unsafe { CFRetained::from_raw(NonNull::new(raw)?) }.to_string())
}
fn set<T>(object: AudioObjectID, selector: u32, scope: u32, value: &T, size: usize) -> i32 {
    let a = address(selector, scope);
    unsafe {
        AudioObjectSetPropertyData(object, NonNull::from(&a), 0, null(), size as u32, NonNull::from(value).cast())
    }
}

fn channels(device: AudioObjectID, scope: u32) -> u32 {
    list::<AudioObjectID>(device, kAudioDevicePropertyStreams, scope)
        .into_iter()
        .filter_map(|s| get::<AudioStreamBasicDescription>(s, kAudioStreamPropertyVirtualFormat, GLOBAL))
        .map(|f| f.mChannelsPerFrame)
        .sum()
}

fn stereo(device: AudioObjectID, scope: u32) -> [usize; 2] {
    get::<[u32; 2]>(device, kAudioDevicePropertyPreferredChannelsForStereo, scope)
        .map_or([0, 1], |s| s.map(|c| c.saturating_sub(1) as usize))
}

/// Only Windows has ASIO devices.
pub fn try_device(_id: &str) {}
pub fn try_devices() {}
/// Whether the inputs of a device can be opened again while they're open.
pub fn opens_twice(_id: &str) -> bool {
    true
}
pub fn show_panel(_id: &str) -> Result<()> {
    Err("the device has no such window".into())
}
/// Music programs on a Mac use the virtual devices, like all others.
pub fn daw_memory() -> Result<busmix_daw_link::Memory> {
    Err("only on Windows: DAWs on a Mac use the outputs and microphones in other apps".into())
}

pub fn devices() -> Result<Vec<Device>> {
    let default = |selector| get::<AudioObjectID>(SYSTEM, selector, GLOBAL).unwrap_or(0);
    let input = default(kAudioHardwarePropertyDefaultInputDevice);
    let output = default(kAudioHardwarePropertyDefaultOutputDevice);
    let all = list::<AudioObjectID>(SYSTEM, kAudioHardwarePropertyDevices, GLOBAL);
    Ok(all
        .into_iter()
        // a device can vanish while it's being read
        .filter_map(|id| {
            let uid = text(id, kAudioDevicePropertyDeviceUID)?;
            Some(Device {
                own: uid.starts_with("busmix:"),
                id: uid,
                name: text(id, kAudioObjectPropertyName)?,
                inputs: channels(id, INPUT),
                outputs: channels(id, OUTPUT),
                stereo_inputs: stereo(id, INPUT),
                stereo_outputs: stereo(id, OUTPUT),
                rate: get::<f64>(id, kAudioDevicePropertyNominalSampleRate, GLOBAL)? as u32,
                default_input: id == input,
                default_output: id == output,
                built_in: get(id, kAudioDevicePropertyTransportType, GLOBAL) == Some(kAudioDeviceTransportTypeBuiltIn),
                problem: None,
            })
        })
        .collect())
}

/// Also finds hidden devices, such as the mixer's side of our own.
fn find(uid: &str) -> Option<AudioObjectID> {
    translate(kAudioHardwarePropertyTranslateUIDToDevice, &CFString::from_str(uid))
}

/// The volume of a device
pub struct Dial {
    device: AudioObjectID,
    /// Those that have a volume: the device's own, or each channel's
    volumes: Vec<u32>,
    mutes: Vec<u32>,
    range: [f32; 2],
}

/// A property of the whole device, or of a channel of its outputs
fn part_address(selector: u32, element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: OUTPUT, mElement: element }
}

impl Dial {
    pub fn open(uid: &str) -> Result<Self> {
        let device = find(uid).ok_or("Not open")?;
        let has = |selector: u32, element: u32| {
            let (a, mut settable) = (part_address(selector, element), 0);
            // SAFETY: the address and the answer are ours
            let status =
                unsafe { AudioObjectIsPropertySettable(device, NonNull::from(&a), NonNull::from(&mut settable)) };
            status == 0 && settable != 0
        };
        let channels = channels(device, OUTPUT);
        let those = |selector: u32| -> Vec<u32> {
            if has(selector, 0) { vec![0] } else { (1..=channels).filter(|c| has(selector, *c)).collect() }
        };
        let volumes = those(kAudioDevicePropertyVolumeDecibels);
        let mut dial = Self { device, volumes, mutes: those(kAudioDevicePropertyMute), range: [0.0; 2] };
        let first = *dial.volumes.first().ok_or(NONE)?;
        let range: [f64; 2] = dial.get(kAudioDevicePropertyVolumeRangeDecibels, first).ok_or(NONE)?;
        dial.range = range.map(|db| db as f32);
        if dial.range[1] > dial.range[0] { Ok(dial) } else { Err(NONE.into()) }
    }

    /// `T` must be plain data.
    fn get<T: Copy + Default>(&self, selector: u32, element: u32) -> Option<T> {
        let (a, mut value, mut size) = (part_address(selector, element), T::default(), size_of::<T>() as u32);
        // SAFETY: the size is that of the value
        let status = unsafe {
            let to = NonNull::from(&mut value).cast();
            AudioObjectGetPropertyData(self.device, NonNull::from(&a), 0, null(), NonNull::from(&mut size), to)
        };
        (status == 0 && size as usize == size_of::<T>()).then_some(value)
    }
    fn put<T>(&self, selector: u32, element: u32, value: T) {
        let a = part_address(selector, element);
        // SAFETY: as above. If the device is gone, reading it says so.
        unsafe {
            let from = NonNull::from(&value).cast();
            AudioObjectSetPropertyData(self.device, NonNull::from(&a), 0, null(), size_of::<T>() as u32, from);
        }
    }
    /// The loudest of all channels
    fn loudest(&self, selector: u32) -> Option<f32> {
        self.volumes.iter().map(|e| self.get::<f32>(selector, *e)).try_fold(f32::NEG_INFINITY, |a, b| Some(a.max(b?)))
    }
}

impl Turns for Dial {
    fn floor(&self) -> f32 {
        self.range[0] - self.range[1]
    }
    fn read(&self) -> Option<Volume> {
        let db = self.loudest(kAudioDevicePropertyVolumeDecibels)?.max(self.range[0]) - self.range[1];
        let percent = self.loudest(kAudioDevicePropertyVolumeScalar).map_or(0, |v| (v * 100.0).round() as u32);
        let muted = self.mutes.iter().map(|e| self.get::<u32>(kAudioDevicePropertyMute, *e) == Some(1));
        Some(Volume { db, percent, muted: muted.reduce(|a, b| a && b) })
    }
    fn set(&self, db: f32) {
        let Some(now) = self.loudest(kAudioDevicePropertyVolumeDecibels) else { return };
        // the balance stays
        let by = (db + self.range[1]).clamp(self.range[0], self.range[1]) - now.max(self.range[0]);
        for e in &self.volumes {
            if let Some(one) = self.get::<f32>(kAudioDevicePropertyVolumeDecibels, *e) {
                let new = (one.max(self.range[0]) + by).clamp(self.range[0], self.range[1]);
                self.put(kAudioDevicePropertyVolumeDecibels, *e, new);
            }
        }
    }
    fn mute(&self, muted: bool) {
        self.mutes.iter().for_each(|e| self.put(kAudioDevicePropertyMute, *e, muted as u32));
    }
}

/// The object a property of the system finds by a text.
fn translate(selector: u32, text: &CFString) -> Option<AudioObjectID> {
    let a = address(selector, GLOBAL);
    let qualifier: *const CFString = text;
    let (mut id, mut size) = (0u32, 4u32);
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM,
            NonNull::from(&a),
            size_of_val(&qualifier) as u32,
            (&raw const qualifier).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut id).cast(),
        )
    };
    (status == 0 && id != kAudioObjectUnknown).then_some(id)
}

struct Process {
    object: AudioObjectID,
    bundle: String,
    playing: bool,
}

fn processes() -> Vec<Process> {
    list::<AudioObjectID>(SYSTEM, kAudioHardwarePropertyProcessObjectList, GLOBAL)
        .into_iter()
        .filter_map(|object| {
            let pid: i32 = get(object, kAudioProcessPropertyPID, GLOBAL)?;
            let bundle = text(object, kAudioProcessPropertyBundleID).filter(|b| !b.is_empty());
            let playing = get::<u32>(object, kAudioProcessPropertyIsRunningOutput, GLOBAL) == Some(1);
            // command-line programs have no bundle
            Some(Process { object, bundle: bundle.or_else(|| executable(pid))?, playing })
        })
        .collect()
}

fn executable(pid: i32) -> Option<String> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let path = std::str::from_utf8(path.get(..usize::try_from(len).ok()?)?).ok()?;
    path.rsplit('/').next().filter(|n| !n.is_empty()).map(str::to_owned)
}

/// Whether a process belongs to an application. Browsers play from helpers named after them.
fn belongs(bundle: &str, app: &str) -> bool {
    let (bundle, app) = (bundle.to_lowercase(), app.to_lowercase());
    bundle.strip_prefix(&app).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

fn running(app: &str) -> Option<Retained<NSRunningApplication>> {
    autoreleasepool(|_| {
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(app)).firstObject()
    })
}

/// The name people know an application by, even if it isn't running.
pub fn app_name(app: &str) -> String {
    let installed = || {
        let url = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(app))?;
        url.URLByDeletingPathExtension()?.lastPathComponent()
    };
    autoreleasepool(|_| {
        let name = running(app).and_then(|a| a.localizedName()).or_else(installed);
        // some start with an invisible direction mark
        name.map_or_else(|| app.to_owned(), |n| n.to_string().trim_matches('\u{200e}').to_owned())
    })
}

pub fn apps() -> Result<Vec<App>> {
    let mut apps: Vec<App> = vec![];
    for p in processes() {
        let id = p.bundle.split(".helper").next().unwrap_or(&p.bundle).to_owned();
        match apps.iter_mut().find(|a| a.id == id) {
            Some(app) => app.playing |= p.playing,
            None => {
                let regular =
                    running(&id).is_some_and(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular);
                apps.push(App { name: app_name(&id), id, playing: p.playing, regular });
            }
        }
    }
    apps.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.id.cmp(&b.id)));
    Ok(apps)
}

enum Direction {
    Input(InputFn),
    Output(OutputFn, Arc<Joint>),
}

/// The inputs of a device whose outputs run: they come in the same callback, just before what's played is made.
struct Side {
    make: InputFn,
    activity: Arc<Activity>,
    block: Box<[Frame]>,
    channels: usize,
}

/// Where the inputs of a device can join its outputs.
struct Joint {
    device: AudioObjectID,
    rate: u32,
    /// Known once it runs
    proc_id: OnceLock<AudioDeviceIOProcID>,
    /// One more than there are for long: a new one comes before the old one leaves
    sides: Mutex<[Option<Side>; 2]>,
}

/// The devices whose outputs run
static JOINTS: Mutex<Vec<Weak<Joint>>> = Mutex::new(vec![]);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the audio thread uses.
struct Client {
    direction: Direction,
    activity: Arc<Activity>,
    block: Box<[Frame]>,
    channels: usize,
    /// Read only the last buffer: in an aggregate device, that's the tap's
    last_only: bool,
    /// From the time the system gives an output's frames until they're heard, in nanoseconds
    latency: f64,
    /// Nanoseconds in each tick of the system's clock
    tick: f64,
    #[cfg(feature = "probe")]
    device: AudioObjectID,
}

/// Where a channel is: its first sample, the distance to the next one, and how many there are.
unsafe fn channel(buffers: &[AudioBuffer], mut index: usize) -> Option<(*mut f32, usize, usize)> {
    for b in buffers {
        let n = b.mNumberChannels as usize;
        if index < n {
            let samples = b.mData.cast::<f32>();
            return (!samples.is_null())
                .then(|| (unsafe { samples.add(index) }, n, b.mDataByteSize as usize / size_of::<f32>() / n));
        }
        index -= n;
    }
    None
}

unsafe fn buffers<'a>(list: NonNull<AudioBufferList>) -> &'a [AudioBuffer] {
    unsafe {
        let first = (&raw const (*list.as_ptr()).mBuffers).cast::<AudioBuffer>();
        std::slice::from_raw_parts(first, (*list.as_ptr()).mNumberBuffers as usize)
    }
}

/// Copies what was recorded into a block.
unsafe fn record(list: &[AudioBuffer], block: &mut [Frame], channels: usize, frames: usize) {
    let pairs = channels.div_ceil(2);
    for c in 0..channels {
        let to = block.iter_mut().skip(c / 2).step_by(pairs).map(|f| &mut f[c % 2]);
        match unsafe { channel(list, c) }.filter(|from| from.2 >= frames) {
            Some((from, step, _)) => to.enumerate().for_each(|(i, to)| *to = unsafe { *from.add(i * step) }),
            None => to.for_each(|to| *to = 0.0),
        }
    }
}

unsafe extern "C-unwind" fn callback(
    _: AudioObjectID,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    let now = now_ns();
    let ticks = unsafe { mach_absolute_time() };
    let client = unsafe { &mut *client.cast::<Client>() };
    let list = match client.direction {
        Direction::Input(_) => unsafe { buffers(input) },
        Direction::Output(..) => unsafe { buffers(output) },
    };
    let list = if client.last_only { &list[list.len().saturating_sub(1)..] } else { list };
    let Some((_, _, frames)) = (unsafe { channel(list, 0) }) else { return 0 };
    let frames = frames.min(MAX_BLOCK);
    let (channels, pairs) = (client.channels, client.channels.div_ceil(2));
    let block = &mut client.block[..frames * pairs];
    unsafe {
        match &mut client.direction {
            Direction::Input(f) => {
                record(list, block, channels, frames);
                client.activity.input(block, pairs);
                f(block, now);
            }
            Direction::Output(f, joint) => {
                // it's held only while the inputs join or leave
                let mut sides = joint.sides.try_lock().ok();
                for side in sides.iter_mut().flat_map(|s| s.iter_mut()).flatten() {
                    let pairs = side.channels.div_ceil(2);
                    let block = &mut side.block[..frames * pairs];
                    record(buffers(input), block, side.channels, frames);
                    side.activity.input(block, pairs);
                    (side.make)(block, now);
                }
                f(block, now);
                #[cfg(feature = "probe")]
                crate::probe::hear(client.device, block, pairs, now);
                for c in 0..channels {
                    if let Some((to, step, _)) = channel(list, c).filter(|to| to.2 >= frames) {
                        let from = block.iter().skip(c / 2).step_by(pairs).map(|f| f[c % 2]);
                        from.enumerate().for_each(|(i, from)| *to.add(i * step) = from);
                    }
                }
                client.activity.output(frames);
                let time = output_time.as_ref();
                if time.mFlags.contains(AudioTimeStampFlags::HostTimeValid) {
                    let ahead = time.mHostTime.wrapping_sub(ticks) as i64 as f64 * client.tick;
                    client.activity.heard_in(ahead + client.latency);
                }
            }
        }
    }
    0
}

/// Removes a tap and its aggregate device.
#[derive(Default)]
struct Tap {
    tap: AudioObjectID,
    aggregate: AudioObjectID,
}

impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            if self.aggregate != 0 {
                AudioHardwareDestroyAggregateDevice(self.aggregate);
            }
            if self.tap != 0 {
                AudioHardwareDestroyProcessTap(self.tap);
            }
        }
    }
}

struct Running {
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    client: *mut Client,
    rate: f64,
    /// For an application: its processes when the stream was opened, and the output it follows
    app: Option<(String, Vec<AudioObjectID>, AudioObjectID)>,
    _tap: Option<Tap>,
}
unsafe impl Send for Running {}

impl Drop for Running {
    fn drop(&mut self) {
        unsafe {
            // both wait for a running callback
            AudioDeviceStop(self.device, self.proc_id);
            AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            drop(Box::from_raw(self.client));
        }
    }
}

impl Backend for Running {
    fn failure(&mut self) -> Option<String> {
        if get::<u32>(self.device, kAudioDevicePropertyDeviceIsAlive, GLOBAL) != Some(1) {
            return Some("the device was disconnected".into());
        }
        if get::<f64>(self.device, kAudioDevicePropertyNominalSampleRate, GLOBAL) != Some(self.rate) {
            return Some("the sample rate changed".into());
        }
        let (app, ..) = self.app.as_ref()?;
        app_processes(app).is_empty().then(|| "the application ended".into())
    }
    /// The application started or ended a process, or the default output changed.
    fn is_old(&mut self) -> bool {
        self.app.as_ref().is_some_and(|(app, processes, output)| {
            *processes != app_processes(app)
                || get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL) != Some(*output)
        })
    }
}

/// Inputs that have joined the outputs, and which of those they are. The outputs may end first.
struct Joined(Weak<Joint>, usize);

impl Backend for Joined {
    fn failure(&mut self) -> Option<String> {
        (self.0.strong_count() == 0).then(|| "the device's outputs were closed".into())
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        let Some(joint) = self.0.upgrade() else { return };
        let mut sides = lock(&joint.sides);
        let side = sides[self.1].take();
        let last = sides.iter().all(Option::is_none);
        drop(sides);
        // freed without keeping the callback waiting
        drop(side);
        if last {
            use_streams(joint.device, joint.proc_id.get().copied().flatten(), INPUT, 0);
        }
    }
}

/// The running outputs of a device that its inputs can join: nothing may have to be resampled.
fn joint(device: AudioObjectID, sound: Sound) -> Option<Arc<Joint>> {
    let mut all = lock(&JOINTS);
    all.retain(|j| j.strong_count() > 0);
    let mut fit = all.iter().filter_map(Weak::upgrade);
    fit.find(|j| j.device == device && j.rate == sound.rate && lock(&j.sides).iter().any(Option::is_none))
}

fn join(joint: &Arc<Joint>, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    let device = joint.device;
    check_format(device, true)?;
    let shape = Shape::new(joint.rate, channels(device, INPUT) as usize);
    let activity = Arc::new(Activity::default());
    let side =
        Side { make: make(shape), activity: activity.clone(), block: scratch(shape.pairs()), channels: shape.channels };
    use_streams(device, joint.proc_id.get().copied().flatten(), INPUT, 1);
    let mut sides = lock(&joint.sides);
    let place = sides.iter().position(Option::is_none).ok_or("the device's inputs are in use")?;
    sides[place] = Some(side);
    drop(sides);
    let block = get(device, kAudioDevicePropertyBufferFrameSize, GLOBAL).unwrap_or(0);
    let [least, most] = limits(device);
    Ok(Stream::new(shape, activity, Box::new(Joined(Arc::downgrade(joint), place))).blocks(block, least, most))
}

/// Turns off the streams the callback doesn't need. Otherwise, playing to a Bluetooth headset would also open its
/// microphone, which makes it switch to telephone quality.
fn use_streams(device: AudioObjectID, proc_id: AudioDeviceIOProcID, scope: u32, on: u32) {
    use_some_streams(device, proc_id, scope, |_| on != 0);
}
fn use_some_streams(device: AudioObjectID, proc_id: AudioDeviceIOProcID, scope: u32, on: impl Fn(usize) -> bool) {
    let count = list::<AudioObjectID>(device, kAudioDevicePropertyStreams, scope).len();
    let Some(proc_id) = proc_id.filter(|_| count > 0) else { return };
    // AudioHardwareIOProcStreamUsage: a pointer, a count, and a flag for each stream
    let mut usage = vec![0u32; 3 + count + 1];
    let pointer = (proc_id as usize as u64).to_ne_bytes();
    usage[0] = u32::from_ne_bytes(pointer[..4].try_into().unwrap());
    usage[1] = u32::from_ne_bytes(pointer[4..].try_into().unwrap());
    usage[2] = count as u32;
    usage[3..3 + count].iter_mut().enumerate().for_each(|(n, u)| *u = on(n) as u32);
    // only an optimisation: not all devices support it
    set(device, kAudioDevicePropertyIOProcStreamUsage, scope, &usage[0], 12 + 4 * count);
}

/// Whether the inputs or outputs of a device can be used.
fn check_format(device: AudioObjectID, input: bool) -> Result<()> {
    let streams = list::<AudioObjectID>(device, kAudioDevicePropertyStreams, if input { INPUT } else { OUTPUT });
    if streams.is_empty() {
        return Err(format!("the device has no {}", if input { "inputs" } else { "outputs" }));
    }
    for s in streams {
        let f: AudioStreamBasicDescription =
            get(s, kAudioStreamPropertyVirtualFormat, GLOBAL).ok_or("the device has no format")?;
        if f.mFormatID != kAudioFormatLinearPCM
            || f.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || f.mBitsPerChannel != 32
        {
            return Err("the device's format isn't supported".into());
        }
    }
    Ok(())
}

/// The fewest and most frames there can be in a block.
/// What the device adds after the time it says it plays something, in frames.
fn latency(device: AudioObjectID) -> f64 {
    let own: u32 = get(device, kAudioDevicePropertyLatency, OUTPUT).unwrap_or(0);
    let stream = list::<AudioObjectID>(device, kAudioDevicePropertyStreams, OUTPUT).first().copied();
    let stream: u32 = stream.and_then(|s| get(s, kAudioStreamPropertyLatency, GLOBAL)).unwrap_or(0);
    own as f64 + stream as f64
}

fn limits(device: AudioObjectID) -> [u32; 2] {
    let limits: Option<AudioValueRange> = get(device, kAudioDevicePropertyBufferFrameSizeRange, GLOBAL);
    let most = limits.map_or(MAX_BLOCK as u32, |l| (l.mMaximum as u32).min(MAX_BLOCK as u32));
    [limits.map_or(1, |l| l.mMinimum as u32).min(most), most]
}

fn start(
    device: AudioObjectID,
    sound: Sound,
    make: impl FnOnce(Shape) -> Direction,
    input: bool,
    tap: Option<Tap>,
    app: Option<(String, Vec<AudioObjectID>, AudioObjectID)>,
) -> Result<Stream> {
    let scope = if input { INPUT } else { OUTPUT };
    check_format(device, input)?;
    let rate: f64 =
        get(device, kAudioDevicePropertyNominalSampleRate, GLOBAL).ok_or("the device has no sample rate")?;
    if !(8000.0..=384_000.0).contains(&rate) {
        return Err(format!("a sample rate of {rate} Hz isn't supported"));
    }
    // affects only this program
    let [least, most] = limits(device);
    let block = sound.frames_at(rate as u32).clamp(least, most);
    set(device, kAudioDevicePropertyBufferFrameSize, GLOBAL, &block, 4);
    let block = get(device, kAudioDevicePropertyBufferFrameSize, GLOBAL).unwrap_or(block);

    let last_only = tap.is_some();
    let channels = if last_only { 2 } else { channels(device, scope) as usize };
    let shape = Shape::new(rate as u32, channels);
    let activity = Arc::new(Activity::default());
    let direction = make(shape);
    let joint = if let Direction::Output(_, joint) = &direction { Some(joint.clone()) } else { None };
    let client = Box::into_raw(Box::new(Client {
        direction,
        activity: activity.clone(),
        block: scratch(shape.pairs()),
        channels: shape.channels,
        last_only,
        latency: if input { 0.0 } else { latency(device) / rate * 1e9 },
        tick: tick(),
        #[cfg(feature = "probe")]
        device,
    }));
    let mut proc_id = None;
    let status =
        unsafe { AudioDeviceCreateIOProcID(device, Some(callback), client.cast(), NonNull::from(&mut proc_id)) };
    if let Err(e) = check(status, "opening the device") {
        drop(unsafe { Box::from_raw(client) });
        return Err(e);
    }
    let running = Running { device, proc_id, client, rate, app, _tap: tap };
    if !last_only {
        use_streams(device, proc_id, if input { OUTPUT } else { INPUT }, 0);
    }
    check(unsafe { AudioDeviceStart(device, proc_id) }, "starting the device")?;
    if let Some(joint) = joint {
        let _ = joint.proc_id.set(proc_id);
        lock(&JOINTS).push(Arc::downgrade(&joint));
    }
    Ok(Stream::new(shape, activity, Box::new(running)).blocks(block, least, most))
}

fn plays(device: AudioObjectID, make: impl FnOnce(Shape) -> OutputFn) -> impl FnOnce(Shape) -> Direction {
    move |shape| {
        let joint = Joint { device, rate: shape.rate, proc_id: OnceLock::new(), sides: Mutex::default() };
        Direction::Output(make(shape), Arc::new(joint))
    }
}

pub fn open_input(id: &str, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    let device = find(id).ok_or("not connected")?;
    match joint(device, sound) {
        Some(joint) => join(&joint, make),
        None => start(device, sound, |shape| Direction::Input(make(shape)), true, None, None),
    }
}

pub fn open_output(id: &str, sound: Sound, make: impl FnOnce(Shape) -> OutputFn) -> Result<Stream> {
    let device = find(id).ok_or("not connected")?;
    start(device, sound, plays(device, make), false, None, None)
}

fn app_processes(app: &str) -> Vec<AudioObjectID> {
    let me = std::process::id() as i32;
    let mut all: Vec<_> = processes()
        .into_iter()
        .filter(|p| belongs(&p.bundle, app) && get::<i32>(p.object, kAudioProcessPropertyPID, GLOBAL) != Some(me))
        .map(|p| p.object)
        .collect();
    all.sort_unstable();
    all
}

fn key(name: &'static CStr) -> CFRetained<CFString> {
    CFString::from_str(name.to_str().unwrap_or_default())
}

fn dictionary(items: &[(&'static CStr, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let keys: Vec<_> = items.iter().map(|(k, _)| key(k)).collect();
    let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&CFType> = items.iter().map(|(_, v)| *v).collect();
    CFDictionary::from_slices(&keys, &values)
}

/// Records what an application plays. If `mute`, it's heard only through the mixer while the stream runs.
pub fn open_app(app: &str, mute: bool, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    let processes = app_processes(app);
    if processes.is_empty() {
        return Err("not running, or it hasn't used audio yet".into());
    }
    let output: AudioObjectID =
        get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL).ok_or("there is no default output")?;
    let output_uid = text(output, kAudioDevicePropertyDeviceUID).ok_or("there is no default output")?;
    let mut tap = Tap::default();
    let tap_uid = autoreleasepool(|_| unsafe {
        let numbers: Vec<Retained<NSNumber>> = processes.iter().map(|p| NSNumber::new_u32(*p)).collect();
        let description = CATapDescription::initStereoMixdownOfProcesses(
            CATapDescription::alloc(),
            &NSArray::from_retained_slice(&numbers),
        );
        description.setName(&NSString::from_str("Busmix"));
        description.setPrivate(true);
        description.setMuteBehavior(if mute { CATapMuteBehavior::MutedWhenTapped } else { CATapMuteBehavior::Unmuted });
        check(AudioHardwareCreateProcessTap(Some(&description), &mut tap.tap), "recording the application")?;
        Ok::<_, String>(description.UUID().UUIDString().to_string())
    })?;

    let yes = CFBoolean::new(true);
    let tap_uid = CFString::from_str(&tap_uid);
    let output_uid = CFString::from_str(&output_uid);
    let sub_tap = dictionary(&[(kAudioSubTapUIDKey, &tap_uid), (kAudioSubTapDriftCompensationKey, yes)]);
    let sub_device = dictionary(&[(kAudioSubDeviceUIDKey, &output_uid)]);
    let taps = CFArray::from_objects(&[&*sub_tap]);
    let sub_devices = CFArray::from_objects(&[&*sub_device]);
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Relaxed);
    let uid = CFString::from_str(&format!("busmix:tap:{}:{n}", std::process::id()));
    let name = CFString::from_str("Busmix application");
    // the default output is only its clock
    let description = dictionary(&[
        (kAudioAggregateDeviceUIDKey, &uid),
        (kAudioAggregateDeviceNameKey, &name),
        (kAudioAggregateDeviceIsPrivateKey, yes),
        (kAudioAggregateDeviceMainSubDeviceKey, &output_uid),
        (kAudioAggregateDeviceSubDeviceListKey, &sub_devices),
        // without kAudioAggregateDeviceTapAutoStartKey, which gives no callbacks at all until the application plays
        (kAudioAggregateDeviceTapListKey, &taps),
    ]);
    let status =
        unsafe { AudioHardwareCreateAggregateDevice(description.as_opaque(), NonNull::from(&mut tap.aggregate)) };
    check(status, "recording the application")?;
    let device = tap.aggregate;
    // the aggregate device takes a moment to get its streams
    for _ in 0..50 {
        if !list::<AudioObjectID>(device, kAudioDevicePropertyStreams, INPUT).is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    start(
        device,
        sound,
        |shape| Direction::Input(make(shape)),
        true,
        Some(tap),
        Some((app.to_owned(), processes, output)),
    )
}

type Watcher = Box<dyn Fn() -> bool + Send>;
static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(vec![]);

unsafe extern "C-unwind" fn something_changed(
    _: AudioObjectID,
    _: u32,
    _: NonNull<AudioObjectPropertyAddress>,
    _: *mut c_void,
) -> i32 {
    lock(&WATCHERS).retain(|watcher| watcher());
    0
}

/// Calls this whenever devices or the applications that use audio come or go, until it returns false.
pub fn watch(watcher: Watcher) {
    static LISTENS: std::sync::Once = std::sync::Once::new();
    lock(&WATCHERS).push(watcher);
    LISTENS.call_once(|| {
        for what in [
            kAudioHardwarePropertyDevices,
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioHardwarePropertyDefaultInputDevice,
            kAudioHardwarePropertyProcessObjectList,
        ] {
            let what = address(what, GLOBAL);
            // without it, changes are found a little later
            unsafe {
                AudioObjectAddPropertyListener(
                    SYSTEM,
                    NonNull::from(&what),
                    Some(something_changed),
                    std::ptr::null_mut(),
                )
            };
        }
    });
}

const NOT_INSTALLED: &str = "the Busmix driver isn't installed (see crates/mac-driver/install.sh)";
const OLD_RATE: &str = "The virtual devices stay at 48 kHz until the new Busmix driver is installed";
const OLD_CHANNELS: &str = "The virtual devices keep 2 channels until the new Busmix driver is installed";
const OLD_VOLUME: &str = "The volume buttons can't control a bus until the new Busmix driver is installed";
const OLD_GIVES: &str = "Applications can't be given a bus until the new Busmix driver is installed";
/// The driver's property with the list of its devices
const LIST: u32 = u32::from_be_bytes(*b"bmxl");

/// Here each application is heard by itself, so none has to share a virtual output.
pub fn can_share(_app: &str) -> bool {
    false
}

/// The ID of the output that applications see, if it's there
pub fn output_of(cable: &str) -> Option<String> {
    let uid = format!("busmix:{cable}");
    find(&uid).map(|_| uid)
}
pub fn is_own_output(id: &str) -> bool {
    id.starts_with("busmix:")
}
/// There is only one. Alerts have another, which stays as it is.
pub fn default_outputs() -> Vec<Option<String>> {
    let now = get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL);
    vec![now.and_then(|d| text(d, kAudioDevicePropertyDeviceUID))]
}
pub fn set_default_output(_role: usize, id: &str) -> bool {
    find(id).is_some_and(|d| set(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL, &d, 4) == 0)
}
/// Outputs stay without their volumes: with one, they'd go when this program ends.
pub fn end_volumes() {
    let _line = lock(&hear::LINE);
    let Some(driver) = driver() else { return };
    let Some(now) = text(driver, LIST) else { return };
    let plain = |l: &str| l.strip_prefix("vol\t").map_or_else(|| l.to_owned(), |rest| format!("out\t{rest}"));
    let without: String = now.split_inclusive('\n').map(plain).collect();
    if without != now {
        let _ = send(driver, &without);
    }
}

/// Makes the driver have exactly these devices, all with this rate. Those that stay aren't interrupted, unless the
/// rate changes. The answer is false if some take longer to appear or change.
pub fn set_cables(cables: &[Cable], rate: u32) -> Result<bool> {
    let driver = driver().ok_or(NOT_INSTALLED)?;
    let shared = lock(&hear::LINE);
    let usual = rate == Sound::default().rate;
    // what's as usual isn't said, as older drivers don't know that there's a choice
    let text_for = |rated: bool, wide: bool, given: bool, volume: bool| {
        let line = |c: &Cable| {
            let channels = if wide && c.channels != 2 { format!("\t{}", c.channels) } else { String::new() };
            let kind = match c.microphone {
                true if c.hidden && given => "own",
                true => "mic",
                false if c.volume && volume => "vol",
                false => "out",
            };
            format!("{kind}\t{}\t{}{channels}\n", c.id, c.name)
        };
        let first = if rated && !usual { format!("rate\t{rate}\n") } else { String::new() };
        first + &cables.iter().map(line).collect::<String>() + if given { &shared } else { "" }
    };
    let wanted = text_for(true, true, true, true);
    let now = text(driver, LIST).ok_or("the installed Busmix driver is too old (see crates/mac-driver/install.sh)")?;
    let ready = || {
        cables.iter().all(|c| {
            [(mixer_uid(&c.id), !c.microphone), (format!("busmix:{}", c.id), c.microphone)].iter().all(
                |(uid, input)| {
                    let Some(device) = find(uid) else { return false };
                    get::<f64>(device, kAudioDevicePropertyNominalSampleRate, GLOBAL) == Some(rate as f64)
                        && channels(device, if *input { INPUT } else { OUTPUT }) as usize == c.channels
                },
            )
        })
    };
    if now == wanted {
        return Ok(ready());
    }
    if let Err(e) = send(driver, &wanted) {
        // an older driver: the devices themselves still work, and are converted
        for (rated, wide, given, why) in [
            (true, true, true, OLD_VOLUME),
            (true, true, false, OLD_GIVES),
            (true, false, false, OLD_CHANNELS),
            (false, false, false, OLD_RATE),
        ] {
            let less = text_for(rated, wide, given, false);
            if less != wanted && (now == less || send(driver, &less).is_ok()) {
                return Err(why.into());
            }
        }
        return Err(e);
    }
    // others hear about new devices a moment later
    let started = std::time::Instant::now();
    while !ready() && started.elapsed() < std::time::Duration::from_secs(1) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(ready())
}

fn driver() -> Option<AudioObjectID> {
    let bundle = CFString::from_str("dev.busmix.driver");
    translate(kAudioHardwarePropertyTranslateBundleIDToPlugIn, &bundle)
}
fn send(driver: AudioObjectID, text: &str) -> Result<()> {
    let text = CFString::from_str(text);
    let data: *const CFString = &*text;
    check(set(driver, LIST, GLOBAL, &data, size_of_val(&data)), "changing the virtual devices")
}

fn mixer_uid(id: &str) -> String {
    format!("busmix:{id}:mixer")
}

/// Whether any program plays to a virtual output now.
pub fn is_played(id: &str) -> bool {
    let running = |device| get::<u32>(device, kAudioDevicePropertyDeviceIsRunningSomewhere, GLOBAL);
    find(&format!("busmix:{id}")).and_then(running) == Some(1)
}

const NO_CABLE: &str = "the virtual device isn't there";

/// Sends audio to one of our virtual microphones.
pub fn open_virtual_microphone(
    id: &str,
    _channels: usize,
    sound: Sound,
    make: impl FnOnce(Shape) -> OutputFn,
) -> Result<Stream> {
    let device = find(&mixer_uid(id)).ok_or(NO_CABLE)?;
    start(device, sound, plays(device, make), false, None, None)
}

/// Gets what applications play to one of our virtual outputs.
pub fn open_virtual_output(
    id: &str,
    _channels: usize,
    _volume: bool,
    sound: Sound,
    make: impl FnOnce(Shape) -> InputFn,
) -> Result<Stream> {
    let device = find(&mixer_uid(id)).ok_or(NO_CABLE)?;
    start(device, sound, |shape| Direction::Input(make(shape)), true, None, None)
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

/// How long a tick of the system's clock is, in nanoseconds
fn tick() -> f64 {
    let mut base = [1u32; 2];
    unsafe { mach_timebase_info(&mut base) };
    base[0] as f64 / base[1] as f64
}

/// Gives the calling thread the priority for work due every `period_ns`.
pub fn audio_thread(period_ns: u64) {
    unsafe extern "C" {
        fn mach_thread_self() -> u32;
        fn thread_policy_set(thread: u32, flavor: u32, policy: *const u32, count: u32) -> i32;
    }
    const TIME_CONSTRAINT: u32 = 2;
    let tick = tick();
    let ticks = |ns: u64| (ns as f64 / tick) as u32;
    // period, computation, constraint, preemptible
    let policy = [ticks(period_ns), ticks(period_ns / 10), ticks(period_ns / 2), 1];
    unsafe { thread_policy_set(mach_thread_self(), TIME_CONSTRAINT, policy.as_ptr(), 4) };
}

pub fn sleep(time: std::time::Duration) {
    std::thread::sleep(time);
}

/// The user's music
pub fn music() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?).join("Music"))
}
/// How many bytes the user can still write to the disk with this folder
pub fn free_space(folder: &std::path::Path) -> Option<u64> {
    let path = std::ffi::CString::new(folder.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: it only has numbers, and they're filled in if this succeeds
    let mut about: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statfs(path.as_ptr(), &mut about) } == 0).then(|| about.f_bavail * about.f_bsize as u64)
}
/// The year, month, day, hour and minute
pub fn local_time() -> [u32; 5] {
    // SAFETY: it only has numbers and a pointer that isn't used, and the time is there
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&libc::time(std::ptr::null_mut()), &mut t) };
    [t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min].map(|n| n as u32)
}

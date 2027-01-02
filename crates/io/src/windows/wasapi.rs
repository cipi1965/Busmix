//! Shared-mode streams: devices, and what one application plays (Windows 10 2004 and later).

use super::{Handle, at, audio_thread, com};
use crate::stream::{Activity, Backend, InputFn, OutputFn, Shape, Stream, scratch};
use crate::volume::{NONE, Turns, Volume};
use crate::{Device, Result, Sound};
use busmix_engine::{Frame, MAX_BLOCK, now_ns};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::thread::JoinHandle;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::FunctionDiscovery::{PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::core::{
    GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, PROPVARIANT, implement, interface,
};

const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// The format Windows mixes at for a device, as a WAVEFORMATEX
const DEVICE_FORMAT: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xf19f064d_082c_4e27_bc73_6882a1bb8e4c), pid: 0 };

pub(super) fn enumerator() -> Result<IMMDeviceEnumerator> {
    com();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(at("MMDeviceEnumerator"))
}

type Watcher = Box<dyn Fn() -> bool + Send>;
static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(vec![]);

fn watchers() -> MutexGuard<'static, Vec<Watcher>> {
    WATCHERS.lock().unwrap_or_else(|e| e.into_inner())
}

#[implement(IMMNotificationClient)]
struct Changes;
impl Changes {
    fn tell() -> windows::core::Result<()> {
        watchers().retain(|watcher| watcher());
        Ok(())
    }
}
impl IMMNotificationClient_Impl for Changes_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Changes::tell()
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Changes::tell()
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Changes::tell()
    }
    fn OnDefaultDeviceChanged(&self, _: EDataFlow, _: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        Changes::tell()
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        // volumes and names, many times a second
        Ok(())
    }
}

pub(super) fn watch(watcher: Watcher) {
    static LISTENS: Once = Once::new();
    watchers().push(watcher);
    LISTENS.call_once(|| {
        // without it, changes are found a little later
        let Ok(enumerator) = enumerator() else { return };
        let changes: IMMNotificationClient = Changes.into();
        if unsafe { enumerator.RegisterEndpointNotificationCallback(&changes) }.is_ok() {
            // for as long as the program runs
            std::mem::forget((enumerator, changes));
        }
    });
}

pub(super) fn id(device: &IMMDevice) -> Option<String> {
    unsafe {
        let raw = device.GetId().ok()?;
        let id = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        id
    }
}

/// Windows doesn't document this one: which device an endpoint belongs to.
const DEVICE_PATH: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc), pid: 2 };

/// A PROPVARIANT that holds bytes.
#[repr(C)]
struct Blob {
    kind: u16,
    reserved: [u16; 3],
    size: u32,
    data: *const u8,
}
const VT_BLOB: u16 = 65;

/// A PROPVARIANT with a string that it doesn't own.
#[repr(C)]
struct Text {
    kind: u16,
    reserved: [u16; 3],
    text: *mut u16,
    rest: usize,
}
const VT_LPWSTR: u16 = 31;

/// Channels and rate, without opening the device.
fn device_format(value: &PROPVARIANT) -> Option<(u32, u32)> {
    let blob = unsafe { &*(&raw const *value).cast::<Blob>() };
    if blob.kind != VT_BLOB || (blob.size as usize) < 16 || blob.data.is_null() {
        return None;
    }
    let f = unsafe { blob.data.cast::<WAVEFORMATEX>().read_unaligned() };
    Some((f.nChannels as u32, f.nSamplesPerSec))
}

pub fn devices() -> Result<Vec<Device>> {
    let all = enumerator()?;
    let mut devices = vec![];
    for flow in [eCapture, eRender] {
        let default = unsafe { all.GetDefaultAudioEndpoint(flow, eConsole) }.ok().and_then(|d| id(&d));
        let list = unsafe { all.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }.map_err(at("EnumAudioEndpoints"))?;
        for i in 0..unsafe { list.GetCount() }.map_err(at("GetCount"))? {
            let device = || {
                let device = unsafe { list.Item(i) }.ok()?;
                let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
                let name = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?.to_string();
                let format = unsafe { store.GetValue(&DEVICE_FORMAT) }.ok()?;
                let (channels, rate) = device_format(&format).unwrap_or((2, 0));
                let path = unsafe { store.GetValue(&DEVICE_PATH) }.map(|p| p.to_string()).unwrap_or_default();
                let (id, input) = (id(&device)?, flow == eCapture);
                Some(Device {
                    own: super::virtual_usb::is_own(&path),
                    built_in: false,
                    problem: None,
                    inputs: if input { channels } else { 0 },
                    outputs: if input { 0 } else { channels },
                    stereo_inputs: [0, 1],
                    stereo_outputs: [0, 1],
                    default_input: input && default.as_ref() == Some(&id),
                    default_output: !input && default.as_ref() == Some(&id),
                    id,
                    name,
                    rate,
                })
            };
            // a device can vanish while it's being read
            devices.extend(device());
        }
    }
    Ok(devices)
}

/// An endpoint of one of our virtual devices.
pub struct Endpoint {
    pub id: String,
    /// Only the part that can change
    pub name: String,
    /// The path of the whole USB device, which ends with its serial number
    pub usb_device: String,
    pub channels: u32,
    pub rate: u32,
}

pub fn own_endpoints() -> Result<Vec<Endpoint>> {
    let list = unsafe { enumerator()?.EnumAudioEndpoints(eAll, DEVICE_STATE_ACTIVE) };
    let list = list.map_err(at("EnumAudioEndpoints"))?;
    let endpoint = |i| {
        let device = unsafe { list.Item(i) }.ok()?;
        let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
        let text = |key| unsafe { store.GetValue(key) }.ok().map(|v| v.to_string());
        let path = text(&DEVICE_PATH).filter(|p| super::virtual_usb::is_own(p))?;
        // after `{1}.`
        let path = path.split_once('.').map_or(path.as_str(), |(_, p)| p);
        let format = unsafe { store.GetValue(&DEVICE_FORMAT) }.ok()?;
        let (channels, rate) = device_format(&format).unwrap_or_default();
        Some(Endpoint {
            id: id(&device)?,
            name: text(&PKEY_Device_DeviceDesc)?,
            usb_device: parent(path)?,
            channels,
            rate,
        })
    };
    let count = unsafe { list.GetCount() }.map_err(at("GetCount"))?;
    Ok((0..count).filter_map(endpoint).collect())
}

/// The path of the device that a device is part of.
fn parent(path: &str) -> Option<String> {
    let (mut node, mut above, mut buffer) = (0, 0, [0u16; 200]);
    unsafe {
        let found = CM_Locate_DevNodeW(&mut node, &HSTRING::from(path), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS
            && CM_Get_Parent(&mut above, node, 0) == CR_SUCCESS
            && CM_Get_Device_IDW(above, &mut buffer, 0) == CR_SUCCESS;
        found.then(|| String::from_utf16_lossy(buffer.split(|c| *c == 0).next().unwrap_or_default()))
    }
}

/// What Windows' own sound settings use to rename a device or to choose its format. Microsoft doesn't document it; it has been the same since
/// Windows 7.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn get_mix_format(&self) -> HRESULT;
    fn get_device_format(&self) -> HRESULT;
    fn reset_device_format(&self) -> HRESULT;
    fn set_device_format(&self, id: PCWSTR, device: *const WAVEFORMATEX, mix: *const WAVEFORMATEX) -> HRESULT;
    fn get_processing_period(&self) -> HRESULT;
    fn set_processing_period(&self) -> HRESULT;
    fn get_share_mode(&self) -> HRESULT;
    fn set_share_mode(&self) -> HRESULT;
    fn get_property_value(&self) -> HRESULT;
    fn set_property_value(&self, id: PCWSTR, fx: i32, key: *const PROPERTYKEY, value: *const PROPVARIANT) -> HRESULT;
    fn set_default_endpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
}
const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

pub fn default_endpoint(flow: EDataFlow, role: ERole) -> Option<String> {
    id(&unsafe { enumerator().ok()?.GetDefaultAudioEndpoint(flow, role) }.ok()?)
}
pub fn is_there(id: &str) -> bool {
    let device = enumerator().and_then(|e| unsafe { e.GetDevice(&HSTRING::from(id)) }.map_err(at("GetDevice")));
    device.is_ok_and(|d| unsafe { d.GetState() } == Ok(DEVICE_STATE_ACTIVE))
}
/// Of its kind, which the device itself says
pub fn set_default_endpoint(id: &str, role: ERole) -> Result<()> {
    com();
    unsafe {
        let config: IPolicyConfig = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL).map_err(at("PolicyConfig"))?;
        let id = HSTRING::from(id);
        config.set_default_endpoint(PCWSTR(id.as_ptr()), role).ok().map_err(at("choosing the default device"))
    }
}

/// Changes a device's name for all applications, while it's in use.
pub fn rename(id: &str, name: &str) -> Result<()> {
    com();
    unsafe {
        let config: IPolicyConfig = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL).map_err(at("PolicyConfig"))?;
        let mut text: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let value = Text { kind: VT_LPWSTR, reserved: [0; 3], text: text.as_mut_ptr(), rest: 0 };
        let id = HSTRING::from(id);
        let result =
            config.set_property_value(PCWSTR(id.as_ptr()), 0, &PKEY_Device_DeviceDesc, (&raw const value).cast());
        result.ok().map_err(at("renaming the device"))
    }
}

/// Changes the rate Windows runs a device at. It also remembers this for the next time.
pub fn set_format(id: &str, channels: usize, rate: u32) -> Result<()> {
    unsafe {
        let device = enumerator()?.GetDevice(&HSTRING::from(id)).map_err(|_| "not connected")?;
        let store = device.OpenPropertyStore(STGM_READ).map_err(at("OpenPropertyStore"))?;
        let now = store.GetValue(&DEVICE_FORMAT).map_err(at("the device's format"))?;
        let blob = &*(&raw const now).cast::<Blob>();
        let mut format: WAVEFORMATEXTENSIBLE = std::mem::zeroed();
        if blob.kind != VT_BLOB || blob.data.is_null() || blob.size as usize != size_of_val(&format) {
            return Err("the device's format isn't known".into());
        }
        // all the rest stays
        std::ptr::copy_nonoverlapping(blob.data, (&raw mut format).cast(), size_of_val(&format));
        if format.Format.nChannels as usize != channels {
            format.Format.nChannels = channels as u16;
            format.Format.nBlockAlign = format.Format.nChannels * format.Format.wBitsPerSample / 8;
            // in order, without saying where they are, as the device does
            format.dwChannelMask = if channels == 2 { 3 } else { 0 };
        }
        format.Format.nSamplesPerSec = rate;
        format.Format.nAvgBytesPerSec = rate * format.Format.nBlockAlign as u32;
        // Windows mixes in floating point
        let mut mix = format;
        mix.Format.wBitsPerSample = 32;
        mix.Format.nBlockAlign = 4 * format.Format.nChannels;
        mix.Format.nAvgBytesPerSec = rate * mix.Format.nBlockAlign as u32;
        mix.Samples.wValidBitsPerSample = 32;
        mix.SubFormat = FLOAT;
        let config: IPolicyConfig = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL).map_err(at("PolicyConfig"))?;
        let id = HSTRING::from(id);
        let (format, mix) = ((&raw const format).cast(), (&raw const mix).cast());
        config.set_device_format(PCWSTR(id.as_ptr()), format, mix).ok().map_err(at("changing the format"))
    }
}

/// A device's volume in dB with its range, and whether it's muted.
pub fn volume(id: &str) -> Result<(f32, [f32; 3], bool)> {
    unsafe {
        let device = enumerator()?.GetDevice(&HSTRING::from(id)).map_err(|_| "not connected")?;
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).map_err(at("IAudioEndpointVolume"))?;
        let mut range = [0.0; 3];
        let [least, most, step] = &mut range;
        volume.GetVolumeRange(least, most, step).map_err(at("GetVolumeRange"))?;
        let level = volume.GetMasterVolumeLevel().map_err(at("GetMasterVolumeLevel"))?;
        Ok((level, range, volume.GetMute().map_err(at("GetMute"))?.as_bool()))
    }
}

/// The volume of a device
pub struct Dial {
    volume: IAudioEndpointVolume,
    range: [f32; 2],
}

impl Dial {
    pub fn open(id: &str) -> Result<Self> {
        com();
        // ASIO devices have none that others know of
        if id.starts_with(crate::ASIO) {
            return Err(NONE.into());
        }
        unsafe {
            let device = enumerator()?.GetDevice(&HSTRING::from(id)).map_err(|_| "Not open")?;
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).map_err(|_| NONE)?;
            let ([mut least, mut most], mut step) = ([0.0; 2], 0.0);
            volume.GetVolumeRange(&mut least, &mut most, &mut step).map_err(|_| NONE)?;
            if most > least { Ok(Self { volume, range: [least, most] }) } else { Err(NONE.into()) }
        }
    }
}

impl Turns for Dial {
    fn floor(&self) -> f32 {
        self.range[0] - self.range[1]
    }
    fn read(&self) -> Option<Volume> {
        unsafe {
            let db = self.volume.GetMasterVolumeLevel().ok()? - self.range[1];
            let percent = (self.volume.GetMasterVolumeLevelScalar().ok()? * 100.0).round() as u32;
            Some(Volume { db, percent, muted: self.volume.GetMute().ok().map(|m| m.as_bool()) })
        }
    }
    fn set(&self, db: f32) {
        let db = (db + self.range[1]).clamp(self.range[0], self.range[1]);
        // if it's gone, reading it says so
        let _ = unsafe { self.volume.SetMasterVolumeLevel(db, std::ptr::null()) };
    }
    fn mute(&self, muted: bool) {
        let _ = unsafe { self.volume.SetMute(muted, std::ptr::null()) };
    }
}

static RAW: AtomicBool = AtomicBool::new(false);
/// Whether devices opened from now on skip Windows' own processing (such as noise suppression), if they can.
pub fn raw(on: bool) {
    RAW.store(on, Relaxed);
}

#[derive(Clone, Copy)]
enum What {
    Input,
    Output,
    /// Record this process and those it started
    App(u32),
}

enum Callback {
    Input(InputFn),
    Output(OutputFn),
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
    /// The process being recorded
    process: Option<Handle>,
}

impl Running {
    fn finish(&mut self) -> Result<()> {
        self.stop.store(true, Relaxed);
        self.thread.take().map_or(Ok(()), |t| t.join().unwrap_or(Err("the audio thread crashed".into())))
    }
}

impl Backend for Running {
    fn failure(&mut self) -> Option<String> {
        if self.process.as_ref().is_some_and(|p| unsafe { WaitForSingleObject(p.0, 0) } == WAIT_OBJECT_0) {
            return Some("the application ended".into());
        }
        let ended = self.thread.as_ref().is_none_or(|t| t.is_finished());
        ended.then(|| self.finish().err().unwrap_or("the stream ended".into()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn open(device: &str, what: What, sound: Sound, make: impl FnOnce(Shape) -> Callback) -> Result<Stream> {
    let (stop, activity) = (Arc::new(AtomicBool::new(false)), Arc::new(Activity::default()));
    let (send_opened, opened) = channel();
    let (send_callback, callback) = channel();
    let (send_started, started) = channel();
    let thread = std::thread::Builder::new().name("audio".into()).spawn({
        let (device, stop, activity) = (device.to_owned(), stop.clone(), activity.clone());
        move || run(&device, (what, sound), &stop, &activity, send_opened, callback, send_started)
    });
    let mut running = Running { stop, thread: Some(thread.map_err(|e| e.to_string())?), process: None };
    // the thread ends early only with an error
    let failed = |mut r: Running| r.finish().err().unwrap_or("the device didn't start".into());
    let Ok((shape, [block, least, most])) = opened.recv() else { return Err(failed(running)) };
    let _ = send_callback.send(make(shape));
    if started.recv().is_err() {
        return Err(failed(running));
    }
    if let What::App(process) = what {
        running.process = super::apps::watch(process);
    }
    let stream = Stream::new(shape, activity, Box::new(running)).blocks(block, least, most);
    // Windows sends nothing while the application plays nothing
    Ok(if matches!(what, What::App(_)) { stream.may_idle() } else { stream })
}

pub fn open_input(id: &str, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    open(id, What::Input, sound, |shape| Callback::Input(make(shape)))
}
pub fn open_output(id: &str, sound: Sound, make: impl FnOnce(Shape) -> OutputFn) -> Result<Stream> {
    open(id, What::Output, sound, |shape| Callback::Output(make(shape)))
}
/// Records what an application plays. It can't be muted, as there would be nothing to record: applications that are only
/// for the mixer play to a virtual output instead, if they can.
pub fn open_app(app: &str, _mute: bool, sound: Sound, make: impl FnOnce(Shape) -> InputFn) -> Result<Stream> {
    let process = super::apps::find(app).ok_or("not running")?;
    open("", What::App(process), sound, |shape| Callback::Input(make(shape)))
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(std::sync::mpsc::SyncSender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Option<&IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

fn activate_app(process: u32) -> Result<IAudioClient> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let blob =
        Blob { kind: VT_BLOB, reserved: [0; 3], size: size_of_val(&params) as u32, data: (&raw const params).cast() };
    let (done, wait) = sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&raw const blob).cast::<PROPVARIANT>()),
            &handler,
        )
        .map_err(at("ActivateAudioInterfaceAsync"))?;
        wait.recv_timeout(std::time::Duration::from_secs(5)).map_err(|_| "Windows didn't answer")?;
        let (mut result, mut client) = (windows::core::HRESULT(0), None);
        operation.GetActivateResult(&mut result, &mut client).map_err(at("GetActivateResult"))?;
        result.ok().map_err(at("recording an application (needs Windows 10 2004)"))?;
        client.ok_or("Windows returned nothing")?.cast().map_err(at("IAudioClient"))
    }
}

struct Layout {
    channels: usize,
    rate: u32,
    /// Frames in each block, and the fewest and most there can be
    blocks: [u32; 3],
}

/// The allowed block size nearest to this one: a multiple of `step` within the limits.
fn nearest(block: u32, step: u32, least: u32, most: u32) -> Option<u32> {
    let steps = (block + step / 2).checked_div(step)?;
    (least <= most).then(|| (steps * step).clamp(least, most))
}

/// Opens a device in the format Windows mixes at, with a block size as near to the wanted one as it allows.
unsafe fn initialize(device: &str, what: What, sound: Sound) -> Result<(IAudioClient, Layout)> {
    unsafe {
        if let What::App(process) = what {
            let client = activate_app(process)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                nChannels: 2,
                nSamplesPerSec: sound.rate,
                nAvgBytesPerSec: sound.rate * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &format, None)
                .map_err(at("recording an application"))?;
            return Ok((client, Layout { channels: 2, rate: sound.rate, blocks: [0; 3] }));
        }
        let device = enumerator()?.GetDevice(&HSTRING::from(device)).map_err(|_| "not connected")?;
        let client: IAudioClient3 = device.Activate(CLSCTX_ALL, None).map_err(at("Activate"))?;
        if RAW.load(Relaxed) {
            let properties = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: AudioCategory_Other,
                Options: AUDCLNT_STREAMOPTIONS_RAW,
            };
            // Devices without a raw mode refuse: then it's recorded like everyone else does
            let _ = client.SetClientProperties(&properties);
        }
        let format = client.GetMixFormat().map_err(at("GetMixFormat"))?;
        let f = format.read_unaligned();
        let extended = || (&raw const (*format.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat).read_unaligned();
        let float = f.wFormatTag == WAVE_FORMAT_IEEE_FLOAT as u16 || f.wFormatTag == 0xfffe && extended() == FLOAT;
        let mut layout = Layout { channels: f.nChannels as usize, rate: f.nSamplesPerSec, blocks: [0; 3] };
        let (mut default, mut step, mut least, mut most) = (0, 0, 0, 0);
        let started = if float && f.wBitsPerSample == 32 && layout.channels > 0 {
            client
                .GetSharedModeEnginePeriod(format, &mut default, &mut step, &mut least, &mut most)
                .and_then(|()| {
                    let block = nearest(sound.frames_at(layout.rate), step, least, most).unwrap_or(default);
                    layout.blocks = [block, least, most];
                    client.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, block, format, None)
                })
                .map_err(at("opening the device"))
        } else {
            Err("the device's format isn't supported".into())
        };
        CoTaskMemFree(Some(format.cast()));
        started?;
        Ok((client.cast().map_err(at("IAudioClient"))?, layout))
    }
}

fn run(
    device: &str,
    (what, sound): (What, Sound),
    stop: &AtomicBool,
    activity: &Activity,
    opened: Sender<(Shape, [u32; 3])>,
    callback: Receiver<Callback>,
    started: Sender<()>,
) -> Result<()> {
    com();
    audio_thread(0);
    unsafe {
        let (client, layout) = initialize(device, what, sound)?;
        let event = Handle(CreateEventW(None, false, false, None).map_err(at("CreateEvent"))?);
        client.SetEventHandle(event.0).map_err(at("SetEventHandle"))?;
        // what's beyond the most it can have is left out
        let shape = Shape::new(layout.rate, layout.channels);
        let _ = opened.send((shape, layout.blocks));
        let mut block = scratch(shape.pairs());
        match callback.recv().map_err(|_| "cancelled")? {
            Callback::Input(mut f) => {
                let capture: IAudioCaptureClient = client.GetService().map_err(at("GetService"))?;
                client.Start().map_err(at("starting the device"))?;
                let _ = started.send(());
                let mut first = true;
                while !stop.load(Relaxed) {
                    wait(event.0);
                    record(&capture, (&layout, shape), &mut block, activity, &mut f, &mut first)?;
                }
            }
            Callback::Output(mut f) => {
                let render: IAudioRenderClient = client.GetService().map_err(at("GetService"))?;
                let size = client.GetBufferSize().map_err(at("GetBufferSize"))?;
                let clock: IAudioClock = client.GetService().map_err(at("GetService"))?;
                let mut written = size as u64;
                // begin with silence, so that the callback runs only at the device's pace
                render.GetBuffer(size).map_err(at("GetBuffer"))?;
                render.ReleaseBuffer(size, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32).map_err(at("ReleaseBuffer"))?;
                client.Start().map_err(at("starting the device"))?;
                let _ = started.send(());
                while !stop.load(Relaxed) {
                    wait(event.0);
                    let free = size - client.GetCurrentPadding().map_err(at("GetCurrentPadding"))?;
                    if free == size {
                        // it had nothing left to play
                        activity.lost.fetch_add(1, Relaxed);
                    }
                    if let Some(ahead) = ahead(&clock, written as f64 / layout.rate as f64) {
                        activity.heard_in(ahead);
                    }
                    play(&render, free as usize, (&layout, shape), &mut block, activity, &mut f)?;
                    written += free as u64;
                }
            }
        }
        client.Stop().map_err(at("Stop"))
    }
}

/// When what follows so many seconds of sound is heard, in nanoseconds from now.
unsafe fn ahead(clock: &IAudioClock, written: f64) -> Option<f64> {
    let (mut position, mut then, mut now, mut ticks) = (0, 0, 0, 0);
    unsafe {
        let units = clock.GetFrequency().ok().filter(|f| *f > 0)?;
        clock.GetPosition(&mut position, Some(&mut then)).ok()?;
        QueryPerformanceCounter(&mut now).ok()?;
        QueryPerformanceFrequency(&mut ticks).ok()?;
        // it says when that was in units of 100 ns
        let since = now as f64 / ticks as f64 * 1e9 - then as f64 * 100.0;
        (position > 0).then(|| (written - position as f64 / units as f64) * 1e9 - since)
    }
}

unsafe fn wait(event: HANDLE) {
    unsafe { WaitForSingleObject(event, 100) };
}

unsafe fn record(
    capture: &IAudioCaptureClient,
    (layout, shape): (&Layout, Shape),
    block: &mut [Frame],
    activity: &Activity,
    f: &mut InputFn,
    first: &mut bool,
) -> Result<()> {
    unsafe {
        while capture.GetNextPacketSize().map_err(at("GetNextPacketSize"))? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).map_err(at("GetBuffer"))?;
            let now = now_ns();
            // the first packet always says so
            if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 && !std::mem::take(first) {
                activity.lost.fetch_add(1, Relaxed);
            }
            *first = false;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let (data, n) = (data.cast::<f32>().cast_const(), layout.channels);
            let mut done = 0;
            while done < frames as usize {
                let count = (frames as usize - done).min(MAX_BLOCK);
                let block = &mut block[..count * shape.pairs()];
                block.fill([0.0; 2]);
                if !silent {
                    for (i, frame) in block.chunks_exact_mut(shape.pairs()).enumerate() {
                        let from = std::slice::from_raw_parts(data.add((done + i) * n), shape.channels);
                        frame.as_flattened_mut()[..shape.channels].copy_from_slice(from);
                    }
                }
                activity.input(block, shape.pairs());
                f(block, now);
                done += count;
            }
            capture.ReleaseBuffer(frames).map_err(at("ReleaseBuffer"))?;
        }
    }
    Ok(())
}

unsafe fn play(
    render: &IAudioRenderClient,
    frames: usize,
    (layout, shape): (&Layout, Shape),
    block: &mut [Frame],
    activity: &Activity,
    f: &mut OutputFn,
) -> Result<()> {
    if frames == 0 {
        return Ok(());
    }
    unsafe {
        let data = render.GetBuffer(frames as u32).map_err(at("GetBuffer"))?.cast::<f32>();
        let (now, n) = (now_ns(), layout.channels);
        let mut done = 0;
        while done < frames {
            let count = (frames - done).min(MAX_BLOCK);
            let block = &mut block[..count * shape.pairs()];
            f(block, now);
            for (i, frame) in block.chunks_exact(shape.pairs()).enumerate() {
                let to = std::slice::from_raw_parts_mut(data.add((done + i) * n), n);
                to[..shape.channels].copy_from_slice(&frame.as_flattened()[..shape.channels]);
                to[shape.channels..].fill(0.0);
            }
            done += count;
        }
        activity.output(frames);
        render.ReleaseBuffer(frames as u32, 0).map_err(at("ReleaseBuffer"))
    }
}

#[cfg(test)]
mod tests {
    use super::nearest;

    #[test]
    fn blocks_are_what_the_device_allows() {
        assert_eq!(nearest(128, 48, 144, 480), Some(144));
        assert_eq!(nearest(256, 48, 144, 480), Some(240));
        assert_eq!(nearest(1024, 48, 144, 480), Some(480));
        assert_eq!(nearest(128, 480, 480, 480), Some(480));
        assert_eq!(nearest(128, 0, 0, 0), None);
    }
}

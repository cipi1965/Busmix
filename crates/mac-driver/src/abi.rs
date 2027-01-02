//! The C interface between Core Audio and the plug-in (CoreAudio/AudioServerPlugIn.h).

use crate::host::{self, Host};
use crate::objects::{self, Failure, Value};
use objc2_core_audio::*;
use objc2_core_audio_types::AudioTimeStamp;
use objc2_core_foundation::{CFRetained, CFString};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub type Uuid = [u8; 16];
/// COM passes interface IDs by value, as sixteen separate bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterfaceId(pub Uuid);

pub const TYPE_ID: Uuid = 0x443ABAB8_E7B3_491A_B985_BEB9187030DB_u128.to_be_bytes();
pub const DRIVER_ID: Uuid = 0xEEA5773D_CC43_49F1_8E00_8F96E7D23B17_u128.to_be_bytes();
pub const UNKNOWN_ID: Uuid = 0x00000000_0000_0000_C000_000000000046_u128.to_be_bytes();

const NO_INTERFACE: i32 = 0x8000_0004_u32 as i32;
const UNSUPPORTED: i32 = kAudioHardwareUnsupportedOperationError;
const ILLEGAL: i32 = kAudioHardwareIllegalOperationError;

type Driver = *const *const Interface;
type Address = *const AudioObjectPropertyAddress;

#[repr(C)]
pub struct CycleInfo {
    pub cycle: u64,
    pub nominal_frames: u32,
    pub current: AudioTimeStamp,
    pub input: AudioTimeStamp,
    pub output: AudioTimeStamp,
    pub main_ticks_per_frame: f64,
    pub device_ticks_per_frame: f64,
}

/// `AudioServerPlugInClientInfo`
#[repr(C)]
pub struct ClientInfo {
    pub id: u32,
    pub process: libc::pid_t,
    pub native_endian: u8,
    /// Null for programs that have none
    pub bundle: *const CFString,
}

/// `AudioServerPlugInDriverInterface`
#[repr(C)]
pub struct Interface {
    pub reserved: usize,
    pub query_interface: unsafe extern "C" fn(Driver, InterfaceId, *mut Driver) -> i32,
    pub add_ref: extern "C" fn(Driver) -> u32,
    pub release: extern "C" fn(Driver) -> u32,
    pub initialize: unsafe extern "C" fn(Driver, *const Host) -> i32,
    pub create_device: extern "C" fn(Driver, *const c_void, *const c_void, *mut u32) -> i32,
    pub destroy_device: extern "C" fn(Driver, u32) -> i32,
    pub add_device_client: unsafe extern "C" fn(Driver, u32, *const ClientInfo) -> i32,
    pub remove_device_client: unsafe extern "C" fn(Driver, u32, *const ClientInfo) -> i32,
    pub perform_configuration_change: extern "C" fn(Driver, u32, u64, *mut c_void) -> i32,
    pub abort_configuration_change: extern "C" fn(Driver, u32, u64, *mut c_void) -> i32,
    pub has_property: unsafe extern "C" fn(Driver, u32, libc::pid_t, Address) -> u8,
    pub is_property_settable: unsafe extern "C" fn(Driver, u32, libc::pid_t, Address, *mut u8) -> i32,
    pub get_property_data_size:
        unsafe extern "C" fn(Driver, u32, libc::pid_t, Address, u32, *const c_void, *mut u32) -> i32,
    pub get_property_data:
        unsafe extern "C" fn(Driver, u32, libc::pid_t, Address, u32, *const c_void, u32, *mut u32, *mut c_void) -> i32,
    pub set_property_data:
        unsafe extern "C" fn(Driver, u32, libc::pid_t, Address, u32, *const c_void, u32, *const c_void) -> i32,
    pub start_io: extern "C" fn(Driver, u32, u32) -> i32,
    pub stop_io: extern "C" fn(Driver, u32, u32) -> i32,
    pub get_zero_time_stamp: unsafe extern "C" fn(Driver, u32, u32, *mut f64, *mut u64, *mut u64) -> i32,
    pub will_do_io_operation: unsafe extern "C" fn(Driver, u32, u32, u32, *mut u8, *mut u8) -> i32,
    pub begin_io_operation: extern "C" fn(Driver, u32, u32, u32, u32, *const CycleInfo) -> i32,
    #[allow(clippy::type_complexity)]
    pub do_io_operation:
        unsafe extern "C" fn(Driver, u32, u32, u32, u32, u32, *const CycleInfo, *mut c_void, *mut c_void) -> i32,
    pub end_io_operation: extern "C" fn(Driver, u32, u32, u32, u32, *const CycleInfo) -> i32,
}

static INTERFACE: Interface = Interface {
    reserved: 0,
    query_interface,
    add_ref,
    release,
    initialize,
    create_device,
    destroy_device,
    add_device_client,
    remove_device_client,
    perform_configuration_change: change_rate,
    abort_configuration_change: keep_rate,
    has_property,
    is_property_settable,
    get_property_data_size,
    get_property_data,
    set_property_data,
    start_io,
    stop_io,
    get_zero_time_stamp,
    will_do_io_operation,
    begin_io_operation: around_operation,
    do_io_operation,
    end_io_operation: around_operation,
};

struct Instance(*const Interface);
unsafe impl Sync for Instance {}
static INSTANCE: Instance = Instance(&INTERFACE);
static REFERENCES: AtomicU32 = AtomicU32::new(0);

fn driver() -> Driver {
    &INSTANCE.0
}

/// Core Audio finds this through `CFPlugInFactories` in Info.plist.
///
/// # Safety
/// `type_id` must be null or a valid CFUUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn busmix_driver_factory(_allocator: *const c_void, type_id: *const c_void) -> *const c_void {
    unsafe extern "C" {
        fn CFUUIDGetUUIDBytes(uuid: *const c_void) -> InterfaceId;
    }
    if type_id.is_null() || unsafe { CFUUIDGetUUIDBytes(type_id) }.0 != TYPE_ID {
        return std::ptr::null();
    }
    REFERENCES.fetch_add(1, Relaxed);
    driver().cast()
}

unsafe extern "C" fn query_interface(_: Driver, id: InterfaceId, out: *mut Driver) -> i32 {
    if out.is_null() {
        return ILLEGAL;
    }
    let known = id.0 == DRIVER_ID || id.0 == UNKNOWN_ID;
    unsafe { *out = if known { driver() } else { std::ptr::null() } };
    if !known {
        return NO_INTERFACE;
    }
    REFERENCES.fetch_add(1, Relaxed);
    0
}

extern "C" fn add_ref(_: Driver) -> u32 {
    REFERENCES.fetch_add(1, Relaxed) + 1
}

extern "C" fn release(_: Driver) -> u32 {
    // nothing is freed: the one instance is static
    let count = REFERENCES.try_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
    count.unwrap_or(0).saturating_sub(1)
}

unsafe extern "C" fn initialize(_: Driver, host: *const Host) -> i32 {
    objects::start_clock();
    unsafe { host::start(host) };
    0
}

extern "C" fn create_device(_: Driver, _: *const c_void, _: *const c_void, _: *mut u32) -> i32 {
    UNSUPPORTED
}
extern "C" fn destroy_device(_: Driver, _: u32) -> i32 {
    UNSUPPORTED
}

fn status(ok: bool) -> i32 {
    if ok { 0 } else { kAudioHardwareBadObjectError }
}

unsafe extern "C" fn add_device_client(_: Driver, device: u32, info: *const ClientInfo) -> i32 {
    let Some(info) = (unsafe { info.as_ref() }) else { return ILLEGAL };
    let bundle = unsafe { info.bundle.as_ref() }.map(|b| b.to_string());
    status(objects::add_client(device, info.id, info.process, bundle))
}
unsafe extern "C" fn remove_device_client(_: Driver, device: u32, info: *const ClientInfo) -> i32 {
    let Some(info) = (unsafe { info.as_ref() }) else { return ILLEGAL };
    let owned = objects::needs_owner(device);
    let known = objects::remove_client(device, info.id);
    if owned {
        host::ended(info.process);
    }
    status(known)
}
/// The only change there is: `action` is the new sample rate.
extern "C" fn change_rate(_: Driver, device: u32, action: u64, _: *mut c_void) -> i32 {
    status(objects::set_rate(device, action))
}
extern "C" fn keep_rate(_: Driver, device: u32, _: u64, _: *mut c_void) -> i32 {
    status(objects::is_device(device))
}

/// The value of a property, or the error to return.
unsafe fn property(object: u32, address: Address, size: u32, qualifier: *const c_void) -> Result<Value, i32> {
    let address = unsafe { address.as_ref() }.ok_or(ILLEGAL)?;
    let uid = (address.mSelector == kAudioPlugInPropertyTranslateUIDToDevice
        && size as usize == size_of::<*const CFString>()
        && !qualifier.is_null())
    .then(|| unsafe { qualifier.cast::<*const CFString>().read_unaligned().as_ref() })
    .flatten()
    .map(|s| s.to_string());
    objects::get(object, address, uid.as_deref()).map_err(|e| match e {
        Failure::Object => kAudioHardwareBadObjectError,
        Failure::Property => kAudioHardwareUnknownPropertyError,
        Failure::Qualifier => kAudioHardwareBadPropertySizeError,
    })
}

unsafe extern "C" fn has_property(_: Driver, object: u32, _: libc::pid_t, address: Address) -> u8 {
    let result = unsafe { property(object, address, 0, std::ptr::null()) };
    // translating a UID exists, it just needs the UID
    matches!(result, Ok(_) | Err(kAudioHardwareBadPropertySizeError)) as u8
}

unsafe extern "C" fn is_property_settable(
    _: Driver,
    object: u32,
    _: libc::pid_t,
    address: Address,
    out: *mut u8,
) -> i32 {
    if out.is_null() {
        return ILLEGAL;
    }
    match unsafe { property(object, address, 0, std::ptr::null()) } {
        Ok(_) => unsafe { *out = objects::settable((*address).mSelector) as u8 },
        Err(kAudioHardwareBadPropertySizeError) => unsafe { *out = 0 },
        Err(e) => return e,
    }
    0
}

unsafe extern "C" fn get_property_data_size(
    _: Driver,
    object: u32,
    _: libc::pid_t,
    address: Address,
    qualifier_size: u32,
    qualifier: *const c_void,
    out: *mut u32,
) -> i32 {
    if out.is_null() {
        return ILLEGAL;
    }
    match unsafe { property(object, address, qualifier_size, qualifier) } {
        Ok(value) => unsafe { *out = value.size() as u32 },
        // the answer's size doesn't depend on which UID it is
        Err(kAudioHardwareBadPropertySizeError) => unsafe { *out = size_of::<AudioObjectID>() as u32 },
        Err(e) => return e,
    }
    0
}

unsafe extern "C" fn get_property_data(
    _: Driver,
    object: u32,
    process: libc::pid_t,
    address: Address,
    qualifier_size: u32,
    qualifier: *const c_void,
    size: u32,
    out_size: *mut u32,
    out: *mut c_void,
) -> i32 {
    if out_size.is_null() || out.is_null() {
        return ILLEGAL;
    }
    let as_default = !address.is_null() && objects::asked(object, unsafe { &*address }, process);
    let value = match unsafe { property(object, address, qualifier_size, qualifier) } {
        Ok(value) if as_default => objects::mixable(value),
        Ok(value) => value,
        Err(e) => return e,
    };
    let size = size as usize;
    let asked = || if size < 4 { 0.0 } else { unsafe { out.cast::<f32>().read_unaligned() } };
    let value = objects::converted(object, unsafe { (*address).mSelector }, asked).unwrap_or(value);
    let written = match value {
        Value::Text(text) => {
            if size < size_of::<*const CFString>() {
                return kAudioHardwareBadPropertySizeError;
            }
            // the caller releases it
            let text = CFRetained::into_raw(CFString::from_str(&text));
            unsafe { out.cast::<*const CFString>().write_unaligned(text.as_ptr()) };
            size_of::<*const CFString>()
        }
        Value::Bytes { bytes, element } => {
            // lists may be cut short, single values may not
            let fits = if bytes.is_empty() { 0 } else { size.min(bytes.len()) / element * element };
            if fits == 0 && !bytes.is_empty() {
                return kAudioHardwareBadPropertySizeError;
            }
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), fits) };
            fits
        }
    };
    unsafe { *out_size = written as u32 };
    0
}

/// Besides the list of cables, which sets the rate too, and volumes: a device has one rate and one format, so setting succeeds only for what is already set.
unsafe extern "C" fn set_property_data(
    _: Driver,
    object: u32,
    process: libc::pid_t,
    address: Address,
    _: u32,
    _: *const c_void,
    size: u32,
    data: *const c_void,
) -> i32 {
    let value = match unsafe { property(object, address, 0, std::ptr::null()) } {
        Ok(value) => value,
        Err(e) => return e,
    };
    let selector = unsafe { (*address).mSelector };
    if (object, selector) == (objects::PLUG_IN, objects::LIST) {
        if data.is_null() || size as usize != size_of::<*const CFString>() {
            return kAudioHardwareBadPropertySizeError;
        }
        let text = unsafe { data.cast::<*const CFString>().read_unaligned().as_ref() };
        return match text.and_then(|t| objects::parse(&t.to_string())) {
            Some(setup) => {
                host::set_owner(process);
                host::set(setup);
                0
            }
            None => ILLEGAL,
        };
    }
    let Value::Bytes { bytes, .. } = value else {
        return UNSUPPORTED;
    };
    if !objects::settable(selector) {
        return UNSUPPORTED;
    }
    if data.is_null() || size as usize != bytes.len() {
        return kAudioHardwareBadPropertySizeError;
    }
    let wanted = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), bytes.len()) };
    if let Some(changed) = wanted.try_into().ok().and_then(|to| objects::set_control(object, selector, to)) {
        host::control_changed(object, changed);
        return 0;
    }
    if objects::accepts(selector, &bytes, wanted) { 0 } else { kAudioDeviceUnsupportedFormatError }
}

extern "C" fn start_io(_: Driver, device: u32, _: u32) -> i32 {
    status(objects::count_running(device, true))
}
extern "C" fn stop_io(_: Driver, device: u32, _: u32) -> i32 {
    status(objects::count_running(device, false))
}

unsafe extern "C" fn get_zero_time_stamp(
    _: Driver,
    device: u32,
    _: u32,
    sample: *mut f64,
    host: *mut u64,
    seed: *mut u64,
) -> i32 {
    let Some((s, h, n)) = objects::zero_time_stamp(device) else {
        return kAudioHardwareBadObjectError;
    };
    if sample.is_null() || host.is_null() || seed.is_null() {
        return ILLEGAL;
    }
    unsafe {
        *sample = s;
        *host = h;
        *seed = n;
    }
    0
}

unsafe extern "C" fn will_do_io_operation(
    _: Driver,
    device: u32,
    _: u32,
    operation: u32,
    will: *mut u8,
    in_place: *mut u8,
) -> i32 {
    let Some((input, ..)) = objects::audio(device) else {
        return kAudioHardwareBadObjectError;
    };
    let does = operation == if input { READ } else { WRITE };
    unsafe {
        if !will.is_null() {
            *will = does as u8;
        }
        if !in_place.is_null() {
            *in_place = 1;
        }
    }
    0
}

extern "C" fn around_operation(_: Driver, device: u32, _: u32, _: u32, _: u32, _: *const CycleInfo) -> i32 {
    status(objects::is_device(device))
}

pub const READ: u32 = AudioServerPlugInIOOperation::ReadInput.0;
pub const WRITE: u32 = AudioServerPlugInIOOperation::WriteMix.0;

unsafe extern "C" fn do_io_operation(
    _: Driver,
    device: u32,
    stream: u32,
    client: u32,
    operation: u32,
    frames: u32,
    cycle: *const CycleInfo,
    buffer: *mut c_void,
    _: *mut c_void,
) -> i32 {
    let Some((input, pairs, ring)) = objects::audio(device) else {
        return kAudioHardwareBadObjectError;
    };
    if stream != device + 1 {
        return kAudioHardwareBadStreamError;
    }
    let (Some(cycle), false) = (unsafe { cycle.as_ref() }, buffer.is_null()) else {
        return ILLEGAL;
    };
    let audio = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<[f32; 2]>(), frames as usize * pairs) };
    match operation {
        READ if objects::is_shared(device) => {
            objects::read_shared(device, client, cycle.input.mSampleTime as i64, audio)
        }
        READ if input => ring.read(cycle.input.mSampleTime as i64, pairs, audio),
        WRITE if !input => ring.write(cycle.output.mSampleTime as i64, pairs, audio),
        _ => return UNSUPPORTED,
    }
    0
}

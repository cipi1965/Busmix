//! Finds the drivers that are installed, and calls them.

use crate::{BUSMIX, BufferInfo, Callbacks, ChannelInfo, LOOPBACK, OK, Vtable};
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, CoGetClassObject, IClassFactory, IClassFactory_Vtbl,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::*;
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, s, w};

type Result<T> = std::result::Result<T, String>;

/// A driver that's installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// As music programs show it
    pub name: String,
    pub id: u128,
    /// The driver's file, if the system knows it
    pub file: Option<String>,
}

fn text(key: HKEY, path: &str, value: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    let path = HSTRING::from(path);
    let to = Some(buffer.as_mut_ptr().cast());
    unsafe { RegGetValueW(key, &path, value, RRF_RT_REG_SZ, None, to, Some(&mut size)) }.ok().ok()?;
    let text = String::from_utf16_lossy(buffer.split(|c| *c == 0).next().unwrap_or_default());
    Some(text).filter(|t| !t.is_empty())
}

/// One that isn't installed: `BUSMIX_ASIO` can name its file. It must be the `loopback` example.
fn for_tests() -> Option<Entry> {
    let file = std::env::var("BUSMIX_ASIO").ok()?;
    Some(Entry { name: "Loopback".into(), id: LOOPBACK, file: Some(file) })
}

/// All but our own.
pub fn installed() -> Vec<Entry> {
    const LIST: &str = "SOFTWARE\\ASIO";
    let (mut key, mut found) = (HKEY::default(), vec![]);
    unsafe {
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(LIST), 0, KEY_READ, &mut key).is_err() {
            return vec![];
        }
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut length = name.len() as u32;
            let to = PWSTR(name.as_mut_ptr());
            if RegEnumKeyExW(key, i, to, &mut length, None, PWSTR::null(), None, None).is_err() {
                break;
            }
            let name = String::from_utf16_lossy(&name[..length as usize]);
            let Some(class) = text(key, &name, w!("CLSID")) else { continue };
            let Ok(id) = CLSIDFromString(&HSTRING::from(class.as_str())) else { continue };
            // music programs show this one if it's there
            let shown = text(key, &name, w!("Description")).unwrap_or(name);
            let file = text(HKEY_CLASSES_ROOT, &format!("CLSID\\{class}\\InprocServer32"), PCWSTR::null());
            found.push(Entry { name: shown, id: id.to_u128(), file });
        }
        let _ = RegCloseKey(key);
    }
    found.retain(|e| e.id != BUSMIX);
    found.extend(for_tests());
    found
}

#[repr(C)]
struct Object(*const Vtable<Object>);

/// A driver's object. All of it belongs to the thread that made it, except [`Driver::output_ready`].
pub struct Driver(*mut Object);

fn string<const N: usize>(fill: impl FnOnce(*mut c_char)) -> String {
    let mut text = [0u8; N];
    fill(text.as_mut_ptr().cast());
    text[N - 1] = 0;
    let text = CStr::from_bytes_until_nul(&text).unwrap_or_default();
    text.to_string_lossy().trim().to_owned()
}

fn check(call: &str, result: i32) -> Result<()> {
    match result {
        OK => Ok(()),
        crate::NOT_PRESENT => Err("not connected".into()),
        crate::NO_CLOCK => Err("the driver can't have this sample rate".into()),
        code => Err(format!("the driver's {call} failed ({code})")),
    }
}

macro_rules! call {
    ($driver:expr, $method:ident $(, $argument:expr)*) => {
        unsafe { ((*(*$driver.0).0).$method)($driver.0 $(, $argument)*) }
    };
}

/// Sizes a driver's buffers can have, in samples
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    pub least: i32,
    pub most: i32,
    pub best: i32,
    /// From one to the next, or -1 for powers of 2
    pub step: i32,
}

impl Driver {
    /// Loads an installed driver. The thread has to have COM, with an apartment of its own.
    pub fn new(id: u128) -> Result<Self> {
        if let Some(file) = for_tests().filter(|t| t.id == id).and_then(|t| t.file) {
            return Self::load(Path::new(&file), id);
        }
        let id = GUID::from_u128(id);
        let factory = unsafe { CoGetClassObject(&id, CLSCTX_INPROC_SERVER, None) };
        Self::make(factory.map_err(|e| format!("the driver can't be loaded: {}", e.message()))?, id)
    }
    /// Loads a driver from its file, installed or not.
    pub fn load(file: &Path, id: u128) -> Result<Self> {
        type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
        let id = GUID::from_u128(id);
        unsafe {
            let failed = |e: windows::core::Error| format!("{}: {}", file.display(), e.message());
            let library: HMODULE = LoadLibraryW(&HSTRING::from(file)).map_err(failed)?;
            let get = GetProcAddress(library, s!("DllGetClassObject")).ok_or("it isn't a driver")?;
            let get: GetClassObject = std::mem::transmute(get);
            let mut factory = std::ptr::null_mut();
            get(&id, &IClassFactory::IID, &mut factory).ok().map_err(failed)?;
            Self::make(IClassFactory::from_raw(factory), id)
        }
    }
    fn make(factory: IClassFactory, id: GUID) -> Result<Self> {
        let mut object = std::ptr::null_mut();
        // the driver's class is also the name of its interface
        let table: &IClassFactory_Vtbl = Interface::vtable(&factory);
        let made = unsafe { (table.CreateInstance)(factory.as_raw(), std::ptr::null_mut(), &id, &mut object) };
        made.ok().map_err(|e| format!("the driver can't be loaded: {}", e.message()))?;
        if object.is_null() { Err("the driver can't be loaded".into()) } else { Ok(Self(object.cast())) }
    }

    /// Connects to the device. Drivers put their own windows over this one.
    ///
    /// # Safety
    /// It's a window of this thread, or null.
    pub unsafe fn init(&self, window: *mut c_void) -> Result<()> {
        if call!(self, init, window) != 0 {
            return Ok(());
        }
        let why = string::<256>(|to| call!(self, error, to));
        Err(if why.is_empty() { "not connected".into() } else { why })
    }
    pub fn name(&self) -> String {
        string::<256>(|to| call!(self, name, to))
    }
    /// Inputs and outputs
    pub fn channels(&self) -> Result<[usize; 2]> {
        let mut count = [0; 2];
        let [inputs, outputs] = &mut count;
        check("getChannels", call!(self, channels, inputs, outputs))?;
        Ok(count.map(|c| c.max(0) as usize))
    }
    pub fn channel(&self, input: bool, channel: usize) -> Result<ChannelInfo> {
        let mut info = ChannelInfo { channel: channel as i32, input: input as i32, ..Default::default() };
        check("getChannelInfo", call!(self, channel_info, &mut info))?;
        Ok(info)
    }
    pub fn sizes(&self) -> Result<Sizes> {
        let mut s = Sizes::default();
        check("getBufferSize", call!(self, buffer_size, &mut s.least, &mut s.most, &mut s.best, &mut s.step))?;
        Ok(s)
    }
    pub fn rate(&self) -> Result<f64> {
        let mut rate = 0.0;
        check("getSampleRate", call!(self, rate, &mut rate))?;
        if rate > 0.0 { Ok(rate) } else { Err("the device has no clock".into()) }
    }
    /// Runs at this rate if the driver can, and otherwise at its own. Returns which it is.
    pub fn prefer_rate(&self, wanted: u32) -> Result<u32> {
        let now = || self.rate().map(|r| r.round() as u32);
        if now() != Ok(wanted) {
            let _ = self.set_rate(wanted as f64);
        }
        now()
    }
    /// Changes the rate, if the driver can.
    pub fn set_rate(&self, rate: f64) -> Result<()> {
        check("canSampleRate", call!(self, can_rate, rate))?;
        check("setSampleRate", call!(self, set_rate, rate))
    }
    /// Input and output, in samples
    pub fn latencies(&self) -> Result<[i32; 2]> {
        let mut latencies = [0; 2];
        let [input, output] = &mut latencies;
        check("getLatencies", call!(self, latencies, input, output))?;
        Ok(latencies)
    }
    /// # Safety
    /// The callbacks stay where they are until the buffers are gone.
    pub unsafe fn create_buffers(
        &self,
        channels: &mut [BufferInfo],
        size: i32,
        callbacks: *const Callbacks,
    ) -> Result<()> {
        let count = channels.len() as i32;
        check("createBuffers", call!(self, create_buffers, channels.as_mut_ptr(), count, size, callbacks))
    }
    pub fn dispose_buffers(&self) {
        call!(self, dispose_buffers);
    }
    pub fn start(&self) -> Result<()> {
        check("start", call!(self, start))
    }
    pub fn stop(&self) {
        call!(self, stop);
    }
    /// Shows the maker's own settings.
    pub fn panel(&self) {
        call!(self, panel);
    }
    /// Says that all outputs are written. Returns whether the driver wants to know.
    pub fn output_ready(&self) -> bool {
        call!(self, output_ready) == OK
    }
    /// For [`Driver::output_ready`] on another thread, while this one is there.
    ///
    /// # Safety
    /// It's gone before this one is.
    pub unsafe fn alias(&self) -> std::mem::ManuallyDrop<Self> {
        std::mem::ManuallyDrop::new(Self(self.0))
    }
}

// drivers expect it from the thread they call back on
unsafe impl Send for Driver {}
unsafe impl Sync for Driver {}

impl Drop for Driver {
    fn drop(&mut self) {
        call!(self, release);
    }
}

impl Sizes {
    /// The allowed size nearest to this one.
    pub fn nearest(&self, wanted: i32) -> i32 {
        if self.least >= self.most {
            return self.best;
        }
        let wanted = wanted.clamp(self.least, self.most);
        let all: Vec<i32> = if self.step > 0 {
            let steps = (wanted - self.least) / self.step;
            [steps, steps + 1].map(|s| self.least + s * self.step).into()
        } else if self.least > 0 {
            std::iter::successors(Some(self.least), |s| s.checked_mul(2)).take_while(|s| *s <= self.most).collect()
        } else {
            vec![]
        };
        let near = all.into_iter().filter(|s| *s <= self.most).min_by_key(|s| s.abs_diff(wanted));
        near.unwrap_or(self.best)
    }
}

#[cfg(test)]
mod tests {
    use super::Sizes;

    #[test]
    fn sizes_are_what_the_driver_allows() {
        let powers = Sizes { least: 64, most: 1024, best: 256, step: -1 };
        assert_eq!([1, 100, 480, 5000].map(|w| powers.nearest(w)), [64, 128, 512, 1024]);
        let steps = Sizes { least: 48, most: 480, best: 96, step: 48 };
        assert_eq!([1, 100, 128, 256, 480].map(|w| steps.nearest(w)), [48, 96, 144, 240, 480]);
        let fixed = Sizes { least: 256, most: 256, best: 256, step: 0 };
        assert_eq!(fixed.nearest(128), 256);
        assert_eq!(Sizes { least: 64, most: 2048, best: 512, step: 0 }.nearest(480), 512);
    }
}

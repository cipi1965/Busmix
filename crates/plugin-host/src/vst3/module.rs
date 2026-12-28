//! Files with plugins. Once loaded they stay: many plugins crash when their file is let go.

use busmix_plugin_link::Result;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use vst3::ComPtr;
use vst3::Steinberg::IPluginFactory;

type GetFactory = unsafe extern "system" fn() -> *mut IPluginFactory;

thread_local!(static MODULES: RefCell<HashMap<String, ComPtr<IPluginFactory>>> = RefCell::default());

pub fn load(path: &str) -> Result<ComPtr<IPluginFactory>> {
    if let Some(factory) = MODULES.with_borrow(|m| m.get(path).cloned()) {
        return Ok(factory);
    }
    if !std::path::Path::new(path).exists() {
        return Err("it isn't on this computer".into());
    }
    let get = system::load(path)?;
    let factory = unsafe {
        let get: GetFactory = std::mem::transmute::<*const c_void, GetFactory>(get);
        ComPtr::from_raw(get()).ok_or("there are no plugins in it")?
    };
    MODULES.with_borrow_mut(|m| m.insert(path.into(), factory.clone()));
    Ok(factory)
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use objc2_core_foundation::{CFBundle, CFRetained, CFString, CFURL, CFURLPathStyle};

    pub fn load(path: &str) -> Result<*const c_void> {
        let url = CFURL::with_file_system_path(
            None,
            Some(&CFString::from_str(path)),
            CFURLPathStyle::CFURLPOSIXPathStyle,
            true,
        );
        let bundle = CFBundle::new(None, url.as_deref()).ok_or("it isn't a plugin")?;
        unsafe {
            let mut error = std::ptr::null_mut();
            if !bundle.load_executable_and_return_error(&mut error) {
                let error = std::ptr::NonNull::new(error).map(|e| CFRetained::from_raw(e));
                // NSExecutableArchitectureMismatchError
                return Err(match error {
                    Some(e) if e.code() == 3585 => "made for Intel Macs only".into(),
                    Some(e) => e.description().map_or(String::new(), |d| d.to_string()),
                    None => "it can't be loaded".into(),
                });
            }
            let function = |name: &str| bundle.function_pointer_for_name(Some(&CFString::from_str(name)));
            let entry = function("bundleEntry");
            let get = function("GetPluginFactory");
            if get.is_null() {
                return Err("it isn't a VST3 plugin".into());
            }
            if !entry.is_null() {
                let entry: extern "C" fn(*const CFBundle) -> bool = std::mem::transmute(entry);
                if !entry(&*bundle) {
                    return Err("it doesn't start".into());
                }
            }
            // it stays
            std::mem::forget(bundle);
            Ok(get.cast())
        }
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::path::{Path, PathBuf};
    use windows::Win32::System::LibraryLoader::*;
    use windows::core::{HSTRING, s};

    pub fn load(path: &str) -> Result<*const c_void> {
        let file = Path::new(path);
        // a folder with one for each kind of computer, or just the file
        let file: PathBuf = if file.is_dir() {
            let kind = if cfg!(target_arch = "aarch64") { "arm64-win" } else { "x86_64-win" };
            file.join("Contents").join(kind).join(file.file_name().unwrap_or_default())
        } else {
            file.into()
        };
        if !file.exists() {
            return Err("made for another kind of computer".into());
        }
        unsafe {
            let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
            let module = LoadLibraryExW(&HSTRING::from(file.as_path()), None, flags);
            let module = module.map_err(|e| match e.code().0 as u32 & 0xffff {
                193 => "made for another kind of computer".into(),
                _ => format!("it can't be loaded: {}", e.message()),
            })?;
            let get = GetProcAddress(module, s!("GetPluginFactory")).ok_or("it isn't a VST3 plugin")?;
            if let Some(entry) = GetProcAddress(module, s!("InitDll")) {
                let entry: unsafe extern "system" fn() -> bool = std::mem::transmute(entry);
                if !entry() {
                    return Err("it doesn't start".into());
                }
            }
            Ok(get as *const c_void)
        }
    }
}

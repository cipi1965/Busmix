//! What Windows wants of a library with a COM class, and how it's installed.

use crate::device;
use busmix_asio::BUSMIX;
use std::ffi::c_void;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Vtbl};
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Registry::*;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, w};

const ID: GUID = GUID::from_u128(BUSMIX);

#[repr(transparent)]
struct Factory(&'static IClassFactory_Vtbl);
static FACTORY: Factory = Factory(&IClassFactory_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: query, AddRef: keep, Release: keep },
    CreateInstance: create,
    LockServer: lock,
});

unsafe extern "system" fn query(this: *mut c_void, id: *const GUID, to: *mut *mut c_void) -> HRESULT {
    let known = unsafe { *id == IClassFactory::IID || *id == IUnknown::IID };
    unsafe { *to = if known { this } else { std::ptr::null_mut() } };
    if known { S_OK } else { E_NOINTERFACE }
}
/// There's one, as long as the library is there.
unsafe extern "system" fn keep(_: *mut c_void) -> u32 {
    1
}
unsafe extern "system" fn create(_: *mut c_void, outer: *mut c_void, id: *const GUID, to: *mut *mut c_void) -> HRESULT {
    unsafe {
        *to = std::ptr::null_mut();
        if !outer.is_null() {
            return CLASS_E_NOAGGREGATION;
        }
        if *id != ID && *id != IUnknown::IID {
            return E_NOINTERFACE;
        }
        *to = device::create().cast();
    }
    S_OK
}
unsafe extern "system" fn lock(_: *mut c_void, _: BOOL) -> HRESULT {
    S_OK
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(class: *const GUID, id: *const GUID, to: *mut *mut c_void) -> HRESULT {
    unsafe {
        *to = std::ptr::null_mut();
        if *class != ID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        query((&raw const FACTORY).cast_mut().cast(), id, to)
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if device::any() { S_FALSE } else { S_OK }
}

fn set(path: &str, name: PCWSTR, value: &str) -> windows::core::Result<()> {
    let text: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let data = Some(text.as_ptr().cast());
    let size = size_of_val(&text[..]) as u32;
    unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, &HSTRING::from(path), name, REG_SZ.0, data, size) }.ok()
}

/// This library's own file.
fn file() -> windows::core::Result<String> {
    let (mut library, mut path) = (HMODULE::default(), [0u16; 1024]);
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let inside = PCWSTR((&raw const FACTORY).cast());
    unsafe { GetModuleHandleExW(flags, inside, &mut library) }?;
    let length = unsafe { GetModuleFileNameW(library, &mut path) } as usize;
    Ok(String::from_utf16_lossy(&path[..length]))
}

const DEVICE: &str = "SOFTWARE\\ASIO\\Busmix";
fn class() -> String {
    format!("SOFTWARE\\Classes\\CLSID\\{{{ID:?}}}")
}

fn install() -> windows::core::Result<()> {
    let server = format!("{}\\InprocServer32", class());
    set(&class(), PCWSTR::null(), "Busmix")?;
    set(&server, PCWSTR::null(), &file()?)?;
    set(&server, w!("ThreadingModel"), "Apartment")?;
    set(DEVICE, w!("CLSID"), &format!("{{{ID:?}}}"))?;
    set(DEVICE, w!("Description"), "Busmix")
}

#[unsafe(no_mangle)]
extern "system" fn DllRegisterServer() -> HRESULT {
    match install() {
        Ok(()) => S_OK,
        Err(e) => {
            // half of it is of no use
            let _ = DllUnregisterServer();
            e.code()
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllUnregisterServer() -> HRESULT {
    let remove = |path: &str| unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(path)) };
    for result in [remove(DEVICE), remove(&class())] {
        if result != ERROR_FILE_NOT_FOUND && result.is_err() {
            return result.to_hresult();
        }
    }
    S_OK
}

//! What a host has to offer to plugins.

use crate::gui::Window;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::rc::Weak;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComWrapper};

pub struct Host;

impl Class for Host {
    type Interfaces = (IHostApplication, IPlugInterfaceSupport);
}

/// What of a plugin is used here.
impl IPlugInterfaceSupportTrait for Host {
    unsafe fn isPlugInterfaceSupported(&self, id: *const TUID) -> tresult {
        let ours = [IComponent_iid, IAudioProcessor_iid, IEditController_iid, IConnectionPoint_iid, IPlugView_iid];
        let used = !id.is_null() && ours.contains(unsafe { &*id });
        if used { kResultTrue } else { kResultFalse }
    }
}

fn same(id: *mut TUID, wanted: &TUID) -> bool {
    !id.is_null() && unsafe { *id == *wanted }
}

impl IHostApplicationTrait for Host {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        let Some(name) = (unsafe { name.as_mut() }) else { return kInvalidArgument };
        name.fill(0);
        name.iter_mut().zip("Busmix".encode_utf16()).for_each(|(to, c)| *to = c as _);
        kResultOk
    }
    unsafe fn createInstance(&self, class: *mut TUID, interface: *mut TUID, object: *mut *mut c_void) -> tresult {
        unsafe {
            let made = if same(class, &IMessage_iid) && same(interface, &IMessage_iid) {
                ComWrapper::new(Message::default()).to_com_ptr::<IMessage>().map(|p| p.into_raw().cast())
            } else if same(class, &IAttributeList_iid) && same(interface, &IAttributeList_iid) {
                ComWrapper::new(Attributes::default()).to_com_ptr::<IAttributeList>().map(|p| p.into_raw().cast())
            } else {
                None
            };
            if object.is_null() {
                return kInvalidArgument;
            }
            *object = made.unwrap_or(std::ptr::null_mut());
            if made.is_some() { kResultOk } else { kNoInterface }
        }
    }
}

struct Message {
    id: RefCell<CString>,
    attributes: ComWrapper<Attributes>,
}
impl Default for Message {
    fn default() -> Self {
        Self { id: RefCell::default(), attributes: ComWrapper::new(Attributes::default()) }
    }
}
impl Class for Message {
    type Interfaces = (IMessage,);
}
impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.borrow().as_ptr()
    }
    unsafe fn setMessageID(&self, id: FIDString) {
        if !id.is_null() {
            *self.id.borrow_mut() = unsafe { CStr::from_ptr(id) }.to_owned();
        }
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // not counted, as plugins expect
        self.attributes.as_com_ref::<IAttributeList>().map_or(std::ptr::null_mut(), |a| a.as_ptr())
    }
}

enum Value {
    Int(i64),
    Float(f64),
    Text(Vec<TChar>),
    Binary(Box<[u8]>),
}
#[derive(Default)]
struct Attributes(RefCell<HashMap<CString, Value>>);

impl Attributes {
    fn set(&self, id: IAttributeList_::AttrID, value: Value) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        self.0.borrow_mut().insert(unsafe { CStr::from_ptr(id) }.to_owned(), value);
        kResultOk
    }
    fn get(&self, id: IAttributeList_::AttrID, give: impl FnOnce(&Value) -> bool) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        let found = self.0.borrow().get(unsafe { CStr::from_ptr(id) }).is_some_and(give);
        if found { kResultOk } else { kResultFalse }
    }
}
impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}
impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: IAttributeList_::AttrID, value: int64) -> tresult {
        self.set(id, Value::Int(value))
    }
    unsafe fn getInt(&self, id: IAttributeList_::AttrID, value: *mut int64) -> tresult {
        self.get(id, |v| {
            let Value::Int(v) = v else { return false };
            unsafe { value.write(*v) };
            true
        })
    }
    unsafe fn setFloat(&self, id: IAttributeList_::AttrID, value: f64) -> tresult {
        self.set(id, Value::Float(value))
    }
    unsafe fn getFloat(&self, id: IAttributeList_::AttrID, value: *mut f64) -> tresult {
        self.get(id, |v| {
            let Value::Float(v) = v else { return false };
            unsafe { value.write(*v) };
            true
        })
    }
    unsafe fn setString(&self, id: IAttributeList_::AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let length = (0..).take_while(|i| unsafe { *string.add(*i) } != 0).count();
        self.set(id, Value::Text(unsafe { std::slice::from_raw_parts(string, length + 1) }.to_vec()))
    }
    unsafe fn getString(&self, id: IAttributeList_::AttrID, string: *mut TChar, bytes: uint32) -> tresult {
        self.get(id, |v| {
            let (Value::Text(text), room) = (v, bytes as usize / 2) else { return false };
            if room == 0 {
                return false;
            }
            let length = text.len().min(room);
            unsafe {
                string.copy_from_nonoverlapping(text.as_ptr(), length);
                *string.add(length - 1) = 0;
            }
            true
        })
    }
    unsafe fn setBinary(&self, id: IAttributeList_::AttrID, data: *const c_void, bytes: uint32) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), bytes as usize) };
        self.set(id, Value::Binary(data.into()))
    }
    unsafe fn getBinary(&self, id: IAttributeList_::AttrID, data: *mut *const c_void, bytes: *mut uint32) -> tresult {
        self.get(id, |v| {
            let Value::Binary(binary) = v else { return false };
            unsafe {
                *data = binary.as_ptr().cast();
                *bytes = binary.len() as u32;
            }
            true
        })
    }
}

/// Settings that are read or written.
pub struct Stream {
    data: RefCell<Vec<u8>>,
    at: Cell<usize>,
}
impl Stream {
    pub fn new(data: Vec<u8>) -> Self {
        Self { data: RefCell::new(data), at: Cell::new(0) }
    }
    pub fn take(&self) -> Vec<u8> {
        self.data.take()
    }
}
impl Class for Stream {
    type Interfaces = (IBStream,);
}
impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, bytes: int32, read: *mut int32) -> tresult {
        let data = self.data.borrow();
        let rest = &data[self.at.get().min(data.len())..];
        let n = rest.len().min(bytes.max(0) as usize);
        unsafe {
            buffer.cast::<u8>().copy_from_nonoverlapping(rest.as_ptr(), n);
            if !read.is_null() {
                *read = n as i32;
            }
        }
        self.at.set(self.at.get() + n);
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, bytes: int32, written: *mut int32) -> tresult {
        if bytes < 0 || (buffer.is_null() && bytes > 0) {
            return kInvalidArgument;
        }
        let mut data = self.data.borrow_mut();
        let (at, n) = (self.at.get(), bytes as usize);
        if n > 0 {
            if data.len() < at + n {
                data.resize(at + n, 0);
            }
            data[at..at + n].copy_from_slice(unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), n) });
        }
        self.at.set(at + n);
        if !written.is_null() {
            unsafe { *written = bytes };
        }
        kResultOk
    }
    unsafe fn seek(&self, position: int64, mode: int32, result: *mut int64) -> tresult {
        #![allow(non_upper_case_globals)]
        use IBStream_::IStreamSeekMode_::*;
        let from = match mode as DefaultMode {
            kIBSeekSet => 0,
            kIBSeekCur => self.at.get() as i64,
            kIBSeekEnd => self.data.borrow().len() as i64,
            _ => return kInvalidArgument,
        };
        let Ok(at) = usize::try_from(from.saturating_add(position)) else { return kInvalidArgument };
        self.at.set(at);
        if !result.is_null() {
            unsafe { *result = at as i64 };
        }
        kResultOk
    }
    unsafe fn tell(&self, position: *mut int64) -> tresult {
        unsafe { *position = self.at.get() as i64 };
        kResultOk
    }
}
type DefaultMode = IBStream_::IStreamSeekMode;

/// What a plugin has asked for.
#[derive(Default)]
pub struct Wishes {
    pub restart: AtomicBool,
}

/// Gets what is changed in a plugin's window.
pub struct Handler {
    wishes: Arc<Wishes>,
    edits: RefCell<rtrb::Producer<(ParamID, ParamValue)>>,
}
impl Handler {
    pub fn new(wishes: Arc<Wishes>, edits: rtrb::Producer<(ParamID, ParamValue)>) -> Self {
        Self { wishes, edits: RefCell::new(edits) }
    }
}
impl Class for Handler {
    type Interfaces = (IComponentHandler, IComponentHandler2);
}
impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        if let Ok(mut edits) = self.edits.try_borrow_mut() {
            let _ = edits.push((id, value));
        }
        kResultOk
    }
    unsafe fn endEdit(&self, _: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        use RestartFlags_::*;
        if flags as u32 & (kReloadComponent | kIoChanged | kLatencyChanged) as u32 != 0 {
            self.wishes.restart.store(true, Relaxed);
        }
        kResultOk
    }
}
impl IComponentHandler2Trait for Handler {
    unsafe fn setDirty(&self, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn requestOpenEditor(&self, _: FIDString) -> tresult {
        kNotImplemented
    }
    unsafe fn startGroupEdit(&self) -> tresult {
        kResultOk
    }
    unsafe fn finishGroupEdit(&self) -> tresult {
        kResultOk
    }
}

/// Lets a plugin change the size of its window.
pub struct PlugFrame(pub Weak<Window>);
impl Class for PlugFrame {
    type Interfaces = (IPlugFrame,);
}
impl IPlugFrameTrait for PlugFrame {
    unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> tresult {
        let (Some(window), Some(rect)) = (self.0.upgrade(), unsafe { size.as_mut() }) else { return kInvalidArgument };
        window.resize(super::size_of_view(rect));
        if let Some(view) = unsafe { vst3::ComRef::from_raw(view) } {
            unsafe { view.onSize(rect) };
        }
        kResultOk
    }
}

/// Parameters that change in one block, each once. Nothing is allocated after it's made.
pub struct Changes {
    queues: Vec<ComWrapper<Queue>>,
    used: Cell<usize>,
}
pub struct Queue {
    id: Cell<ParamID>,
    value: Cell<Option<ParamValue>>,
}

impl Changes {
    const MOST: usize = 128;

    pub fn new() -> Self {
        let queue = |_| ComWrapper::new(Queue { id: Cell::new(0), value: Cell::new(None) });
        Self { queues: (0..Self::MOST).map(queue).collect(), used: Cell::new(0) }
    }
    pub fn clear(&self) {
        self.used.set(0);
    }
    fn place(&self, id: ParamID) -> Option<usize> {
        let used = self.used.get();
        if let Some(i) = self.queues[..used].iter().position(|q| q.id.get() == id) {
            return Some(i);
        }
        let queue = self.queues.get(used)?;
        queue.id.set(id);
        queue.value.set(None);
        self.used.set(used + 1);
        Some(used)
    }
    /// False if there's no room.
    pub fn set(&self, id: ParamID, value: ParamValue) -> bool {
        self.place(id).map(|i| self.queues[i].value.set(Some(value))).is_some()
    }
    pub fn each(&self, mut give: impl FnMut(ParamID, ParamValue)) {
        for queue in &self.queues[..self.used.get()] {
            queue.value.get().iter().for_each(|v| give(queue.id.get(), *v));
        }
    }
    fn pointer(&self, i: usize) -> *mut IParamValueQueue {
        let queue = self.queues[..self.used.get()].get(i).and_then(|q| q.as_com_ref::<IParamValueQueue>());
        queue.map_or(std::ptr::null_mut(), |q| q.as_ptr())
    }
}
impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}
impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.used.get() as i32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        self.pointer(index as usize)
    }
    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        let Some(i) = unsafe { id.as_ref() }.and_then(|id| self.place(*id)) else { return std::ptr::null_mut() };
        if !index.is_null() {
            unsafe { *index = i as i32 };
        }
        self.pointer(i)
    }
}
impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}
impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.value.get().is_some() as i32
    }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let Some(point) = self.value.get().filter(|_| index == 0) else { return kInvalidArgument };
        unsafe {
            *offset = 0;
            *value = point;
        }
        kResultOk
    }
    unsafe fn addPoint(&self, _: int32, value: ParamValue, index: *mut int32) -> tresult {
        // the last one is what's shown
        self.value.set(Some(value));
        if !index.is_null() {
            unsafe { *index = 0 };
        }
        kResultOk
    }
}

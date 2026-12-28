//! Audio Units, of both versions, through Apple's newer interface.

use crate::gui::{Content, Size, Window};
use crate::plugin::{Instance, MOST_FRAMES, Process, Processor};
use block2::{DynBlock, RcBlock};
use busmix_engine::Frame;
use busmix_plugin_link::{Kind, Plugin, Result};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView, NSViewController};
use objc2_audio_toolbox::*;
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp, AudioTimeStampFlags};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{
    NSDate, NSDictionary, NSError, NSPoint, NSPropertyListFormat, NSPropertyListSerialization, NSRect, NSRunLoop,
    NSSize, NSString,
};
use std::cell::UnsafeCell;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreAudioKit", kind = "framework")]
unsafe extern "C" {}

const WAIT: Duration = Duration::from_secs(20);

fn code(text: &str) -> Option<u32> {
    Some(u32::from_be_bytes(text.as_bytes().try_into().ok()?))
}
fn letters(code: u32) -> String {
    code.to_be_bytes().iter().map(|b| *b as char).collect()
}
fn description(id: &str) -> Option<AudioComponentDescription> {
    let mut codes = id.split(':').map(code);
    Some(AudioComponentDescription {
        componentType: codes.next()??,
        componentSubType: codes.next()??,
        componentManufacturer: codes.next()??,
        componentFlags: 0,
        componentFlagsMask: 0,
    })
}

/// All effects the system knows. Their IDs are the three codes they are known by.
pub fn all() -> Vec<Plugin> {
    let mut found = vec![];
    for kind in [kAudioUnitType_Effect, kAudioUnitType_MusicEffect] {
        let wanted = AudioComponentDescription {
            componentType: kind,
            componentSubType: 0,
            componentManufacturer: 0,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        let mut component: AudioComponent = std::ptr::null_mut();
        loop {
            component = unsafe { AudioComponentFindNext(component, NonNull::from(&wanted)) };
            let Some(this) = NonNull::new(component) else { break };
            let mut is = wanted;
            let mut name: *const CFString = std::ptr::null();
            unsafe {
                AudioComponentGetDescription(this.as_ptr(), NonNull::from(&mut is));
                AudioComponentCopyName(this.as_ptr(), NonNull::from(&mut name));
            }
            let Some(name) = NonNull::new(name.cast_mut()) else { continue };
            let name = unsafe { CFRetained::from_raw(name) }.to_string();
            // by custom, the maker comes first
            let (maker, name) = name.split_once(':').map_or(("", &*name), |(m, n)| (m.trim(), n.trim()));
            let id = [is.componentType, is.componentSubType, is.componentManufacturer].map(letters).join(":");
            if !id.is_ascii() || id.chars().any(char::is_control) {
                continue;
            }
            let (name, maker) = (name.to_owned(), maker.to_owned());
            let mut version = 0;
            unsafe { AudioComponentGetVersion(this.as_ptr(), NonNull::from(&mut version)) };
            let (path, version) = (String::new(), version.to_string());
            found.push(Plugin { kind: Kind::AudioUnit, id, name, maker, path, version });
        }
    }
    found
}

/// Waits for an answer that may need the main thread to go on.
fn wait_for<T>(answer: &Receiver<T>) -> Option<T> {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if let Ok(answer) = answer.try_recv() {
            return Some(answer);
        }
        autoreleasepool(|_| NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.005)));
    }
    None
}

/// Takes an object from one thread to another, which only one of them uses.
struct Moved<T>(T);
unsafe impl<T> Send for Moved<T> {}

fn why(error: Option<&NSError>) -> String {
    error.map_or("it can't be started".into(), |e| format!("it can't be started: {}", e.localizedDescription()))
}

struct Unit {
    key: u64,
    unit: Retained<AUAudioUnit>,
    processor: Arc<Processor>,
    rate: u32,
    window: Option<(Window, Retained<NSViewController>)>,
}

pub fn load(key: u64, plugin: &Plugin, rate: u32, state: Option<&[u8]>) -> Result<Box<dyn Instance>> {
    let description = description(&plugin.id).ok_or("its ID isn't one of an Audio Unit")?;
    let component = unsafe { AudioComponentFindNext(std::ptr::null_mut(), NonNull::from(&description)) };
    if component.is_null() {
        return Err("it isn't on this computer".into());
    }
    let (answered, answer) = channel();
    let done = RcBlock::new(move |unit: *mut AUAudioUnit, error: *mut NSError| {
        let result = unsafe { Retained::retain(unit) }.ok_or_else(|| why(unsafe { error.as_ref() }));
        let _ = answered.send(Moved(result));
    });
    unsafe {
        AUAudioUnit::instantiateWithComponentDescription_options_completionHandler(
            description,
            AudioComponentInstantiationOptions::empty(),
            &done,
        )
    };
    let unit = wait_for(&answer).ok_or("it doesn't answer")?.0?;
    unsafe {
        let format: Option<Retained<AnyObject>> = {
            let format: *mut AnyObject = msg_send![class!(AVAudioFormat), alloc];
            let format: *mut AnyObject =
                msg_send![format, initStandardFormatWithSampleRate: rate as f64, channels: 2u32];
            Retained::from_raw(format)
        };
        let format = format.ok_or("there's no such sample rate")?;
        for buses in [unit.inputBusses(), unit.outputBusses()] {
            if buses.count() == 0 {
                return Err("it isn't an effect".into());
            }
            let bus = buses.objectAtIndexedSubscript(0);
            let mut error: *mut NSError = std::ptr::null_mut();
            let set: bool = msg_send![&*bus, setFormat: &*format, error: &mut error];
            if !set {
                return Err(format!("it doesn't work in stereo at {} kHz", rate as f64 / 1000.0));
            }
            bus.setEnabled(true);
        }
        unit.setMaximumFramesToRender(MOST_FRAMES as u32);
        if let Some(state) = state.and_then(read_state) {
            unit.setFullState(Some(&state));
        }
        unit.allocateRenderResourcesAndReturnError().map_err(|e| why(Some(&e)))?;
    }
    let render = unsafe { RcBlock::copy(unit.renderBlock()) }.ok_or("it can't be started")?;
    let processor = Processor::new(Rendering::new(render));
    Ok(Box::new(Unit { key, unit, processor, rate, window: None }))
}

type State = NSDictionary<NSString, AnyObject>;

fn read_state(data: &[u8]) -> Option<Retained<State>> {
    let data = objc2_foundation::NSData::with_bytes(data);
    let options = objc2_foundation::NSPropertyListMutabilityOptions(0);
    let list = unsafe {
        NSPropertyListSerialization::propertyListWithData_options_format_error(&data, options, std::ptr::null_mut())
    };
    let list = list.ok()?.downcast::<NSDictionary>().ok()?;
    // Audio Units check what's in it themselves
    Some(unsafe { Retained::cast_unchecked(list) })
}

struct Fills(Retained<NSView>);
impl Content for Fills {}

impl Instance for Unit {
    fn processor(&self) -> Arc<Processor> {
        self.processor.clone()
    }
    fn delay(&self) -> u32 {
        (unsafe { self.unit.latency() } * self.rate as f64).round().clamp(0.0, 10.0 * self.rate as f64) as u32
    }
    fn state(&mut self) -> Option<Vec<u8>> {
        autoreleasepool(|_| {
            let state = unsafe { self.unit.fullState() }?;
            let format = NSPropertyListFormat::BinaryFormat_v1_0;
            let data =
                unsafe { NSPropertyListSerialization::dataWithPropertyList_format_options_error(&state, format, 0) };
            Some(data.ok()?.to_vec())
        })
    }
    fn open(&mut self, title: &str) -> bool {
        if self.window.is_none() {
            let (answered, answer) = channel();
            let done = RcBlock::new(move |controller: *mut NSViewController| {
                let _ = answered.send(Moved(unsafe { Retained::retain(controller) }));
            });
            unsafe {
                let () = msg_send![&*self.unit, requestViewControllerWithCompletionHandler: &*done];
            }
            let Some(controller) = wait_for(&answer).and_then(|c| c.0).or_else(|| self.plain_view()) else {
                return false;
            };
            let view = controller.view();
            let size = [controller.preferredContentSize(), view.frame().size, view.fittingSize()]
                .into_iter()
                .find(|s| s.width >= 20.0 && s.height >= 20.0)
                .unwrap_or(NSSize::new(480.0, 320.0));
            let resizable = view
                .autoresizingMask()
                .intersects(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
            let content = Rc::new(Fills(view.clone()));
            let size = Size { width: size.width, height: size.height };
            let window = Window::new(self.key, title, size, resizable, content.clone());
            if let Some(parent) = window.window().contentView() {
                content.0.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(size.width, size.height)));
                parent.addSubview(&content.0);
            }
            self.window = Some((window, controller));
        }
        self.window.iter().for_each(|(window, _)| window.show());
        true
    }
    fn has_window(&self) -> bool {
        self.window.is_some()
    }
    /// The unit may give its view a new size.
    fn refresh(&mut self) {
        let Some((window, controller)) = &self.window else { return };
        let (view, parent) = (controller.view(), window.window().contentView());
        let resizes = !view.autoresizingMask().is_empty();
        let (size, now) = (view.frame().size, parent.map_or(NSSize::ZERO, |p| p.frame().size));
        if !resizes && size != now && size.width >= 20.0 && size.height >= 20.0 {
            window.resize(Size { width: size.width, height: size.height });
            view.setFrameOrigin(NSPoint::ZERO);
        }
    }
    fn close(&mut self) {
        if let Some((window, controller)) = self.window.take() {
            controller.view().removeFromSuperview();
            drop(window);
        }
    }
    fn set_title(&mut self, title: &str) {
        self.window.iter().for_each(|(window, _)| window.set_title(title));
    }
}

impl Unit {
    /// Sliders for all parameters, for units without a view.
    fn plain_view(&self) -> Option<Retained<NSViewController>> {
        unsafe {
            let controller: *mut AnyObject = msg_send![class!(AUGenericViewController), alloc];
            let controller: *mut AnyObject = msg_send![controller, init];
            let controller = Retained::from_raw(controller)?;
            let () = msg_send![&*controller, setAuAudioUnit: &*self.unit];
            Some(Retained::cast_unchecked(controller))
        }
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        self.close();
        unsafe { self.unit.deallocateRenderResources() };
    }
}

type Render = dyn Fn(
    NonNull<AudioUnitRenderActionFlags>,
    NonNull<AudioTimeStamp>,
    u32,
    isize,
    NonNull<AudioBufferList>,
    AURenderPullInputBlock,
) -> i32;
type Pull =
    dyn Fn(NonNull<AudioUnitRenderActionFlags>, NonNull<AudioTimeStamp>, u32, isize, NonNull<AudioBufferList>) -> i32;

/// An `AudioBufferList` with a channel in each buffer
#[repr(C)]
struct Stereo {
    count: u32,
    buffers: [AudioBuffer; 2],
}

struct Channels(UnsafeCell<[Box<[f32]>; 2]>);

struct Rendering {
    render: RcBlock<Render>,
    pull: RcBlock<Pull>,
    input: Rc<Channels>,
    output: [Box<[f32]>; 2],
    time: f64,
}

// made in the main thread, and used in only one after that
unsafe impl Send for Rendering {}

fn silence() -> [Box<[f32]>; 2] {
    [(); 2].map(|()| vec![0.0; MOST_FRAMES].into())
}

impl Rendering {
    fn new(render: RcBlock<Render>) -> Self {
        let input = Rc::new(Channels(UnsafeCell::new(silence())));
        let gives = input.clone();
        let pull = RcBlock::new(
            move |_: NonNull<AudioUnitRenderActionFlags>,
                  _: NonNull<AudioTimeStamp>,
                  frames: u32,
                  bus: isize,
                  list: NonNull<AudioBufferList>|
                  -> i32 {
                let frames = (frames as usize).min(MOST_FRAMES);
                unsafe {
                    let count = (*list.as_ptr()).mNumberBuffers as usize;
                    let buffers = (&raw mut (*list.as_ptr()).mBuffers).cast::<AudioBuffer>();
                    for channel in 0..count {
                        let buffer = &mut *buffers.add(channel);
                        let from = (*gives.0.get())[channel.min(1)].as_mut_ptr();
                        if bus == 0 && buffer.mData.is_null() {
                            buffer.mData = from.cast();
                        } else if buffer.mData.is_null() {
                            return kAudioUnitErr_NoConnection;
                        } else if bus == 0 {
                            std::ptr::copy(from, buffer.mData.cast(), frames);
                        } else {
                            buffer.mData.cast::<f32>().write_bytes(0, frames);
                        }
                    }
                }
                0
            },
        );
        Self { render, pull, input, output: silence(), time: 0.0 }
    }
}

impl Process for Rendering {
    fn run(&mut self, audio: &mut [Frame]) {
        let frames = audio.len();
        // the unit isn't running now
        let input = unsafe { &mut *self.input.0.get() };
        for (i, frame) in audio.iter().enumerate() {
            (input[0][i], input[1][i]) = (frame[0], frame[1]);
        }
        let buffer = |data: &mut [f32]| AudioBuffer {
            mNumberChannels: 1,
            mDataByteSize: (frames * 4) as u32,
            mData: data.as_mut_ptr().cast(),
        };
        let [left, right] = &mut self.output;
        let mut list = Stereo { count: 2, buffers: [buffer(left), buffer(right)] };
        let mut flags = AudioUnitRenderActionFlags::empty();
        let mut time: AudioTimeStamp = unsafe { std::mem::zeroed() };
        time.mSampleTime = self.time;
        time.mFlags = AudioTimeStampFlags::SampleTimeValid;
        self.time += frames as f64;
        let pull: *mut DynBlock<Pull> = RcBlock::as_ptr(&self.pull);
        let result = self.render.call((
            NonNull::from(&mut flags),
            NonNull::from(&mut time),
            frames as u32,
            0,
            NonNull::from(&mut list).cast(),
            pull,
        ));
        if result != 0 {
            // the sound stays as it came
            return;
        }
        // it may have put the sound somewhere else
        let [left, right] = list.buffers.each_ref().map(|b| b.mData.cast::<f32>());
        if left.is_null() || right.is_null() {
            return;
        }
        for (i, frame) in audio.iter_mut().enumerate() {
            *frame = unsafe { [*left.add(i), *right.add(i)] };
        }
    }
}

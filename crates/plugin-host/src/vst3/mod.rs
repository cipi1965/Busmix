//! VST3 plugins.

mod module;
mod objects;

use crate::gui::{Content, Size, Window};
use crate::plugin::{Instance, MOST_FRAMES, Process, Processor};
use busmix_engine::Frame;
use busmix_plugin_link::{Kind, Plugin, Result};
use objects::{Changes, Handler, Host, PlugFrame, Stream, Wishes};

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper, Interface, uid};

const PLATFORM: FIDString = if cfg!(windows) { kPlatformTypeHWND } else { kPlatformTypeNSView };
const CLASS: &str = "Audio Module Class";

fn text(chars: &[char8]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}
fn wide(chars: &[char16]) -> String {
    let chars: Vec<u16> = chars.iter().copied().take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&chars).trim().to_owned()
}

/// A class ID as plugin makers write it, the same on all systems
fn id_text(id: &TUID) -> String {
    let b = id.map(|b| b as u8);
    let b = if cfg!(windows) {
        [b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]
    } else {
        b
    };
    b.iter().map(|b| format!("{b:02X}")).collect()
}
fn id_of(text: &str) -> Option<TUID> {
    if text.len() != 32 || !text.is_ascii() {
        return None;
    }
    let part = |i: usize| u32::from_str_radix(&text[i * 8..i * 8 + 8], 16).ok();
    Some(uid(part(0)?, part(1)?, part(2)?, part(3)?))
}

/// The effects in a file.
pub fn list(path: &str) -> Result<Vec<Plugin>> {
    let factory = module::load(path)?;
    let mut found = vec![];
    unsafe {
        let mut maker: PFactoryInfo = std::mem::zeroed();
        factory.getFactoryInfo(&mut maker);
        let (second, third) = (factory.cast::<IPluginFactory2>(), factory.cast::<IPluginFactory3>());
        for i in 0..factory.countClasses() {
            let mut info: PClassInfo = std::mem::zeroed();
            if factory.getClassInfo(i, &mut info) != kResultOk || text(&info.category) != CLASS {
                continue;
            }
            let (mut name, mut vendor, mut kinds) = (text(&info.name), text(&maker.vendor), String::new());
            let mut more: PClassInfo2 = std::mem::zeroed();
            if second.as_ref().is_some_and(|f| f.getClassInfo2(i, &mut more) == kResultOk) {
                kinds = text(&more.subCategories);
                vendor = Some(text(&more.vendor)).filter(|v| !v.is_empty()).unwrap_or(vendor);
            }
            let mut unicode: PClassInfoW = std::mem::zeroed();
            if third.as_ref().is_some_and(|f| f.getClassInfoUnicode(i, &mut unicode) == kResultOk) {
                name = Some(wide(&unicode.name)).filter(|n| !n.is_empty()).unwrap_or(name);
                vendor = Some(wide(&unicode.vendor)).filter(|v| !v.is_empty()).unwrap_or(vendor);
            }
            // instruments make sound of their own
            if kinds.split('|').any(|k| k == "Instrument") && !kinds.split('|').any(|k| k == "Fx") {
                continue;
            }
            let (id, path, version) = (id_text(&info.cid), path.into(), String::new());
            found.push(Plugin { kind: Kind::Vst3, id, name, maker: vendor, path, version });
        }
    }
    Ok(found)
}

fn check(result: tresult, what: &str) -> Result<()> {
    // many plugins say that they don't do what they needn't do
    if result == kResultOk || result == kNotImplemented { Ok(()) } else { Err(format!("{what} failed ({result:#x})")) }
}

unsafe fn create<I: Interface>(factory: &ComPtr<IPluginFactory>, id: &TUID) -> Option<ComPtr<I>> {
    let mut object = std::ptr::null_mut();
    unsafe {
        factory.createInstance(id.as_ptr(), I::IID.as_ptr().cast(), &mut object);
        ComPtr::from_raw(object.cast::<I>())
    }
}

struct Vst {
    key: u64,
    component: ComPtr<IComponent>,
    audio: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    /// It's an object of its own
    separate: bool,
    wishes: Arc<Wishes>,
    processor: Arc<Processor>,
    /// What the processor says about parameters, for the window
    shown: rtrb::Consumer<(ParamID, ParamValue)>,
    rate: u32,
    window: Option<Opened>,
    _handler: ComWrapper<Handler>,
    _host: ComWrapper<Host>,
}

struct Opened {
    // before the window it's in
    view: ComPtr<IPlugView>,
    window: Rc<Window>,
    _frame: ComWrapper<PlugFrame>,
}

pub fn load(key: u64, plugin: &Plugin, rate: u32, state: Option<&[u8]>) -> Result<Box<dyn Instance>> {
    let factory = module::load(&plugin.path)?;
    let id = id_of(&plugin.id).ok_or("its ID isn't one of a VST3 plugin")?;
    let host = ComWrapper::new(Host);
    let context = host.to_com_ptr::<FUnknown>().ok_or("no host")?;
    unsafe {
        if let Some(third) = factory.cast::<IPluginFactory3>() {
            third.setHostContext(context.as_ptr());
        }
        let component = create::<IComponent>(&factory, &id).ok_or("it isn't in its file any more")?;
        check(component.initialize(context.as_ptr()), "starting it")?;
        let audio = component.cast::<IAudioProcessor>().ok_or("it doesn't work on sound")?;
        let single = component.cast::<IEditController>();
        let separate = single.is_none();
        let controller = single.or_else(|| {
            let mut class: TUID = [0; 16];
            let known = component.getControllerClassId(&mut class) == kResultOk;
            let controller = known.then(|| create::<IEditController>(&factory, &class)).flatten()?;
            (controller.initialize(context.as_ptr()) == kResultOk).then_some(controller)
        });

        let wishes = Arc::new(Wishes::default());
        let (edits, edited) = rtrb::RingBuffer::new(1024);
        let handler = ComWrapper::new(Handler::new(wishes.clone(), edits));
        if let Some(controller) = &controller {
            let handler = handler.to_com_ptr::<IComponentHandler>().ok_or("no host")?;
            controller.setComponentHandler(handler.as_ptr());
            if let (true, Some(a), Some(b)) =
                (separate, component.cast::<IConnectionPoint>(), controller.cast::<IConnectionPoint>())
            {
                a.connect(b.as_ptr());
                b.connect(a.as_ptr());
            }
        }
        let (show, shown) = rtrb::RingBuffer::new(1024);
        // the real one needs everything to be set up
        let nothing = Processor::new(Nothing);
        let mut vst = Vst {
            key,
            component,
            audio,
            controller,
            separate,
            wishes,
            processor: nothing,
            shown,
            rate,
            window: None,
            _handler: handler,
            _host: host,
        };
        match state.and_then(parts) {
            Some((component, controller)) => vst.set_state(component, controller),
            None => vst.tell_controller(),
        }
        vst.start()?;
        vst.processor = Processor::new(Running::new(&vst, edited, show));
        Ok(Box::new(vst))
    }
}

/// The component's settings and the controller's, with the length of the first before them
fn parts(state: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, rest) = state.split_first_chunk::<4>()?;
    rest.split_at_checked(u32::from_le_bytes(*length) as usize)
}

struct Nothing;
impl Process for Nothing {
    fn run(&mut self, _: &mut [Frame]) {}
}

impl Vst {
    fn buses(&self, direction: BusDirections) -> i32 {
        unsafe { self.component.getBusCount(MediaTypes_::kAudio as _, direction as _) }.clamp(0, 32)
    }
    fn arrangement(&self, direction: BusDirections, bus: i32) -> SpeakerArrangement {
        let mut arrangement = 0;
        unsafe { self.audio.getBusArrangement(direction as _, bus, &mut arrangement) };
        arrangement
    }

    /// Stereo in and out, and the largest block. What else it has stays silent.
    fn start(&self) -> Result<()> {
        const DIRECTIONS: [BusDirections; 2] = [BusDirections_::kInput, BusDirections_::kOutput];
        let stereo = SpeakerArr::kStereo;
        if DIRECTIONS.iter().any(|d| self.buses(*d) == 0) {
            return Err("it isn't an effect".into());
        }
        unsafe {
            let [mut inputs, mut outputs] = DIRECTIONS.map(|d| {
                let usual = (1..self.buses(d)).map(|b| self.arrangement(d, b));
                std::iter::once(stereo).chain(usual).collect::<Vec<_>>()
            });
            let (n, m) = (inputs.len() as i32, outputs.len() as i32);
            self.audio.setBusArrangements(inputs.as_mut_ptr(), n, outputs.as_mut_ptr(), m);
            // some refuse what they have already
            if DIRECTIONS.iter().any(|d| self.arrangement(*d, 0).count_ones() != 2) {
                return Err("it doesn't work in stereo".into());
            }
            let mut setup = ProcessSetup {
                processMode: ProcessModes_::kRealtime as _,
                symbolicSampleSize: SymbolicSampleSizes_::kSample32 as _,
                maxSamplesPerBlock: MOST_FRAMES as i32,
                sampleRate: self.rate as f64,
            };
            check(self.audio.setupProcessing(&mut setup), "setting it up")?;
            for direction in DIRECTIONS {
                for bus in 0..self.buses(direction) {
                    self.component.activateBus(MediaTypes_::kAudio as _, direction as _, bus, (bus == 0) as TBool);
                }
            }
            check(self.component.setActive(1), "starting it")?;
            self.audio.setProcessing(1);
        }
        Ok(())
    }
    fn stop(&self) {
        unsafe {
            self.audio.setProcessing(0);
            self.component.setActive(0);
        }
    }

    fn set_state(&self, component: &[u8], controller: &[u8]) {
        unsafe {
            let stream = |data: &[u8]| ComWrapper::new(Stream::new(data.to_vec())).to_com_ptr::<IBStream>();
            if let Some(stream) = stream(component) {
                self.component.setState(stream.as_ptr());
            }
            if let (Some(object), Some(first), Some(second)) = (&self.controller, stream(component), stream(controller))
            {
                object.setComponentState(first.as_ptr());
                if !controller.is_empty() {
                    object.setState(second.as_ptr());
                }
            }
        }
    }
    fn component_state(&self) -> Option<Vec<u8>> {
        let stream = ComWrapper::new(Stream::new(vec![]));
        let pointer = stream.to_com_ptr::<IBStream>()?;
        let result = unsafe { self.component.getState(pointer.as_ptr()) };
        (result == kResultOk).then(|| stream.take())
    }
    /// The controller starts out with what the component has.
    fn tell_controller(&self) {
        let Some(state) = self.component_state() else { return };
        let stream = ComWrapper::new(Stream::new(state)).to_com_ptr::<IBStream>();
        if let (Some(controller), Some(stream)) = (&self.controller, stream) {
            unsafe { controller.setComponentState(stream.as_ptr()) };
        }
    }
}

fn size_of_view(rect: &ViewRect) -> Size {
    Size { width: (rect.right - rect.left) as f64, height: (rect.bottom - rect.top) as f64 }
}
fn rect_of(size: Size) -> ViewRect {
    ViewRect { left: 0, top: 0, right: size.width.round() as i32, bottom: size.height.round() as i32 }
}

struct View(ComPtr<IPlugView>);
impl Content for View {
    fn fit(&self, size: Size) -> Size {
        let mut rect = rect_of(size);
        let fits = unsafe { self.0.checkSizeConstraint(&mut rect) } == kResultOk;
        if fits && rect.right > rect.left && rect.bottom > rect.top { size_of_view(&rect) } else { size }
    }
    fn resized(&self, size: Size) {
        unsafe { self.0.onSize(&mut rect_of(size)) };
    }
}

impl Instance for Vst {
    fn processor(&self) -> Arc<Processor> {
        self.processor.clone()
    }
    fn delay(&self) -> u32 {
        unsafe { self.audio.getLatencySamples() }.min(10 * self.rate)
    }
    fn state(&mut self) -> Option<Vec<u8>> {
        let component = self.component_state()?;
        let mut state = (component.len() as u32).to_le_bytes().to_vec();
        state.extend(component);
        let stream = ComWrapper::new(Stream::new(vec![]));
        if let (Some(controller), Some(pointer)) = (&self.controller, stream.to_com_ptr::<IBStream>())
            && unsafe { controller.getState(pointer.as_ptr()) } == kResultOk
        {
            state.extend(stream.take());
        }
        Some(state)
    }

    fn open(&mut self, title: &str) -> bool {
        if self.window.is_none() {
            let Some(controller) = &self.controller else { return false };
            unsafe {
                let Some(view) = ComPtr::from_raw(controller.createView(ViewType::kEditor)) else { return false };
                if view.isPlatformTypeSupported(PLATFORM) != kResultTrue {
                    return false;
                }
                let resizable = view.canResize() == kResultTrue;
                let mut rect = rect_of(Size { width: 480.0, height: 320.0 });
                view.getSize(&mut rect);
                let content = Rc::new(View(view.clone()));
                let window = Rc::new(Window::new(self.key, title, size_of_view(&rect), resizable, content));
                if let Some(scaling) = view.cast::<IPlugViewContentScaleSupport>().filter(|_| cfg!(windows)) {
                    scaling.setContentScaleFactor(window.scale() as f32);
                }
                let frame = ComWrapper::new(PlugFrame(Rc::downgrade(&window)));
                if let Some(frame) = frame.to_com_ptr::<IPlugFrame>() {
                    view.setFrame(frame.as_ptr());
                }
                if view.attached(window.parent(), PLATFORM) != kResultOk {
                    view.setFrame(std::ptr::null_mut());
                    return false;
                }
                // some know only now
                if view.getSize(&mut rect) == kResultOk {
                    window.resize(size_of_view(&rect));
                }
                self.window = Some(Opened { view, window, _frame: frame });
            }
        }
        self.window.iter().for_each(|w| w.window.show());
        true
    }
    fn has_window(&self) -> bool {
        self.window.is_some()
    }
    fn close(&mut self) {
        if let Some(opened) = self.window.take() {
            unsafe {
                opened.view.setFrame(std::ptr::null_mut());
                opened.view.removed();
            }
        }
    }
    fn set_title(&mut self, title: &str) {
        self.window.iter().for_each(|w| w.window.set_title(title));
    }
    fn refresh(&mut self) {
        while let Ok((id, value)) = self.shown.pop() {
            if let Some(controller) = &self.controller {
                unsafe { controller.setParamNormalized(id, value) };
            }
        }
    }
    fn wants_restart(&self) -> bool {
        self.wishes.restart.load(Relaxed)
    }
    fn restart(&mut self) -> Result<()> {
        self.wishes.restart.store(false, Relaxed);
        self.stop();
        self.start()
    }
}

impl Drop for Vst {
    fn drop(&mut self) {
        self.close();
        self.stop();
        unsafe {
            if let Some(controller) = &self.controller {
                if let (true, Some(a), Some(b)) =
                    (self.separate, self.component.cast::<IConnectionPoint>(), controller.cast::<IConnectionPoint>())
                {
                    a.disconnect(b.as_ptr());
                    b.disconnect(a.as_ptr());
                }
                controller.setComponentHandler(std::ptr::null_mut());
                if self.separate {
                    controller.terminate();
                }
            }
            self.component.terminate();
        }
    }
}

/// The buffers of all buses in one direction. Only the first bus has sound.
struct Buses {
    data: Vec<Box<[f32]>>,
    pointers: Vec<*mut f32>,
    channels: Vec<i32>,
    buses: Vec<AudioBusBuffers>,
}

impl Buses {
    fn new(channels: Vec<i32>) -> Self {
        let all = channels.iter().sum::<i32>() as usize;
        let mut data: Vec<Box<[f32]>> = (0..all).map(|_| vec![0.0; MOST_FRAMES].into()).collect();
        let pointers = data.iter_mut().map(|d| d.as_mut_ptr()).collect();
        Self { data, pointers, channels, buses: vec![] }
    }
    /// Plugins may change what they're given, so it's written anew each time.
    fn prepare(&mut self) -> *mut AudioBusBuffers {
        for (pointer, data) in self.pointers.iter_mut().zip(&mut self.data) {
            *pointer = data.as_mut_ptr();
        }
        let mut first = 0;
        self.buses.clear();
        for channels in &self.channels {
            let __field0 = AudioBusBuffers__type0 { channelBuffers32: self.pointers[first..].as_mut_ptr() };
            self.buses.push(AudioBusBuffers { numChannels: *channels, silenceFlags: 0, __field0 });
            first += *channels as usize;
        }
        self.buses.as_mut_ptr()
    }
}

struct Running {
    audio: ComPtr<IAudioProcessor>,
    inputs: Buses,
    outputs: Buses,
    context: ProcessContext,
    edited: rtrb::Consumer<(ParamID, ParamValue)>,
    show: rtrb::Producer<(ParamID, ParamValue)>,
    changes: ComWrapper<Changes>,
    changes_pointer: ComPtr<IParameterChanges>,
    results: ComWrapper<Changes>,
    results_pointer: ComPtr<IParameterChanges>,
}

// made in the main thread, and used in only one after that
unsafe impl Send for Running {}

impl Running {
    fn new(vst: &Vst, edited: rtrb::Consumer<(ParamID, ParamValue)>, show: rtrb::Producer<(u32, f64)>) -> Self {
        let buses = |d| {
            let channels = |b| (vst.arrangement(d, b).count_ones() as i32).max(1);
            let mut buses = Buses::new((0..vst.buses(d)).map(channels).collect());
            buses.buses.reserve(buses.channels.len());
            buses
        };
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.sampleRate = vst.rate as f64;
        context.tempo = 120.0;
        (context.timeSigNumerator, context.timeSigDenominator) = (4, 4);
        use ProcessContext_::StatesAndFlags_::*;
        // another type on Windows
        context.state = (kPlaying | kTempoValid | kTimeSigValid | kContTimeValid) as _;
        let changes = || {
            let changes = ComWrapper::new(Changes::new());
            let pointer = changes.to_com_ptr::<IParameterChanges>().expect("it is one");
            (changes, pointer)
        };
        let ((changes, changes_pointer), (results, results_pointer)) = (changes(), changes());
        Self {
            audio: vst.audio.clone(),
            inputs: buses(BusDirections_::kInput),
            outputs: buses(BusDirections_::kOutput),
            context,
            edited,
            show,
            changes,
            changes_pointer,
            results,
            results_pointer,
        }
    }
}

impl Process for Running {
    fn run(&mut self, audio: &mut [Frame]) {
        self.changes.clear();
        self.results.clear();
        while self.edited.peek().is_ok_and(|(id, value)| self.changes.set(*id, *value)) {
            let _ = self.edited.pop();
        }
        let (n, m) = (self.inputs.channels.len() as i32, self.outputs.channels.len() as i32);
        for (i, frame) in audio.iter().enumerate() {
            (self.inputs.data[0][i], self.inputs.data[1][i]) = (frame[0], frame[1]);
        }
        let mut data = ProcessData {
            processMode: ProcessModes_::kRealtime as _,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as _,
            numSamples: audio.len() as i32,
            numInputs: n,
            numOutputs: m,
            inputs: self.inputs.prepare(),
            outputs: self.outputs.prepare(),
            inputParameterChanges: self.changes_pointer.as_ptr(),
            outputParameterChanges: self.results_pointer.as_ptr(),
            inputEvents: std::ptr::null_mut(),
            outputEvents: std::ptr::null_mut(),
            processContext: &mut self.context,
        };
        let result = unsafe { self.audio.process(&mut data) };
        self.context.projectTimeSamples += audio.len() as i64;
        self.context.continousTimeSamples += audio.len() as i64;
        self.results.each(|id, value| {
            let _ = self.show.push((id, value));
        });
        if result == kResultOk {
            for (i, frame) in audio.iter_mut().enumerate() {
                *frame = [self.outputs.data[0][i], self.outputs.data[1][i]];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_the_same_text_everywhere() {
        let text = "0123456789ABCDEF0011223344556677";
        assert_eq!(id_text(&id_of(text).unwrap()), text);
        assert!(id_of("0123").is_none() && id_of(&"g".repeat(32)).is_none());
    }

    #[test]
    fn settings_have_two_parts() {
        assert_eq!(parts(b"\x02\0\0\0abc"), Some((&b"ab"[..], &b"c"[..])));
        assert_eq!(parts(b"\x02\0\0\0ab"), Some((&b"ab"[..], &b""[..])));
        assert!(parts(b"\x02\0\0\0a").is_none() && parts(b"\x02").is_none());
    }
}

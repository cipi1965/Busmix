//! The window: what it knows and does. How it looks is in `strips`.

use crate::analyzer::{Highest, History, Spectrum};
use crate::choices::Act;
use crate::effects::{Band, Dial, MOST, Reach, Shown};
use crate::field::{Ended, Field};
use crate::keys::Keys;
use crate::lag::Late;
use crate::login::{self, Login};
use crate::look::ROUTE_WIDTH;
use crate::loudness::Course;
use crate::options::OPTIONS;
use crate::order::Moving;
use crate::plugins::Picker;
use crate::presets::Presets;
use crate::recorder::Recorders;
use crate::remote::Control;
use crate::scenes::Scenes;
use crate::timing::Timing;
use crate::typing::Typing;
use crate::updates;
use crate::vban::Panels;
use busmix_io::engine::{BUSES, CHANNELS, Cell, Controls, INPUTS, Level, Routes};
use busmix_io::{
    App, Bus, Config, Device, From, Goes, Input, Layout, Listener, PluginStatus, Recorder, Sendspin, Session,
    SlotStatus, Source, SourcePlace, Status, Strip, fader_decibels, fader_position, files, new_id, platform,
};
use gpui::{
    AnyWindowHandle, AppContext, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseMoveEvent, Pixels,
    Point, ScrollHandle, Size, Window, WindowBounds, px, size,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// How fast meters fall, in dB per second
const FALL: f32 = 26.0;
/// How fast a gate's light comes on, in dB per second: slow enough to bridge the time between two large buffers
const OPENS: f32 = 200.0;

/// Something with a level, by its place in [`Controls`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fader {
    Input(usize),
    Bus(usize),
    Source(usize),
    /// The ends of a strip's insert
    Send(Strip),
    Return(Strip),
}

impl Drag {
    pub fn held(&self) -> Held {
        self.held
    }
}

impl Fader {
    pub fn level(self, controls: &Controls) -> &Level {
        match self {
            Fader::Input(i) => &controls.inputs[i].level,
            Fader::Bus(b) => &controls.buses[b].level,
            Fader::Source(s) => &controls.sources[s],
            Fader::Send(s) => &s.detour(controls).send,
            Fader::Return(s) => &s.detour(controls).back,
        }
    }
    /// Where it goes. Sources only go to their input, and the ends of an insert to what they're connected to.
    pub fn routes(self, controls: &Controls) -> Option<&Routes> {
        match self {
            Fader::Input(i) => Some(&controls.inputs[i].routes),
            Fader::Bus(b) => Some(&controls.buses[b].routes),
            Fader::Source(_) | Fader::Send(_) | Fader::Return(_) => None,
        }
    }
    pub fn routed(self, controls: &Controls, to: usize) -> bool {
        match self {
            Fader::Input(i) => controls.inputs[i].routed(to),
            Fader::Bus(b) => controls.buses[b].routed(to),
            Fader::Source(_) | Fader::Send(_) | Fader::Return(_) => false,
        }
    }
    /// Sends it to a bus, or stops that. A bus isn't sent where it would come back from.
    pub fn send(self, controls: &Controls, to: usize, on: bool) {
        match self {
            Fader::Input(i) => controls.inputs[i].route(to, on),
            Fader::Bus(b) => {
                controls.send_bus(b, to, on);
            }
            Fader::Source(_) | Fader::Send(_) | Fader::Return(_) => {}
        }
    }
    pub fn strip(self) -> Option<Strip> {
        match self {
            Fader::Input(i) => Some(Strip::Input(i)),
            Fader::Bus(b) => Some(Strip::Bus(b)),
            Fader::Source(_) | Fader::Send(_) | Fader::Return(_) => None,
        }
    }
    /// For element IDs
    pub fn key(self) -> String {
        match self {
            Fader::Input(i) => format!("input-{i}"),
            Fader::Bus(b) => format!("bus-{b}"),
            Fader::Source(s) => format!("source-{s}"),
            Fader::Send(Strip::Input(i)) => format!("send-input-{i}"),
            Fader::Send(Strip::Bus(b)) => format!("send-bus-{b}"),
            Fader::Return(Strip::Input(i)) => format!("return-input-{i}"),
            Fader::Return(Strip::Bus(b)) => format!("return-bus-{b}"),
        }
    }
}

/// Where a matrix goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum End {
    Bus(usize),
    /// That of the bus itself
    Device,
}

/// What the mouse has hold of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Held {
    Fader(Fader),
    /// The level of a route to a bus, and what it was in dB when it was taken
    Route(Fader, usize, f32),
    /// The level of a crossing on the way to a bus or a device, by its channels, and what it was
    Cell(Fader, End, (usize, usize), f32),
    /// A setting of a strip's effects
    Dial(Strip, Dial),
    /// A point of a strip's equalizer
    Point(Strip, Band),
    /// A plugin in its list, by key
    Plugin(u64),
    /// The delay of a source that's a VBAN stream
    Delay(usize),
    /// How much of the middle the centre gets, on the way from a strip to a bus
    Centre(Fader, usize),
    /// How much later a bus plays, or one of its channels
    Late(usize, Late),
    /// The line between inputs and buses
    Split,
    /// A strip, by its name
    Strip(Fader),
}

pub struct Drag {
    held: Held,
    from: Point<Pixels>,
    /// Its position when it was taken, 0 to 1: sideways and up
    position: [f32; 2],
    /// How far it goes, sideways and up
    path: [f32; 2],
}

/// A list that can be open.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum List {
    Strip(Fader),
    Sources(usize),
    /// The applications that record a bus
    Listeners(usize),
    /// Of a physical bus, or for a new one
    Outputs(Option<usize>),
    /// Buffer and sample rate
    Sound,
    /// The buses that can be the main output
    Main,
    /// The microphones for applications that have no bus
    OtherMicrophone,
    /// The inputs that the system's sound can go to
    SystemOutput,
    /// The buses that the system's volume buttons can control
    VolumeButtons,
    /// Who may set the mixer from elsewhere
    Remote,
    /// Opening with the computer, and closing
    Settings,
    /// How the mixer can be set at once
    Scenes,
    /// Effects to use on a strip
    Presets(Strip),
    /// Not a list, but it opens and closes like one
    Effects(Strip),
    /// The plugins of an input or a bus
    Plugins(Fader),
    /// Those that can be added there
    Picker(Fader),
    /// Which channels of an input or a bus go where
    Matrix(Fader),
    /// How a strip sounds, as a picture
    Analyzer(Strip),
    /// Where a strip's sound goes out and comes back
    Insert(Strip),
    /// How much later a bus plays
    Delay(usize),
    /// How loud a strip is to people
    Loudness(Strip),
    /// Who plays to a strip or records it over the network
    Sendspin(Strip),
    /// The VBAN streams an input can have
    Streams(usize),
    /// A source that's one
    Stream(usize),
    /// Where a bus is sent with VBAN
    Sent(usize),
    /// The kinds of virtual buses that can be added
    Virtual,
    /// What a recorder writes, and where
    Recorder(usize),
    /// The devices for an end of that
    End(Fader),
    /// Which channels of its device a source or a bus has, or an end of an insert
    Channels(Fader),
}

impl List {
    /// The strip and the tab of its options that this is, or that it opens from
    pub fn tab(self) -> Option<(Strip, List)> {
        match self {
            List::Effects(s) | List::Insert(s) | List::Analyzer(s) | List::Loudness(s) => Some((s, self)),
            List::Delay(b) => Some((Strip::Bus(b), self)),
            List::Plugins(f) | List::Matrix(f) => Some((f.strip()?, self)),
            List::Picker(f) => Some((f.strip()?, List::Plugins(f))),
            List::Presets(s) => Some((s, List::Effects(s))),
            List::End(Fader::Send(s) | Fader::Return(s)) | List::Channels(Fader::Send(s) | Fader::Return(s)) => {
                Some((s, List::Insert(s)))
            }
            _ => None,
        }
    }
}

pub struct Menu {
    pub list: List,
    /// None until they're known
    pub found: Option<(Vec<Device>, Vec<App>)>,
    /// The device whose buffer sizes are shown instead of those of all
    pub device: Option<String>,
    /// Why the fader of the bus can't be its device's volume, if it can't
    pub volume: Option<String>,
    pub focus: FocusHandle,
    /// What had the keyboard before
    pub before: Option<FocusHandle>,
}

pub struct Mixer {
    /// Before the session, which it has to let go of first
    pub remote: Control,
    pub login: Login,
    /// None if this program can't update itself
    pub updates: Option<updates::State>,
    pub session: Arc<Session>,
    pub layout: Layout,
    pub status: Status,
    pub plugins: PluginStatus,
    /// The strips that are Sendspin devices
    pub sendspins: Vec<(Strip, Sendspin)>,
    pub vban: Panels,
    pub recorders: Recorders,
    pub scenes: Scenes,
    pub presets: Presets,
    pub keys: Keys,
    /// When the step that somebody began is over, if nothing more happens
    pub touched: Option<Instant>,
    /// How many servers a strip was paired with when another one was wanted, while its panel is open
    pub pairing: Option<usize>,
    pub menu: Option<Menu>,
    /// What the window with a strip's options shows
    pub options: Option<Menu>,
    pub options_window: Option<AnyWindowHandle>,
    /// It's on its way
    pub options_opening: bool,
    /// What has the keyboard there, unless something in it does
    pub options_focus: FocusHandle,
    /// How large it is inside, and where it is or was
    pub options_size: Size<Pixels>,
    pub options_bounds: Option<WindowBounds>,
    /// The mixer's window read the audio side since the other one drew
    is_read: bool,
    /// While its list is open
    pub picker: Option<Picker>,
    /// What's getting another name
    pub renaming: Option<(Fader, Entity<Field>)>,
    /// The bus whose grid is shown, if one was chosen
    pub matrix_to: Option<usize>,
    /// An input that was just added: its first source names it
    fresh: Option<usize>,
    pub focus: FocusHandle,
    /// The file the setup is kept in, if it is
    pub file: Option<PathBuf>,
    saved: Config,
    pub save_problem: Option<String>,
    /// Why the last thing didn't work
    pub problem: Option<String>,
    /// Shown on each meter, in dB
    pub meters: Vec<[f32; CHANNELS]>,
    /// The highest peaks and the last seconds of all strips, inputs first
    pub highest: Vec<Highest>,
    pub history: History,
    /// The frequencies in the open panel
    pub spectrum: Spectrum,
    /// How much the compressors turn down, in dB, inputs first
    pub reductions: Vec<f32>,
    /// How much the inputs' gates turn down, in dB
    pub gates: Vec<f32>,
    pub drag: Option<Drag>,
    /// Whether the mouse moved a route's level since it was pressed. Then letting go is no click.
    pub dragged: bool,
    /// The levels in the open effects panel
    pub shown: Shown,
    /// What the open loudness tab shows
    pub course: Course,
    /// Who records now, and what applications are called
    pub listeners: Vec<Listener>,
    pub app_names: BTreeMap<String, String>,
    /// The name of the microphone for applications that have no bus, when the settings were opened
    pub other_microphone: String,
    #[cfg(any(test, feature = "pictures"))]
    pub pretend_lost: bool,
    #[cfg(any(test, feature = "pictures"))]
    pub pretend_listeners: Option<Vec<Listener>>,
    /// The value that's being typed
    pub typing: Option<Typing>,
    /// The strip that's being dragged to another place
    pub moving: Option<Moving>,
    /// The list that's open in that panel
    pub reach: Option<Reach>,
    /// The levels in the open panel of an insert: out and back, in dB
    pub ends: [f32; 2],
    /// The band whose settings are shown there
    pub band: Band,
    /// Scrolled so far, less than a step
    pub scrolled: f32,
    /// How many outputs the first bus's device seems to have, for tests and pictures
    #[cfg(any(test, feature = "pictures"))]
    pub pretend: Option<usize>,
    /// A server that seems to play to all strips, or listen to them
    #[cfg(feature = "pictures")]
    pub pretend_paired: Option<busmix_io::Paired>,
    /// No VBAN stream seems to arrive
    #[cfg(feature = "pictures")]
    pub pretend_quiet: bool,
    /// The port for them seems to be taken
    #[cfg(feature = "pictures")]
    pub pretend_taken: bool,
    /// What recorders seem to do
    #[cfg(feature = "pictures")]
    pub pretend_recorder: Option<&'static str>,
    /// The picture that what's measured seems to be for
    #[cfg(feature = "pictures")]
    pub pretend_loudness: &'static str,
    /// How far the matrix of a bus's outputs is scrolled
    pub outputs_scroll: ScrollHandle,
    timing: Timing,
    /// How far inputs and buses are scrolled
    pub sides: [ScrollHandle; 2],
    /// How wide its window is inside
    pub width: f32,
    pub height: f32,
    /// Its window, as long as there is one
    pub window: Option<AnyWindowHandle>,
    /// Where it is, or was
    pub bounds: Option<WindowBounds>,
}

/// Where a level is on meters and small sliders, which always go up to +12 dB
pub fn position(db: f32) -> f32 {
    fader_position(db, Level::MAX_DB)
}
/// The same for a route, which goes up to 0 dB.
pub fn route_position(db: f32) -> f32 {
    (1.0 - db / Level::MIN_DB).clamp(0.0, 1.0).powf(1.6)
}
fn route_decibels(position: f32) -> f32 {
    Level::MIN_DB * (1.0 - position.clamp(0.0, 1.0).powf(1.0 / 1.6))
}

/// An app that isn't open is nothing to worry about, nor is a DAW, or a computer that sends nothing.
pub fn is_waiting(slot: &SlotStatus) -> bool {
    slot.problem
        .as_ref()
        .is_some_and(|p| ["not running", "no program", "nothing is arriving"].iter().any(|w| p.starts_with(w)))
}

/// What isn't working, such as "Headphones: not connected".
pub fn problems(session: &Session) -> Vec<String> {
    let (layout, status) = (session.layout(), session.status());
    let inputs = layout.inputs.iter().flat_map(|i| i.sources.iter().map(|s| (&i.name, &status.sources[s.index])));
    let buses = layout.buses.iter().map(|b| (&b.name, &status.buses[b.index]));
    let detours = layout.inputs.iter().map(|i| (&i.name, Strip::Input(i.index)));
    let detours = detours.chain(layout.buses.iter().map(|b| (&b.name, Strip::Bus(b.index))));
    let on = |s: &Strip| s.detour(session.controls()).on.load(Relaxed);
    let detours = detours
        .filter(|(_, s)| on(s))
        .flat_map(|(name, s)| [&status.sends[s.place()], &status.returns[s.place()]].map(|slot| (name, slot)));
    let wrong = inputs.chain(buses).chain(detours).filter(|(_, slot)| !is_waiting(slot));
    let wrong = wrong.filter_map(|(name, slot)| slot.problem.as_ref().map(|p| format!("{name}: {p}")));
    // an input's is that of its source
    let offers = layout.buses.iter().filter(|b| b.sendspin);
    let wrong = wrong.chain(offers.filter_map(|b| Some(format!("{}: {}", b.name, session.sendspin(&b.id).problem?))));
    let sent = layout.buses.iter().filter(|b| b.vban.sends());
    wrong.chain(sent.filter_map(|b| Some(format!("{}: {}", b.name, session.vban_problem(&b.id)?)))).collect()
}

impl Mixer {
    /// Changes are saved to `file`. With `timed`, `report` can tell how it went.
    pub fn new(session: Session, file: Option<PathBuf>, timed: bool, cx: &mut Context<Self>) -> Self {
        if file.is_some() {
            cx.on_app_quit(|this, _| {
                // something may have been moved in a plugin a moment ago
                this.session.update_plugins();
                this.save();
                async {}
            })
            .detach();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    // it can be changed elsewhere, and asking the system may take a moment
                    let state = cx.background_executor().spawn(async { login::state() }).await;
                    let look = |this: &mut Self, cx: &mut Context<Self>| {
                        // without a window, nothing else does
                        this.settle();
                        this.sync_keys();
                        this.save();
                        let updates = updates::state();
                        let new = std::mem::replace(&mut this.updates, updates) != this.updates;
                        if this.login.found(state) || new {
                            cx.notify();
                        }
                    };
                    if this.update(cx, look).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        let session = Arc::new(session);
        Self {
            remote: Control::new(session.clone(), file.as_deref()),
            login: Login::new(file.as_deref()),
            updates: updates::state(),
            layout: session.layout(),
            status: session.status(),
            plugins: session.plugin_status(),
            sendspins: vec![],
            vban: Panels::default(),
            recorders: Recorders::default(),
            scenes: Scenes::default(),
            presets: Presets::new(file.as_deref()),
            keys: Keys::new(cx),
            touched: None,
            pairing: None,
            // a file from an older version is saved again in today's form
            saved: Config::default(),
            session,
            menu: None,
            options: None,
            options_window: None,
            options_opening: false,
            options_focus: cx.focus_handle(),
            options_size: size(px(OPTIONS.0), px(OPTIONS.1)),
            options_bounds: None,
            is_read: false,
            picker: None,
            renaming: None,
            matrix_to: None,
            fresh: None,
            focus: cx.focus_handle(),
            file,
            save_problem: None,
            problem: None,
            meters: vec![[Level::MIN_DB; CHANNELS]; INPUTS + BUSES],
            highest: vec![Highest::default(); INPUTS + BUSES],
            history: History::default(),
            spectrum: Spectrum::default(),
            reductions: vec![0.0; INPUTS + BUSES],
            gates: vec![0.0; INPUTS],
            drag: None,
            dragged: false,
            shown: Shown::default(),
            course: Course::default(),
            listeners: vec![],
            app_names: BTreeMap::new(),
            other_microphone: String::new(),
            #[cfg(any(test, feature = "pictures"))]
            pretend_lost: false,
            #[cfg(any(test, feature = "pictures"))]
            pretend_listeners: None,
            typing: None,
            moving: None,
            reach: None,
            ends: [Level::MIN_DB; 2],
            band: Band::HighMid,
            scrolled: 0.0,
            #[cfg(any(test, feature = "pictures"))]
            pretend: None,
            #[cfg(feature = "pictures")]
            pretend_paired: None,
            #[cfg(feature = "pictures")]
            pretend_quiet: false,
            #[cfg(feature = "pictures")]
            pretend_taken: false,
            #[cfg(feature = "pictures")]
            pretend_recorder: None,
            #[cfg(feature = "pictures")]
            pretend_loudness: "",
            outputs_scroll: ScrollHandle::new(),
            timing: Timing::new(timed),
            sides: [ScrollHandle::new(), ScrollHandle::new()],
            width: 1256.0,
            height: 720.0,
            window: None,
            bounds: None,
        }
    }

    /// Shows it in a new window. The one before is closed.
    pub fn show_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.menu, self.renaming, self.fresh, self.drag, self.problem) = (None, None, None, None, None);
        self.window = Some(window.window_handle());
        self.session.watch_vban(false);
        // what had the keyboard is gone, such as a removed bus: keys must still work
        cx.on_focus_lost(window, |this, window, cx| {
            let focus = this.menu.as_ref().map_or(&this.focus, |m| &m.focus).clone();
            window.focus(&focus, cx);
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, _| this.bounds = Some(window.window_bounds())).detach();
        window.focus(&self.focus, cx);
    }

    pub fn controls(&self) -> &Arc<Controls> {
        self.session.controls()
    }

    pub fn save(&mut self) {
        let Some(file) = &self.file else { return };
        let config = self.session.config();
        // after a problem, try until it works
        if config == self.saved && self.save_problem.is_none() {
            return;
        }
        let text = toml::to_string(&config).map_err(|e| e.to_string());
        self.save_problem = text.and_then(|t| files::write(file, &t)).err();
        if self.save_problem.is_none() {
            self.saved = config;
        }
    }

    pub fn open_menu(&mut self, list: List, window: &mut Window, cx: &mut Context<Self>) {
        if list.tab().is_some() {
            self.show_options(list, window, cx);
            return;
        }
        // from one to the next, it stays what had the keyboard before the first
        let before = self.menu.take().map_or_else(|| window.focused(cx), |m| m.before);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.pairing = None;
        if list == List::Remote {
            self.remote.look();
        }
        if list == List::Scenes {
            self.scenes.open = None;
        }
        if list == List::Settings {
            self.login.found(login::state());
            self.updates = updates::state();
            self.other_microphone = self.find_other_microphone();
        }
        self.session.watch_vban(matches!(list, List::Streams(_)));
        self.vban.look();
        if let List::Sent(bus) = list {
            self.first_place(bus);
        }
        if let List::Recorder(_) = list {
            self.recorders.look();
        }
        self.outputs_scroll = ScrollHandle::new();
        let volume = match list {
            List::Strip(Fader::Bus(b)) => self.session.check_device_volume(b).err(),
            _ => None,
        };
        self.menu = Some(Menu { list, found: None, device: None, volume, focus, before });
        self.problem = None;
        if let List::Sendspin(_) = list {
            self.ends = [Level::MIN_DB; 2];
        }
        if matches!(
            list,
            List::Sound
                | List::Main
                | List::SystemOutput
                | List::VolumeButtons
                | List::Remote
                | List::Settings
                | List::Scenes
                | List::Sendspin(_)
                | List::Streams(_)
                | List::Stream(_)
                | List::Sent(_)
                | List::Virtual
                | List::Recorder(_)
                | List::Channels(_)
        ) {
            cx.notify();
            return;
        }
        self.find_devices(list, cx);
        cx.notify();
    }

    /// Finds what an open list offers.
    pub fn find_devices(&self, list: List, cx: &mut Context<Self>) {
        let find = move || match list {
            List::Listeners(_) => (vec![], platform::recorders().unwrap_or_default()),
            _ => (platform::devices().unwrap_or_default(), platform::apps().unwrap_or_default()),
        };
        cx.spawn(async move |this, cx| {
            platform::try_devices();
            loop {
                let found = cx.background_executor().spawn(async move { find() }).await;
                let more = found.0.iter().any(|d| d.is_tried());
                let open = this.update(cx, |this, cx| {
                    let menu = [&mut this.menu, &mut this.options].into_iter().flatten().find(|m| m.list == list);
                    let open = menu.map(|menu| menu.found = Some(found)).is_some();
                    cx.notify();
                    open
                });
                if !more || !open.unwrap_or(false) {
                    break;
                }
                // what they have is known soon
                cx.background_executor().timer(Duration::from_millis(300)).await;
            }
        })
        .detach();
    }

    pub fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fresh = None;
        self.remote.finish(cx);
        self.finish_naming(cx);
        self.vban.finish(cx);
        self.session.watch_vban(false);
        if let Some(menu) = self.menu.take() {
            window.focus(menu.before.as_ref().unwrap_or(&self.focus), cx);
            cx.notify();
        }
    }

    /// One step back, in whichever window it is.
    pub fn leave_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_options(window) { self.leave_options(window, cx) } else { self.close_menu(window, cx) }
    }

    pub fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.has_options(window);
        let menu = options || self.menu.is_some();
        if options && self.pick_with(e.keystroke.key.as_str(), window, cx) {
            cx.stop_propagation();
            return;
        }
        match e.keystroke.key.as_str() {
            "tab" if e.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            "down" if menu => window.focus_next(cx),
            "up" if menu => window.focus_prev(cx),
            "escape" if self.moving.take().is_some() => {
                self.drag = None;
                cx.notify();
            }
            "escape" if menu => self.leave_menu(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn rename(&mut self, fader: Fader, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.session.layout();
        let name = match fader {
            Fader::Input(i) => layout.input(i).map(|i| i.name.clone()),
            Fader::Bus(b) => layout.bus(b).map(|b| b.name.clone()),
            _ => None,
        };
        let Some(name) = name else { return };
        let field = cx.new(|cx| Field::new(&name, "Name", window, cx));
        cx.subscribe_in(&field, window, move |this, field, ended, window, cx| {
            if let Ended::With(new) = ended
                // left empty, it keeps the old name
                && !new.is_empty()
            {
                this.problem = match fader {
                    Fader::Input(i) => this.session.rename_input(i, new),
                    Fader::Bus(b) => this.session.rename_bus(b, new),
                    _ => Ok(()),
                }
                .err();
            }
            // another one may have been started by the click that ended this one
            if this.renaming.as_ref().is_some_and(|(_, now)| now == field) {
                this.renaming = None;
                if this.menu.is_none() {
                    window.focus(&this.focus.clone(), cx);
                }
            }
            cx.notify();
        })
        .detach();
        self.renaming = Some((fader, field));
        cx.notify();
    }

    /// What a source is called: by the system, or as the setup names it.
    pub fn label(&self, source: &SourcePlace) -> String {
        let name = &self.status.sources[source.index].name;
        match &source.from {
            // the status is from a moment ago, when this place may have had another source
            From::Output => "Output in apps".into(),
            From::Daw => "Output in DAWs".into(),
            From::Sendspin => "Sendspin".into(),
            From::Vban(stream) => stream.name.clone(),
            _ if !name.is_empty() => name.clone(),
            From::App(name) | From::Device(name) => name.clone(),
            From::Tone(hz) => format!("{hz} Hz tone"),
        }
    }

    fn buses(&self, physical: bool) -> impl Iterator<Item = usize> {
        let is = move |g: &Goes| matches!(g, Goes::Device(_)) == physical;
        self.layout.buses.iter().filter(move |b| is(&b.goes)).map(|b| b.index)
    }

    pub fn add_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.session.layout().free_name("Input");
        let input = Input::new(new_id(), name);
        match self.session.add_input(&input) {
            Ok(index) => {
                // it's the last one
                self.sides[0].scroll_to_item(self.layout.inputs.len());
                self.open_menu(List::Sources(index), window, cx);
                self.fresh = Some(index);
            }
            Err(e) => self.problem = Some(e),
        }
        cx.notify();
    }

    pub fn add_virtual(&mut self, recorder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let new = Bus::new(new_id(), String::new());
        if recorder {
            self.add_bus("Recorder", Bus { recorder: Some(Recorder::default()), ..new }, window, cx);
        } else {
            self.add_bus("Virtual bus", Bus { microphone: true, ..new }, window, cx);
        }
    }

    /// What the bus is, without its name
    fn add_bus(&mut self, name: &str, bus: Bus, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.session.layout().free_name(&name.chars().take(60).collect::<String>());
        let bus = Bus { name, ..bus };
        match self.session.add_bus(&bus) {
            Ok(index) => {
                // after the others of its kind, and the button that adds one
                let all: Vec<_> = self.session.layout().buses.iter().map(|b| b.goes.is_physical()).collect();
                let physical = all.iter().filter(|p| **p).count();
                let at = if bus.device.is_some() { physical.saturating_sub(1) } else { all.len() };
                self.sides[1].scroll_to_item(at);
                self.rename(Fader::Bus(index), window, cx)
            }
            Err(e) => self.problem = Some(e),
        }
        cx.notify();
    }

    pub fn toggle_source(&mut self, input: usize, from: From, text: &str) -> busmix_io::Result<()> {
        let layout = self.session.layout();
        let place = layout.input(input).ok_or("the input is gone")?;
        if let Some(there) = place.sources.iter().find(|s| s.from == from) {
            self.session.remove_source(there.index);
            return Ok(());
        }
        let (first, output) = (place.sources.is_empty(), matches!(from, From::Output | From::Daw | From::Sendspin));
        let device = matches!(from, From::Device(_));
        self.session.add_source(input, &Source::new(from))?;
        let strip = &self.controls().inputs[input];
        // Something new must go somewhere to be of use: a captured application would only fall silent. Microphones go
        // to calls, as playing them on speakers would howl.
        if first && !layout.buses.iter().any(|b| strip.routed(b.index)) {
            self.buses(!device).take(1).for_each(|b| strip.route(b, true));
        }
        if first && !output && self.fresh == Some(input) {
            let name: String = text.chars().take(60).collect();
            self.session.rename_input(input, &layout.free_name(&name))?;
        }
        Ok(())
    }

    /// Does what was chosen in the open list.
    pub fn act(&mut self, act: Act, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let (Act::End(device), Some(List::End(end))) = (&act, self.options.as_ref().map(|m| m.list)) {
            let connected = self.connect_end(end, device.clone());
            self.leave_options(window, cx);
            self.problem = connected.err();
            return;
        }
        let Some(list) = self.menu.as_ref().map(|m| m.list) else { return };
        if let (Act::Source(from), List::Sources(input)) = (&act, list) {
            // several can be chosen, so the list stays open
            self.problem = self.toggle_source(input, from.clone(), text).err();
            if *from == From::Sendspin && self.problem.is_none() {
                self.show_code(Strip::Input(input), window, cx);
            }
            cx.notify();
            return;
        }
        if let (Act::Hears(app, on), List::Listeners(bus)) = (&act, list) {
            // the same here
            self.problem = self.session.set_heard_by(bus, app, *on).err();
            cx.notify();
            return;
        }
        if let (Act::Streams, List::Sources(input)) = (&act, list) {
            self.open_menu(List::Streams(input), window, cx);
            return;
        }
        if let Act::Sound(sound) = act {
            // to try several while listening
            self.problem = self.session.set_sound(sound).err();
            cx.notify();
            return;
        }
        if let Act::Buffer(device, buffer) = act {
            self.problem = self.session.set_buffer(&device, buffer).err();
            cx.notify();
            return;
        }
        if let Act::OtherMicrophone(id) = act {
            self.session.set_microphone(id);
            self.open_menu(List::Settings, window, cx);
            return;
        }
        if let Act::Keep(input) = act {
            self.keep_at(input);
            let problem = self.problem.take();
            self.open_menu(List::Settings, window, cx);
            self.problem = problem;
            return;
        }
        if let Act::VolumeButtons(bus) = act {
            let chosen = self.session.set_volume_buttons(bus);
            self.open_menu(List::Settings, window, cx);
            self.problem = chosen.err();
            return;
        }
        if act == Act::Settings {
            self.open_menu(List::Settings, window, cx);
            return;
        }
        if let Act::Main(bus) = act {
            self.problem = self.session.set_main(bus).err();
            cx.notify();
            return;
        }
        if let Act::Buffers(device) = act {
            if let Some(menu) = &mut self.menu {
                menu.device = device;
                // what was pressed is gone
                window.focus(&menu.focus, cx);
            }
            cx.notify();
            return;
        }
        if let Act::Panel(device) = act {
            self.problem = platform::show_panel(&device).err();
            cx.notify();
            return;
        }
        if let (Act::Volume(on), List::Strip(Fader::Bus(b))) = (&act, list) {
            let done = self.session.set_device_volume(b, *on);
            self.close_menu(window, cx);
            self.problem = done.err();
            return;
        }
        if let (Act::Sendspin(on), List::Strip(Fader::Bus(b))) = (&act, list) {
            self.session.set_sendspin(b, *on);
            self.close_menu(window, cx);
            self.show_code(Strip::Bus(b), window, cx);
            return;
        }
        if let (Act::Sent(on), List::Strip(Fader::Bus(b))) = (&act, list) {
            self.close_menu(window, cx);
            self.send_vban(b, *on, window, cx);
            return;
        }
        self.close_menu(window, cx);
        let virtual_bus = |this: &Self, b: usize| match this.session.layout().bus(b).map(|b| b.goes.clone()) {
            Some(Goes::Virtual { microphone, daw }) => (microphone, daw),
            _ => (false, false),
        };
        let new = Bus::new(new_id(), String::new());
        let result = match (act, list) {
            (Act::Device(Some(bus), device), _) => {
                self.session.set_goes(bus, Goes::Device(device));
                Ok(())
            }
            (Act::Device(None, device), _) => {
                let name = if device == "default" { "Speakers" } else { text };
                self.add_bus(name, Bus { device: Some(device), ..new }, window, cx);
                return;
            }
            (kind @ (Act::Virtual | Act::Recorder), _) => {
                self.add_virtual(matches!(kind, Act::Recorder), window, cx);
                return;
            }
            (Act::Rename, List::Strip(fader)) => {
                self.rename(fader, window, cx);
                Ok(())
            }
            (Act::Microphone(microphone), List::Strip(Fader::Bus(b))) => {
                let (_, daw) = virtual_bus(self, b);
                self.session.set_goes(b, Goes::Virtual { microphone, daw });
                Ok(())
            }
            (Act::Daw(daw), List::Strip(Fader::Bus(b))) => {
                let (microphone, _) = virtual_bus(self, b);
                self.session.set_goes(b, Goes::Virtual { microphone, daw });
                Ok(())
            }
            (Act::Direct(source, on), _) => {
                self.session.set_direct(source, on);
                Ok(())
            }
            (Act::Duplicate, List::Strip(Fader::Input(i))) => self.session.duplicate_input(i).map(drop),
            (Act::Duplicate, List::Strip(Fader::Bus(b))) => self.session.duplicate_bus(b).map(drop),
            (Act::Place(to), List::Strip(fader)) => {
                if let Some(strip) = fader.strip() {
                    self.place_strip(strip, to);
                }
                Ok(())
            }
            (Act::Remove, List::Strip(Fader::Input(i))) => {
                self.session.remove_input(i);
                Ok(())
            }
            (Act::Remove, List::Strip(Fader::Bus(b))) => {
                self.session.remove_bus(b);
                Ok(())
            }
            _ => Ok(()),
        };
        self.problem = result.err();
        cx.notify();
    }

    /// Reads the audio side for the window with a strip's options, unless the mixer's just did. That one doesn't draw
    /// while it's covered.
    pub fn update_options(&mut self) {
        if self.is_read {
            // what was pressed a moment ago has to be seen
            self.layout = self.session.layout();
        } else {
            self.update();
        }
        self.is_read = false;
    }

    /// Reads the audio side.
    pub fn update(&mut self) {
        self.is_read = true;
        let time = self.timing.frame();
        let fall = time.as_secs_f32() * FALL;
        self.settle();
        self.sync_keys();
        self.status = self.session.status();
        #[cfg(any(test, feature = "pictures"))]
        if let Some(outputs) = self.pretend {
            let using = self.session.layout().buses[0].outputs.clone();
            let slot = &mut self.status.buses[0];
            (slot.name, slot.channels, slot.problem) = ("DeckLink Duo 2".into(), outputs, None);
            slot.using = if using.is_empty() { vec![1, 2] } else { using };
            (slot.device, slot.rate) = (Some("decklink".into()), 48_000);
            let ends = [&mut self.status.sends, &mut self.status.returns];
            for slot in ends.into_iter().flatten().filter(|s| !s.unused) {
                (slot.name, slot.channels, slot.problem) = ("UMC404 HD".into(), 4, None);
                slot.using = vec![3, 4];
            }
        }
        self.layout = self.session.layout();
        self.plugins = self.session.plugin_status();
        self.sendspins = self.layout.sendspins().map(|(s, id)| (s, self.session.sendspin(id))).collect();
        #[cfg(feature = "pictures")]
        for ((_, status), server) in self.sendspins.iter_mut().zip(std::iter::repeat(&self.pretend_paired)) {
            let Some(server) = server else { break };
            (status.server, status.streaming) = (Some(server.name.clone()), true);
            (status.paired, status.format) = (vec![server.clone()], [48_000, 16, 2]);
        }
        self.update_hearing();
        self.update_vban();
        self.update_scenes();
        self.update_recorders();
        self.remote.update();
        let options = self.options.as_ref().and_then(|m| m.list.tab()).map(|(_, tab)| tab);
        if let Some(List::Effects(strip)) = options {
            self.shown.update(strip.effects(self.session.controls()), fall);
        }
        if let Some(List::Loudness(strip)) = options {
            self.update_loudness(strip);
        }
        let controls = self.session.controls();
        if let Some(List::Insert(strip)) = options {
            let detour = strip.detour(controls);
            for (shown, level) in self.ends.iter_mut().zip([&detour.send, &detour.back]) {
                let peak = level.take_peaks().into_iter().fold(0.0, f32::max);
                *shown = (20.0 * peak.log10()).max(*shown - fall).clamp(Level::MIN_DB, Level::MAX_DB);
            }
        }
        if let Some(List::Sendspin(Strip::Input(input))) = self.menu.as_ref().map(|m| m.list)
            && let Some(source) = self.sendspin_source(input)
        {
            let peak = controls.sources[source].take_peaks().into_iter().fold(0.0, f32::max);
            self.ends[0] = (20.0 * peak.log10()).max(self.ends[0] - fall).clamp(Level::MIN_DB, Level::MAX_DB);
        }
        let effects = controls.inputs.iter().map(|s| &s.effects).chain(controls.buses.iter().map(|b| &b.effects));
        for (shown, effects) in self.reductions.iter_mut().zip(effects) {
            *shown = effects.compressor.take_reduction().max(*shown - fall).clamp(0.0, MOST);
        }
        let opens = time.as_secs_f32() * OPENS;
        for (shown, input) in self.gates.iter_mut().zip(&controls.inputs) {
            *shown = input.effects.gate.take_reduction().max(*shown - opens).max(0.0);
        }
        let levels = controls.inputs.iter().map(|s| &s.level).chain(controls.buses.iter().map(|b| &b.level));
        for (strip, (shown, level)) in self.meters.iter_mut().zip(levels).enumerate() {
            let peaks = level.take_peaks();
            for (shown, peak) in shown.iter_mut().zip(peaks) {
                *shown = (20.0 * peak.log10()).max(*shown - fall).clamp(Level::MIN_DB, Level::MAX_DB);
            }
            let used = match strip.checked_sub(INPUTS) {
                Some(bus) => self.layout.bus(bus).is_some(),
                None => self.layout.input(strip).is_some(),
            };
            if used {
                self.highest[strip].update(peaks, time.as_secs_f32(), fall);
                self.history.add(strip, peaks.into_iter().fold(0.0, f32::max));
            } else {
                // the next one in its place starts anew
                self.highest[strip] = Highest::default();
                self.history.forget(strip);
            }
        }
        self.history.advance(time.as_secs_f32());
        self.spectrum.update(controls, options, self.layout.sound.rate, time, fall);
        if let Some(List::Analyzer(strip)) = options {
            self.spectrum.tell(&self.highest[strip.place()]);
        }
    }
    /// The volume of a bus's device in percent, if its fader is that
    pub fn device_volume(&self, bus: usize) -> Option<u32> {
        #[cfg(feature = "pictures")]
        if self.layout.bus(bus).is_some_and(|b| b.device_volume) {
            return Some(40);
        }
        self.session.device_volume(bus)
    }
    /// How much a strip's compressor turns down, in dB
    pub fn reduction(&self, strip: Strip) -> f32 {
        match strip {
            Strip::Input(i) => self.reductions[i],
            Strip::Bus(b) => self.reductions[INPUTS + b],
        }
    }
    /// How far a strip's gate is open, from 0 to 1, if it's on
    pub fn gate(&self, strip: Strip) -> Option<f32> {
        let Strip::Input(i) = strip else { return None };
        let gate = &self.controls().inputs[i].effects.gate;
        let open = || 1.0 - (self.gates[i] / gate.range.get().max(1.0)).min(1.0);
        gate.on.load(Relaxed).then(open)
    }
    pub fn meter(&self, fader: Fader) -> [f32; CHANNELS] {
        match fader {
            Fader::Input(i) => self.meters[i],
            Fader::Bus(b) => self.meters[INPUTS + b],
            _ => [Level::MIN_DB; CHANNELS],
        }
    }

    pub fn report(&self) {
        let slots = || {
            let Status { sources, buses, sends, returns, .. } = &self.status;
            sources.iter().chain(buses).chain(sends).chain(returns)
        };
        println!("{}", self.timing.report());
        println!("audio glitches: {}", slots().map(|s| s.glitches).sum::<u64>());
    }

    pub fn nudge(&mut self, fader: Fader, by: f32, cx: &mut Context<Self>) {
        self.touch_key();
        let level = fader.level(self.controls());
        level.set_db(level.db() + by);
        cx.notify();
    }

    pub fn take(&mut self, fader: Fader, from: Point<Pixels>, clicks: usize, path: f32, up: bool) {
        let level = fader.level(self.controls());
        if clicks == 2 {
            level.set_db(0.0);
            self.drag = None;
        } else {
            let position = fader_position(level.db(), level.most());
            let path = if up { [f32::INFINITY, path] } else { [path, f32::INFINITY] };
            self.drag = Some(Drag { held: Held::Fader(fader), from, position: [position; 2], path });
        }
    }

    /// Turns a route on or off.
    pub fn switch_route(&mut self, from: Fader, to: usize, cx: &mut Context<Self>) {
        let controls = self.controls();
        from.send(controls, to, !from.routed(controls, to));
        cx.notify();
    }
    /// Changes a route's level. It isn't turned off by that, but on if it gets louder.
    pub fn nudge_route(&mut self, from: Fader, to: usize, by: f32, cx: &mut Context<Self>) {
        self.touch_key();
        let controls = self.controls();
        let Some(routes) = from.routes(controls) else { return };
        if from.routed(controls, to) {
            routes.set_db(to, (routes.db(to) + by).max(Level::MIN_DB + 1.0));
        } else if by > 0.0 {
            // with the level it had
            from.send(controls, to, true);
        }
        cx.notify();
    }
    pub fn take_route(&mut self, from: Fader, to: usize, at: Point<Pixels>) {
        let controls = self.controls();
        let Some(routes) = from.routes(controls) else { return };
        let db = routes.db(to);
        // one that's off is taken at the quiet end
        let position = if from.routed(controls, to) { route_position(db) } else { 0.0 };
        self.dragged = false;
        self.hold(Held::Route(from, to, db), at, [position; 2], [ROUTE_WIDTH, f32::INFINITY]);
    }

    pub fn hold(&mut self, held: Held, from: Point<Pixels>, position: [f32; 2], path: [f32; 2]) {
        self.drag = Some(Drag { held, from, position, path });
    }

    pub fn drag_to(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.let_go();
            return;
        }
        let across = drag.position[0] + (e.position.x - drag.from.x) / px(drag.path[0]);
        let up = drag.position[1] + (drag.from.y - e.position.y) / px(drag.path[1]);
        match drag.held {
            Held::Fader(fader) => {
                // the other one doesn't move
                let position = if drag.path[0].is_finite() { across } else { up };
                let level = fader.level(self.controls());
                level.set_db(fader_decibels(position, level.most()));
            }
            Held::Route(from, to, before) => {
                // a click that's not quite steady is still one
                if !self.dragged && (e.position.x - drag.from.x).abs() < px(3.) {
                    return;
                }
                let db = route_decibels(across);
                let (on, controls) = (db > Level::MIN_DB, self.session.controls());
                if let Some(routes) = from.routes(controls) {
                    // turned off by this, it keeps the level it had
                    routes.set_db(to, if on { db } else { before });
                }
                if on != from.routed(controls, to) {
                    from.send(controls, to, on);
                }
                self.dragged = true;
            }
            Held::Cell(from, to, at, before) => {
                if !self.dragged && (e.position.x - drag.from.x).abs() < px(3.) {
                    return;
                }
                let db = route_decibels(across);
                let on = db > Level::MIN_DB;
                self.set_cell(from, to, at, Cell { on, db: if on { db } else { before } });
                self.dragged = true;
            }
            Held::Dial(strip, dial) => dial.set_position(strip.effects(self.controls()), across),
            // counted from the top
            Held::Plugin(key) => self.session.move_plugin(key, (-up).round().max(0.0) as usize),
            Held::Point(strip, band) => band.move_to(strip.effects(self.controls()), across, up),
            Held::Late(bus, late) => late.set_position(self.lag(bus), across),
            Held::Delay(source) => self.drag_delay(source, across),
            Held::Split => self.move_split(across * self.width),
            Held::Strip(fader) => {
                if !self.dragged && (e.position.x - drag.from.x).abs() < px(4.) {
                    return;
                }
                let from = drag.from.x;
                self.dragged = true;
                self.move_strip(fader, from, e.position.x);
            }
            Held::Centre(from, to) => self.set_centre(from, to, 100.0 * across, cx),
        }
        cx.notify();
    }

    pub fn toggle(&mut self, fader: Fader, cx: &mut Context<Self>) {
        fader.level(self.controls()).mute.fetch_xor(true, Relaxed);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::STRIP_WIDTH;
    use busmix_io::{Crossing, DetourPlace};
    use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};

    /// Buses that need no device: `a` and `b` are virtual, and `out`'s device doesn't exist.
    const SETUP: &str = r#"
        input = [{ id = "tone", name = "Tone", to = ["a"], source = [{ from = { tone = 440.0 } }] }]
        [[bus]]
        id = "out"
        name = "Out"
        device = "nothing"
        [[bus]]
        id = "a"
        name = "First"
        [[bus]]
        id = "b"
        name = "Second"
    "#;

    fn open(file: Option<PathBuf>, cx: &mut TestAppContext) -> (Entity<Mixer>, &mut VisualTestContext) {
        // away from the plugins that this computer's mixer knows
        static HOME: std::sync::Once = std::sync::Once::new();
        HOME.call_once(|| {
            let home = std::env::temp_dir().join(format!("busmix-ui-{}", std::process::id()));
            // the other tests that read it wait here
            unsafe { std::env::set_var("BUSMIX_HOME", home) }
        });
        let session = Session::start(&Config::parse(SETUP).unwrap(), None).unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut mixer = Mixer::new(session, file, false, cx);
            mixer.show_in(window, cx);
            mixer
        });
        cx.simulate_resize(size(px(1500.), px(720.)));
        // only an active window tells when something loses the keyboard
        cx.update(|window, _| window.activate_window());
        (view, cx)
    }
    fn click(cx: &mut VisualTestContext, name: &'static str) {
        cx.run_until_parked();
        let bounds = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
    /// The window with a strip's options
    fn options(view: &Entity<Mixer>, cx: &mut VisualTestContext) -> VisualTestContext {
        cx.run_until_parked();
        let window = read(view, cx, |m| m.options_window).expect("no options");
        let mut cx = VisualTestContext::from_window(window, cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx
    }
    /// Opens it at one of its tabs.
    fn tab(
        view: &Entity<Mixer>,
        cx: &mut VisualTestContext,
        button: &'static str,
        tab: &'static str,
    ) -> VisualTestContext {
        click(cx, button);
        let mut options = options(view, cx);
        click(&mut options, tab);
        options
    }
    /// What it shows
    fn shown(view: &Entity<Mixer>, cx: &mut VisualTestContext) -> Option<List> {
        cx.run_until_parked();
        read(view, cx, |m| m.options.as_ref().map(|m| m.list))
    }
    fn read<T>(view: &Entity<Mixer>, cx: &mut VisualTestContext, f: impl FnOnce(&Mixer) -> T) -> T {
        view.read_with(cx, |m, _| f(m))
    }
    fn config(view: &Entity<Mixer>, cx: &mut VisualTestContext) -> Config {
        read(view, cx, |m| m.session.config())
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn buttons_reach_the_engine(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "route-input-0-1");
        click(cx, "route-input-0-2");
        assert_eq!(config(&view, cx).inputs[0].to, ["b"]);
        click(cx, "mute-input-0");
        click(cx, "solo-input-0");
        click(cx, "mute-bus-1");
        let now = config(&view, cx);
        assert!(now.inputs[0].mute && now.inputs[0].solo && now.buses[1].mute && !now.buses[0].mute);
        click(cx, "mute-input-0");
        assert!(!config(&view, cx).inputs[0].mute);
        // buses to buses, both kinds, but never in a circle
        click(cx, "route-bus-0-1");
        click(cx, "route-bus-1-2");
        click(cx, "route-bus-2-0");
        click(cx, "route-bus-2-1");
        let to: Vec<_> = config(&view, cx).buses.into_iter().map(|b| b.to).collect();
        assert_eq!(to, [vec!["a".to_owned()], vec!["b".into()], vec![]]);
        assert!(cx.debug_bounds("route-bus-1-1").is_none(), "a bus can't go to itself");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn faders_follow_the_mouse(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        cx.run_until_parked();
        let from = cx.debug_bounds("fader-input-0").unwrap().center();
        let db = |cx: &mut VisualTestContext| read(&view, cx, |m| m.controls().inputs[0].level.db());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        // out of the fader sideways: it stays taken
        cx.simulate_mouse_move(point(from.x + px(200.), from.y + px(50.)), MouseButton::Left, Modifiers::none());
        assert!((-25.0..-8.0).contains(&db(cx)));
        cx.simulate_mouse_move(point(from.x, from.y + px(900.)), MouseButton::Left, Modifiers::none());
        assert_eq!(db(cx), Level::MIN_DB);
        cx.simulate_mouse_move(point(from.x, from.y - px(900.)), MouseButton::Left, Modifiers::none());
        assert!((db(cx) - Level::MAX_DB).abs() < 0.01);
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(from, None, Modifiers::none());
        assert!((db(cx) - Level::MAX_DB).abs() < 0.01, "released");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn routes_have_levels(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let route = |cx: &mut VisualTestContext, from: Fader, to: usize| {
            read(&view, cx, |m| {
                let c = m.controls();
                (from.routed(c, to), from.routes(c).unwrap().db(to))
            })
        };
        let drag = |cx: &mut VisualTestContext, name: &'static str, moves: &[f32]| {
            cx.run_until_parked();
            let from = cx.debug_bounds(name).unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            let mut to = from;
            for x in moves {
                to = point(from.x + px(*x), from.y);
                cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
            }
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        let tone = Fader::Input(0);
        assert_eq!(cx.debug_bounds("route-input-0-1").unwrap().size.width, px(ROUTE_WIDTH));
        // let go over the button, which is no click
        drag(cx, "route-input-0-1", &[-20.]);
        let (on, db) = route(cx, tone, 1);
        assert!(on && (-12.0..-8.0).contains(&db), "{db}");
        // a shaky click turns it off, and the next one on, at that level
        drag(cx, "route-input-0-1", &[-2., 0.]);
        assert_eq!(route(cx, tone, 1), (false, db));
        click(cx, "route-input-0-1");
        assert_eq!(route(cx, tone, 1), (true, db));
        // all the way left is off, and doesn't lose the level
        drag(cx, "route-input-0-1", &[-30., -200.]);
        let (on, kept) = route(cx, tone, 1);
        assert!(!on && (kept - db).abs() < 0.01);
        // back at the start it's still no click
        click(cx, "route-input-0-1");
        drag(cx, "route-input-0-1", &[10., 0.]);
        assert!(route(cx, tone, 1).0);
        drag(cx, "route-input-0-1", &[200.]);
        assert_eq!(route(cx, tone, 1), (true, 0.0));
        // from off, it's turned on from the quiet end; other routes stay as they are
        drag(cx, "route-input-0-2", &[30.]);
        let (on, db) = route(cx, tone, 2);
        assert!(on && (-40.0..-20.0).contains(&db), "{db}");
        assert_eq!((route(cx, tone, 1), route(cx, tone, 0)), ((true, 0.0), (false, 0.0)));
        // between buses too, but not in a circle
        drag(cx, "route-bus-1-2", &[60.]);
        drag(cx, "route-bus-2-1", &[60.]);
        assert!(route(cx, Fader::Bus(1), 2).0 && !route(cx, Fader::Bus(2), 1).0);
        let saved = config(&view, cx);
        assert_eq!(saved.inputs[0].levels.keys().collect::<Vec<_>>(), ["b"]);
        assert_eq!(saved.buses[1].levels.keys().collect::<Vec<_>>(), ["b"]);

        // with the keyboard, after a drag that ended elsewhere
        drag(cx, "route-input-0-1", &[-20., 200.]);
        cx.simulate_keystrokes("left left left right");
        assert!((route(cx, tone, 1).1 + 2.0).abs() < 0.01);
        cx.simulate_keystrokes("space");
        // it counts when it's let go
        cx.simulate_event(gpui::KeyUpEvent { keystroke: gpui::Keystroke::parse("space").unwrap() });
        assert!(!route(cx, tone, 1).0);
        cx.simulate_keystrokes("left");
        assert!(!route(cx, tone, 1).0);
        cx.simulate_keystrokes("right");
        assert!(route(cx, tone, 1).0 && (route(cx, tone, 1).1 + 2.0).abs() < 0.01);
        for _ in 0..70 {
            cx.simulate_keystrokes("left");
        }
        assert!(route(cx, tone, 1).0 && (route(cx, tone, 1).1 + 59.0).abs() < 0.01);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn an_insert_is_set_in_its_panel(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let detour = |cx: &mut VisualTestContext| config(&view, cx).inputs[0].detour.clone();
        let list = |cx: &mut VisualTestContext| shown(&view, cx);
        let strip = Strip::Input(0);
        assert!(cx.debug_bounds("options-bus-1").is_some(), "buses have one too");
        let main = cx;
        let cx = &mut tab(&view, main, "options-input-0", "tab-insert");
        assert_eq!(list(cx), Some(List::Insert(strip)));
        click(cx, "insert-daw");
        click(cx, "insert-silent");
        assert!(detour(cx).daw && detour(cx).silent && detour(cx).on);
        assert!(cx.debug_bounds("device-send-input-0").is_none(), "there's no device to choose");
        click(cx, "insert-on");
        assert!(!detour(cx).on);
        click(cx, "insert-on");
        click(cx, "insert-dry");
        click(cx, "insert-device");
        assert_eq!(detour(cx), Default::default());

        // its list leads back to it, whatever is chosen
        for (end, device) in [(Fader::Send(strip), "a"), (Fader::Return(strip), "b")] {
            click(cx, if device == "a" { "device-send-input-0" } else { "device-return-input-0" });
            assert_eq!(list(cx), Some(List::End(end)));
            view.update_in(cx, |m, window, cx| m.act(Act::End(Some(device.into())), "", window, cx));
            assert_eq!(list(cx), Some(List::Insert(strip)));
        }
        read(&view, cx, |m| m.set_end_channels(Fader::Return(strip), &[3, 4]).unwrap());
        let now = detour(cx);
        assert_eq!((now.output.as_deref(), now.input.as_deref()), (Some("a"), Some("b")));
        assert_eq!((now.outputs.len(), now.inputs), (0, vec![3, 4]));
        click(cx, "device-return-input-0");
        cx.simulate_keystrokes("escape");
        assert_eq!(list(cx), Some(List::Insert(strip)));
        view.update_in(cx, |m, window, cx| {
            m.open_menu(List::End(Fader::Return(strip)), window, cx);
            m.act(Act::End(None), "", window, cx)
        });
        assert_eq!((detour(cx).input, detour(cx).inputs.len()), (None, 0));

        // the levels follow the mouse and the keys
        cx.run_until_parked();
        let slider = cx.debug_bounds("fader-send-input-0").expect("no level").center();
        cx.simulate_mouse_down(slider, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(slider.x - px(500.), slider.y), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(slider, MouseButton::Left, Modifiers::none());
        assert_eq!(detour(cx).send, Level::MIN_DB);
        assert_eq!(detour(cx).back, 0.0);

        cx.simulate_keystrokes("escape");
        assert_eq!(list(cx), None);
        // with more channels it only says why it rests
        view.update(cx, |m, _| m.session.set_channels(strip, 4)).unwrap();
        cx.run_until_parked();
        let cx = &mut tab(&view, main, "options-input-0", "tab-insert");
        assert!(cx.debug_bounds("insert-daw").is_none());
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn a_recorder_is_added_and_records(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let show = |cx: &mut VisualTestContext| {
            std::thread::sleep(Duration::from_millis(20));
            view.update(cx, |m, cx| {
                m.update();
                cx.notify();
            });
            cx.run_until_parked();
        };
        let until = |cx: &mut VisualTestContext, what: &str, is: &dyn Fn(&Mixer) -> bool| {
            let started = std::time::Instant::now();
            while !read(&view, cx, is) {
                assert!(started.elapsed() < Duration::from_secs(8), "{what}");
                show(cx);
            }
        };
        click(cx, "add-virtual");
        click(cx, "choice-Recorder");
        cx.simulate_keystrokes("enter");
        let b = read(&view, cx, |m| m.session.layout().buses.last().unwrap().index);
        assert_eq!((b, config(&view, cx).buses[b].recorder.clone()), (3, Some(Recorder::default())));
        // not among the user's own
        let folder = std::env::temp_dir().join(format!("busmix-ui-records-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let ours = Recorder { folder: Some(folder.clone()), ..Default::default() };
        read(&view, cx, |m| m.session.set_recorder(b, ours)).unwrap();
        show(cx);
        assert_eq!(read(&view, cx, |m| m.recorder_kind(b)), Some(("Recorder", false)));

        click(cx, "recorder-3");
        click(cx, "recorder-format-FLAC");
        show(cx);
        click(cx, "recorder-quality-16 bit");
        let format = |cx: &mut VisualTestContext| toml::to_string(&config(&view, cx).buses[b].recorder).unwrap();
        assert!(format(cx).starts_with("format = \"flac\"\nquality = 16\n"), "{}", format(cx));
        click(cx, "recorder-close");

        click(cx, "record-3");
        until(cx, "it records", &|m| m.session.recorder(b).length > Duration::from_millis(200));
        show(cx);
        assert_eq!(read(&view, cx, |m| m.recorder_kind(b)), Some(("Recording", true)));
        // nothing can be changed now
        click(cx, "recorder-3");
        assert!(cx.debug_bounds("recorder-format-WAV").is_none() && cx.debug_bounds("recorder-folder").is_none());
        click(cx, "recorder-close");
        click(cx, "record-3");
        // it's found again on the disk
        let found = |m: &Mixer| m.recorders.last(b).iter().any(|f| f.length.is_some_and(|l| l.as_millis() > 200));
        until(cx, "the last ones", &found);
        click(cx, "recorder-3");
        assert!(cx.debug_bounds("recorder-show-0").is_some() && cx.debug_bounds("recorder-show-1").is_none());
        click(cx, "recorder-close");

        // where nothing can be written
        std::fs::remove_dir_all(&folder).unwrap();
        click(cx, "record-3");
        show(cx);
        assert_eq!(read(&view, cx, |m| m.recorder_kind(b)), Some(("Stopped", true)));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn vban_streams_are_chosen_and_sent(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let list = |cx: &mut VisualTestContext| read(&view, cx, |m| m.menu.as_ref().map(|m| m.list));
        let show = |cx: &mut VisualTestContext| {
            view.update(cx, |m, cx| {
                m.update();
                cx.notify();
            });
            cx.run_until_parked();
        };
        let type_in = |cx: &mut VisualTestContext, field: &'static str, text: &str| {
            click(cx, field);
            cx.simulate_input(text);
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
        };
        let port = {
            let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap().port().to_string()
        };

        // a bus that isn't sent anywhere yet
        view.update_in(cx, |m, window, cx| {
            m.open_menu(List::Strip(Fader::Bus(1)), window, cx);
            m.act(Act::Sent(true), "", window, cx);
        });
        assert_eq!(list(cx), Some(List::Sent(1)));
        show(cx);
        type_in(cx, "vban-address-0", "studio");
        assert!(config(&view, cx).buses[1].vban.places.is_empty());
        type_in(cx, "vban-port-0", &port);
        type_in(cx, "vban-name-0", "Tone");
        type_in(cx, "vban-address-0", "127.0.0.1");
        click(cx, "vban-bits-0-24");
        show(cx);
        let sent = config(&view, cx).buses[1].vban.clone();
        let place = &sent.places[0];
        assert_eq!((place.address.to_string(), place.port.to_string()), ("127.0.0.1".into(), port.clone()));
        assert_eq!((sent.on, place.name.as_str(), place.bits), (true, "Tone", 24));
        // a second one is only there once it has an address
        click(cx, "vban-place");
        assert_eq!(config(&view, cx).buses[1].vban.places.len(), 1);
        click(cx, "vban-remove-1");
        click(cx, "vban-close");
        click(cx, "vban-bus-1");
        assert_eq!(list(cx), Some(List::Sent(1)));

        // a new input that gets it
        view.update_in(cx, |m, window, cx| m.add_input(window, cx));
        view.update_in(cx, |m, window, cx| m.act(Act::Streams, "", window, cx));
        assert_eq!(list(cx), Some(List::Streams(1)));
        type_in(cx, "vban-port", "80");
        assert_eq!(config(&view, cx).vban_port.port, 6980);
        type_in(cx, "vban-port", &port);
        assert_eq!(config(&view, cx).vban_port.port.to_string(), port);
        for _ in 0..3000 {
            show(cx);
            if cx.debug_bounds("vban-stream-Tone").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        click(cx, "vban-stream-Tone");
        let input = config(&view, cx).inputs.swap_remove(1);
        let From::Vban(stream) = &input.sources[0].from else { panic!("{input:?}") };
        assert_eq!((input.name.as_str(), stream.name.as_str(), &input.to), ("Tone 2", "Tone", &vec!["out".to_owned()]));
        show(cx);
        click(cx, "vban-stream-Tone");
        assert!(config(&view, cx).inputs[1].sources.is_empty());

        // one that isn't arriving
        type_in(cx, "vban-name", "Later");
        type_in(cx, "vban-from", "192.0.2.7");
        click(cx, "vban-add");
        click(cx, "vban-close");
        show(cx);
        assert_eq!(config(&view, cx).inputs[1].sources.len(), 1);
        let source = read(&view, cx, |m| m.layout.input(1).unwrap().sources[0].index);
        click(cx, format!("vban-source-{source}").leak());
        assert_eq!(list(cx), Some(List::Stream(source)));
        let slider = cx.debug_bounds("vban-delay").unwrap();
        cx.simulate_mouse_down(slider.center(), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(slider.center() + point(px(400.), px(0.)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(slider.center(), MouseButton::Left, Modifiers::none());
        assert_eq!(config(&view, cx).inputs[1].sources[0].delay, 200);
        cx.simulate_keystrokes("left");
        assert_eq!(config(&view, cx).inputs[1].sources[0].delay, 195);
        click(cx, "vban-another");
        assert_eq!(list(cx), Some(List::Streams(1)));
        view.update_in(cx, |m, window, cx| m.open_menu(List::Stream(source), window, cx));
        click(cx, "vban-remove");
        assert_eq!((list(cx), config(&view, cx).inputs[1].sources.len()), (None, 0));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn strips_are_sendspin_devices(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let list = |cx: &mut VisualTestContext| read(&view, cx, |m| m.menu.as_ref().map(|m| m.list));
        let code = |cx: &mut VisualTestContext, id: &'static str| {
            // it's the supervisor that makes the device, which takes a while on a busy computer
            for _ in 0..3000 {
                let code = read(&view, cx, |m| m.session.sendspin(id).code);
                if !code.is_empty() {
                    view.update(cx, |m, cx| {
                        m.update();
                        cx.notify();
                    });
                    cx.run_until_parked();
                    return code;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("no code for {id}")
        };
        // as the only source, it isn't what names the input
        view.update_in(cx, |m, window, cx| m.add_input(window, cx));
        view.update_in(cx, |m, window, cx| m.act(Act::Source(From::Sendspin), "Sendspin", window, cx));
        assert_eq!(list(cx), Some(List::Sendspin(Strip::Input(1))));
        let now = config(&view, cx).inputs.swap_remove(1);
        assert_eq!((now.name.as_str(), &now.sources[0].from, now.to), ("Input", &From::Sendspin, vec!["out".into()]));
        let id: &'static str = now.id.leak();
        let first = code(cx, id);
        click(cx, "sendspin-copy");
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some(first.as_str()));
        click(cx, "sendspin-new");
        assert_ne!(code(cx, id), first);
        click(cx, "sendspin-close");
        assert_eq!(list(cx), None);
        click(cx, "sendspin-input-1");
        assert_eq!(list(cx), Some(List::Sendspin(Strip::Input(1))));
        assert!(cx.debug_bounds("sendspin-another").is_none(), "nobody is paired");

        // a bus of any kind
        for (bus, id) in [(0, "out"), (1, "a")] {
            view.update_in(cx, |m, window, cx| {
                m.open_menu(List::Strip(Fader::Bus(bus)), window, cx);
                m.act(Act::Sendspin(true), "", window, cx);
            });
            assert_eq!(list(cx), Some(List::Sendspin(Strip::Bus(bus))));
            code(cx, id);
        }
        assert!(config(&view, cx).buses[1].sendspin);
        view.update_in(cx, |m, window, cx| {
            m.open_menu(List::Strip(Fader::Bus(1)), window, cx);
            m.act(Act::Sendspin(false), "", window, cx);
        });
        assert_eq!(list(cx), None);
        // a copy has its own place in the network, so it isn't one yet
        read(&view, cx, |m| m.session.duplicate_input(1).unwrap());
        assert!(config(&view, cx).inputs[2].sources.is_empty());
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn remote_control_is_set_in_its_panel(cx: &mut TestAppContext) {
        use busmix_remote::Settings;
        let folder = std::env::temp_dir().join(format!("busmix-ui-remote-{}", std::process::id()));
        let setup = folder.join(files::SETUP);
        let file = Settings::beside(&setup);
        let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let first = Settings { port: free(), ..Settings::default() };
        first.save(&file).unwrap();
        let (view, cx) = open(Some(setup), cx);
        let summary = |cx: &mut VisualTestContext| read(&view, cx, |m| m.remote.summary());
        let until = |cx: &mut VisualTestContext, wanted: &str| {
            for _ in 0..300 {
                std::thread::sleep(Duration::from_millis(10));
                view.update(cx, |m, cx| {
                    m.remote.update();
                    cx.notify();
                });
                cx.run_until_parked();
                if summary(cx).0 == wanted {
                    return;
                }
            }
            panic!("{:?} instead of {wanted}", summary(cx));
        };
        assert_eq!(summary(cx).0, "Remote: off");
        click(cx, "remote");
        assert!(cx.debug_bounds("remote-port").is_none());
        click(cx, "remote-on");
        assert_eq!(Settings::load(&file).unwrap(), Settings { on: true, ..first.clone() });
        assert!(cx.debug_bounds("remote-network").is_some() && cx.debug_bounds("remote-password").is_none());
        let connect = |port: u16| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
        for _ in 0..300 {
            if connect(first.port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(connect(first.port));
        click(cx, "remote-meters-25");
        assert_eq!(Settings::load(&file).unwrap().meters, 25);
        // one that can't be is explained, and changes nothing
        for wrong in ["80", "a lot", "70000"] {
            click(cx, "remote-port");
            cx.simulate_input(wrong);
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            assert!(cx.debug_bounds("remote-port").is_some(), "no longer typing");
            assert_eq!(Settings::load(&file).unwrap().port, first.port);
        }
        // taken: it says so until there's another one, which a click elsewhere takes too
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        click(cx, "remote-port");
        cx.simulate_input(&taken.local_addr().unwrap().port().to_string());
        cx.simulate_keystrokes("enter");
        until(cx, "Remote: not on");
        let other = free();
        click(cx, "remote-port");
        cx.simulate_input(&other.to_string());
        cx.simulate_click(point(px(900.), px(100.)), Modifiers::none());
        cx.run_until_parked();
        assert!(read(&view, cx, |m| m.menu.is_none()));
        until(cx, "Remote: on");
        assert_eq!(Settings::load(&file).unwrap().port, other);
        // the keyboard is back where it was, and the panel opens again
        click(cx, "remote");
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.menu.is_none()));
        click(cx, "remote");
        click(cx, "remote-on");
        assert!(!Settings::load(&file).unwrap().on);
        until(cx, "Remote: off");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn opening_and_closing_are_set_in_a_panel(cx: &mut TestAppContext) {
        use crate::login::{Choices, State};
        let folder = std::env::temp_dir().join(format!("busmix-ui-login-{}", std::process::id()));
        let (view, cx) = open(Some(folder.join(files::SETUP)), cx);
        let state = |cx: &mut VisualTestContext| read(&view, cx, |m| m.login.state);
        assert_eq!(state(cx), Some(State::Off));
        click(cx, "settings");
        click(cx, "login-on");
        assert_eq!((state(cx), login::state()), (Some(State::On), Some(State::On)));
        // from the icon's menu
        login::toggle();
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        assert_eq!(state(cx), Some(State::Off));
        assert!(cx.debug_bounds("login-window").is_none());
        click(cx, "login-on");
        let steps = [
            ("close-quits", false, false),
            ("login-window", false, true),
            ("close-hides", true, true),
            ("login-hidden", true, false),
        ];
        for (button, close_hides, login_shows) in steps {
            click(cx, button);
            let wanted = Choices { close_hides, login_shows, inputs_share: None };
            let kept = Login::new(Some(&folder.join(files::SETUP))).choices;
            assert_eq!((read(&view, cx, |m| m.login.choices), kept), (wanted, wanted));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn the_system_is_kept_at_an_output(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "settings");
        assert!(cx.debug_bounds("output-input").is_none());
        // without an input for it, there's a new one
        click(cx, "output-on");
        let now = config(&view, cx);
        let new = now.inputs.last().unwrap();
        assert_eq!((now.inputs.len(), new.name.as_str(), now.output.as_ref()), (2, "System audio", Some(&new.id)));
        assert_eq!((new.sources.len(), new.to.as_slice()), (1, &["out".to_owned()][..]));
        // what the volume buttons control
        click(cx, "output-volume");
        click(cx, "choice-Second");
        assert_eq!(config(&view, cx).volume_buttons.as_deref(), Some("b"));
        click(cx, "output-volume");
        click(cx, "choice-Main output");
        assert_eq!(config(&view, cx).volume_buttons, None);
        // another one
        click(cx, "output-input");
        click(cx, "choice-New virtual input");
        let two = config(&view, cx);
        assert_eq!((two.inputs.len(), two.output.as_ref()), (3, Some(&two.inputs[2].id)));
        click(cx, "output-input");
        click(cx, "choice-System audio");
        assert_eq!(config(&view, cx).output, now.output);
        // off, and on again with what's there
        click(cx, "output-on");
        assert_eq!(config(&view, cx).output, None);
        click(cx, "output-on");
        assert_eq!((config(&view, cx).output, config(&view, cx).inputs.len()), (now.output, 3));
        // each choice is a step
        for (output, inputs) in [(None, 3), (Some(1), 3), (Some(2), 3), (Some(1), 2)] {
            view.update(cx, |m, _| m.session.undo().unwrap());
            let is = config(&view, cx);
            assert_eq!((is.inputs.len(), is.output), (inputs, output.map(|o: usize| two.inputs[o].id.clone())));
        }
        // a window without room for all of it
        cx.simulate_resize(size(px(1500.), px(400.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-panel").is_none_or(|b| b.size.height <= px(384.)));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn faders_go_up_as_far_as_chosen(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let levels = |cx: &mut VisualTestContext| {
            read(&view, cx, |m| {
                let c = m.controls();
                (c.inputs[0].level.db().round(), c.buses[0].level.db().round(), c.sources[0].db().round())
            })
        };
        let up = |cx: &mut VisualTestContext, name: &'static str| {
            cx.run_until_parked();
            let from = cx.debug_bounds(name).unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(point(from.x + px(900.), from.y - px(900.)), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
        };
        // one that's alone shows its volume only when it was changed
        read(&view, cx, |m| m.controls().sources[0].set_db(-3.0));
        click(cx, "settings");
        click(cx, "faders-36");
        // that's all faders of strips, and no others
        cx.simulate_keystrokes("escape");
        ["fader-input-0", "fader-bus-0", "fader-source-0"].into_iter().for_each(|name| up(cx, name));
        assert_eq!((levels(cx), config(&view, cx).faders.most), ((36.0, 36.0, 12.0), 36.0));
        click(cx, "settings");
        click(cx, "faders-6");
        assert_eq!((levels(cx), config(&view, cx).faders.most), ((6.0, 6.0, 12.0), 6.0));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn a_new_version_is_shown(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("busmix-ui-updates-{}", std::process::id()));
        let (view, cx) = open(Some(folder.join(files::SETUP)), cx);
        let state = |cx: &mut VisualTestContext| read(&view, cx, |m| m.updates.clone().unwrap());
        assert!(cx.debug_bounds("update").is_none());
        updates::system::pretend(Some("99.0.0"));
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        assert_eq!(state(cx).found.as_deref(), Some("99.0.0"));
        click(cx, "update");
        // what it found by itself only then has a window
        assert_eq!(updates::state().unwrap().checked.as_deref(), Some("today at 9:13"));
        click(cx, "settings");
        click(cx, "updates-on");
        assert!(!state(cx).on && !updates::state().unwrap().on);
        updates::system::pretend(None);
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        assert!(cx.debug_bounds("update").is_none() && cx.debug_bounds("updates-check").is_some());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn an_input_gets_several_sources(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "add-input");
        // this list has nothing found by chance: it's always there
        click(cx, "choice-Show as an output in other apps");
        let new = config(&view, cx).inputs.swap_remove(1);
        assert_eq!((new.name.as_str(), &new.to), ("Input", &vec!["out".to_owned()]));
        assert!(read(&view, cx, |m| m.menu.is_some()), "it stays open for more");
        // an app that isn't there: nothing is recorded
        let from = From::App("no-such-app".into());
        view.update(cx, |m, _| m.toggle_source(1, from.clone(), "No such app")).unwrap();
        let sources: Vec<_> = config(&view, cx).inputs[1].sources.iter().map(|s| s.from.clone()).collect();
        assert_eq!(sources, [From::Output, from]);
        cx.simulate_keystrokes("escape");
        // both have a volume now
        cx.run_until_parked();
        let slider = cx.debug_bounds("fader-source-2").expect("no volume").center();
        cx.simulate_mouse_down(slider, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(slider.x - px(99.), slider.y), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(slider, MouseButton::Left, Modifiers::none());
        assert_eq!(config(&view, cx).inputs[1].sources[1].gain, Level::MIN_DB);
        click(cx, "add-source-1");
        click(cx, "choice-Show as an output in other apps");
        assert_eq!(config(&view, cx).inputs[1].sources.len(), 1);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn buses_come_go_and_change_names(cx: &mut TestAppContext) {
        let file = std::env::temp_dir().join(format!("busmix-ui-test-{}.toml", std::process::id()));
        let (view, cx) = open(Some(file.clone()), cx);
        let names = |cx: &mut VisualTestContext| -> Vec<String> {
            config(&view, cx).buses.into_iter().map(|b| b.name).collect()
        };
        click(cx, "menu-bus-1");
        click(cx, "choice-Rename");
        cx.simulate_input("Team calls");
        cx.simulate_keystrokes("enter");
        assert_eq!(names(cx), ["Out", "Team calls", "Second"]);
        // cancelled, left empty, and ended by a click
        click(cx, "menu-bus-1");
        click(cx, "choice-Rename");
        cx.simulate_input("x");
        cx.simulate_keystrokes("escape");
        click(cx, "menu-bus-1");
        click(cx, "choice-Rename");
        cx.simulate_keystrokes("backspace enter");
        assert_eq!(names(cx)[1], "Team calls");
        click(cx, "menu-input-0");
        click(cx, "choice-Rename");
        cx.simulate_input("Guitar");
        click(cx, "mute-bus-2");
        assert_eq!(config(&view, cx).inputs[0].name, "Guitar");
        assert!(read(&view, cx, |m| m.renaming.is_none()));

        click(cx, "menu-bus-1");
        click(cx, "choice-Duplicate");
        assert_eq!(config(&view, cx).inputs[0].to.len(), 2, "the copy gets the same");
        click(cx, "menu-bus-1");
        click(cx, "choice-Remove bus");
        assert_eq!(names(cx), ["Out", "Second", "Team calls 2"]);
        // a click beside the list closes it, and does nothing else
        click(cx, "menu-bus-2");
        click(cx, "mute-input-0");
        assert!(read(&view, cx, |m| m.menu.is_none()) && !config(&view, cx).inputs[0].mute);

        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        let saved = Config::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(saved, config(&view, cx));
        assert_eq!(saved.inputs[0].name, "Guitar");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn a_gate_shows_how_far_it_is_open(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        view.update(cx, |m, _| {
            let strip = Strip::Input(0);
            assert_eq!(m.gate(strip), None);
            m.controls().inputs[0].effects.gate.on.store(true, Relaxed);
            for (down, open) in [(0.0, 1.0), (10.0, 0.75), (40.0, 0.0), (60.0, 0.0)] {
                m.gates[0] = down;
                assert_eq!(m.gate(strip), Some(open), "{down} dB");
            }
            // one that turns nothing down is open
            m.controls().inputs[0].effects.gate.range.set(0.0);
            m.gates[0] = 0.0;
            assert_eq!(m.gate(strip), Some(1.0));
            m.controls().buses[0].effects.gate.on.store(true, Relaxed);
            assert_eq!(m.gate(Strip::Bus(0)), None, "buses have none");
            // the light comes on again in a moment
            m.gates[0] = 40.0;
            m.update();
            let before = m.gates[0];
            std::thread::sleep(Duration::from_millis(50));
            m.update();
            assert!(m.gates[0] <= before - 9.9, "{before} dB, then {}", m.gates[0]);
        });
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn badges_say_what_is_in_use_and_open_it(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let shown = |cx: &mut VisualTestContext| shown(&view, cx);
        let strip = Strip::Input(0);
        read(&view, cx, |m| {
            let effects = strip.effects(m.controls());
            let mine = [&effects.noise.on, &effects.gate.on, &effects.equalizer.on];
            mine.iter().chain(&[&effects.compressor.on, &effects.ducking.on]).for_each(|on| on.store(true, Relaxed));
            let place = DetourPlace { output: Some("nothing".into()), ..Default::default() };
            m.session.set_detour(strip, place).unwrap();
            strip.detour(m.controls()).on.store(true, Relaxed);
        });
        view.update(cx, |m, cx| {
            m.set_cell(Fader::Input(0), End::Bus(1), (0, 1), Cell { on: true, db: -6.0 });
            m.update();
            cx.notify();
        });
        cx.run_until_parked();
        // all of an input fit below the button, but for plugins, which there are none of
        let line = cx.debug_bounds("options-input-0").unwrap();
        let names =
            ["badge-noise-input-0", "badge-gate-input-0", "badge-equalizer-input-0", "badge-compressor-input-0"];
        let more = ["badge-insert-input-0", "badge-ducking-input-0", "badge-matrix-input-0"];
        for name in names.into_iter().chain(more) {
            let badge = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"));
            assert!(badge.top() > line.bottom() && badge.bottom() <= line.bottom() + px(35.), "{name}: {badge:?}");
            assert!(badge.left() >= line.left() && badge.right() <= line.right(), "{name}: {badge:?}");
        }
        assert!(cx.debug_bounds("badge-plugins-input-0").is_none() && cx.debug_bounds("badge-limiter-bus-0").is_none());
        click(cx, "badge-gate-input-0");
        assert_eq!(shown(cx), Some(List::Effects(strip)));
        for (name, list) in [
            ("tab-matrix", List::Matrix(Fader::Input(0))),
            ("tab-plugins", List::Plugins(Fader::Input(0))),
            ("tab-insert", List::Insert(strip)),
            ("tab-analyzer", List::Analyzer(strip)),
            ("tab-effects", List::Effects(strip)),
        ] {
            click(&mut options(&view, cx), name);
            assert_eq!(shown(cx), Some(list));
        }
        options(&view, cx).simulate_keystrokes("escape");
        assert_eq!(shown(cx), None);
        click(cx, "badge-matrix-input-0");
        assert_eq!(shown(cx), Some(List::Matrix(Fader::Input(0))));
        options(&view, cx).simulate_keystrokes("escape");
        // that device isn't there, which takes a moment to find out, so the insert is what Options opens
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(50));
            let found = view.update(cx, |m, cx| {
                m.update();
                cx.notify();
                m.end_problem(Fader::Send(strip)).is_some()
            });
            if found {
                break;
            }
        }
        click(cx, "options-input-0");
        assert_eq!(shown(cx), Some(List::Insert(strip)));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn sound_can_be_seen(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        // a tone of 440 Hz, which has to arrive first
        let wait = |cx: &mut VisualTestContext, what: &str, seen: &dyn Fn(&Mixer) -> bool| {
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(20));
                view.update(cx, |m, cx| {
                    m.update();
                    cx.notify();
                });
                cx.run_until_parked();
                if read(&view, cx, seen) {
                    return;
                }
            }
            panic!("no {what}");
        };
        let list = |cx: &mut VisualTestContext| shown(&view, cx);
        assert!(cx.debug_bounds("peak-bus-0").is_none(), "nothing goes there");
        wait(cx, "peak", &|m| m.highest[0].lines()[0] > -30.0);
        assert!(cx.debug_bounds("peak-input-0").is_some());
        view.update(cx, |m, _| m.controls().inputs[0].level.mute.store(true, Relaxed));
        wait(cx, "silence", &|m| m.meters[0][0] <= Level::MIN_DB);
        click(cx, "peak-input-0");
        assert!(cx.debug_bounds("peak-input-0").is_none(), "it's forgotten");
        view.update(cx, |m, _| m.controls().inputs[0].level.mute.store(false, Relaxed));

        click(cx, "wave-input-0");
        assert_eq!(list(cx), Some(List::Analyzer(Strip::Input(0))));
        let main = cx;
        let cx = &mut options(&view, main);
        wait(cx, "tone", &|m| m.spectrum.loudest().is_some_and(|hz| (hz - 440.0).abs() < 2.0));
        // and it stays in the past, which has gaps if frames take long
        let earlier = |m: &Mixer| (10..30).map(|i| m.spectrum.past(i as f32 / 10.0)).find(|(_, db)| *db > -30.0);
        wait(cx, "second", &|m| earlier(m).is_some());
        assert!((read(&view, cx, |m| earlier(m).unwrap().0) - crate::effects::across(440.0)).abs() < 0.01);
        assert!(read(&view, cx, |m| m.spectrum.past(9.9).1) <= -80.0, "nothing is known from before it was opened");
        let past = cx.debug_bounds("analyzer-spectrogram").unwrap();
        let at = past.origin + point(past.size.width * 0.75, past.size.height * 0.25);
        cx.simulate_mouse_move(at, None, Modifiers::none());
        let (x, ago) = read(&view, cx, |m| m.spectrum.pointer().unwrap());
        assert!((x - 0.75).abs() < 0.01 && (ago.unwrap() - 2.5).abs() < 0.05, "{x} {ago:?}");
        let graph = cx.debug_bounds("analyzer-frequencies").unwrap();
        cx.simulate_mouse_move(graph.center(), None, Modifiers::none());
        let (x, ago) = read(&view, cx, |m| m.spectrum.pointer().unwrap());
        assert!((x - 0.5).abs() < 0.01 && ago.is_none());
        cx.simulate_mouse_move(graph.origin - point(px(5.), px(5.)), None, Modifiers::none());
        assert_eq!(read(&view, cx, |m| m.spectrum.pointer()), None);
        // a stopped picture stays, and goes on
        wait(cx, "tone", &|m| m.spectrum.loudest().is_some());
        click(cx, "analyzer-freeze");
        view.update(cx, |m, _| m.controls().inputs[0].level.mute.store(true, Relaxed));
        wait(cx, "silence", &|m| m.meters[0][0] <= Level::MIN_DB);
        assert!(read(&view, cx, |m| m.spectrum.loudest()).is_some());
        click(cx, "analyzer-freeze");
        wait(cx, "silence", &|m| m.spectrum.loudest().is_none());
        // before the fader it's still there
        click(cx, "tab-effects");
        wait(cx, "tone", &|m| m.spectrum.loudest().is_some_and(|hz| (hz - 440.0).abs() < 2.0));
        cx.simulate_keystrokes("escape");
        wait(main, "end", &|m| m.spectrum.loudest().is_none());
    }

    fn right_click(cx: &mut VisualTestContext, name: &'static str) {
        cx.run_until_parked();
        let at = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}")).center();
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn a_right_click_types_a_value(cx: &mut TestAppContext) {
        let (view, main) = open(None, cx);
        let cx = &mut *main;
        let gain = |cx: &mut VisualTestContext| config(&view, cx).inputs[0].gain;
        right_click(cx, "fader-input-0");
        cx.simulate_input("-12,5");
        cx.simulate_keystrokes("enter");
        assert!((gain(cx) + 12.5).abs() < 0.01);
        assert!(read(&view, cx, |m| m.typing.is_none() && m.drag.is_none() && m.menu.is_none()));
        // it was one step
        view.update(cx, |m, _| m.session.undo().unwrap());
        assert_eq!(gain(cx), 0.0);
        view.update(cx, |m, _| m.session.redo().unwrap());
        assert!((gain(cx) + 12.5).abs() < 0.01);
        // the whole number is typed over, and Escape or nonsense leaves it
        for (text, end) in [("3", "escape"), ("loud", "enter"), ("", "enter")] {
            right_click(cx, "fader-input-0");
            cx.simulate_input(text);
            cx.simulate_keystrokes(end);
            assert!((gain(cx) + 12.5).abs() < 0.01, "{text}");
        }
        // more than it has, and by the keyboard alone
        right_click(cx, "fader-input-0");
        cx.simulate_input("99");
        // another one's click keeps it
        right_click(cx, "fader-bus-1");
        assert!((gain(cx) - Level::MAX_DB).abs() < 0.01);
        cx.simulate_input("off");
        click(cx, "mute-bus-1");
        let bus = config(&view, cx).buses[1].clone();
        assert!(bus.gain <= Level::MIN_DB && bus.mute);
        // both were steps of their own
        view.update(cx, |m, _| m.session.undo().unwrap());
        let bus = config(&view, cx).buses[1].clone();
        assert!(bus.gain <= Level::MIN_DB && !bus.mute);
        view.update(cx, |m, _| m.session.undo().unwrap());
        assert_eq!(config(&view, cx).buses[1].gain, 0.0);

        let cx = &mut tab(&view, main, "options-input-0", "tab-effects");
        let effects = |cx: &mut VisualTestContext| config(&view, cx).inputs[0].clone();
        right_click(cx, "dial-Threshold");
        cx.simulate_input("-20.5 dB");
        // on to the ratio, the attack, and back
        cx.simulate_keystrokes("tab");
        cx.simulate_input("4:1");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("0.05 s");
        cx.simulate_keystrokes("shift-tab");
        cx.simulate_input("5");
        cx.simulate_keystrokes("enter");
        let now = effects(cx).compressor;
        assert_eq!((now.threshold, now.ratio, now.attack), (-20.5, 5.0, 50.0));
        assert!(read(&view, cx, |m| m.typing.is_none()));
        // the slider has the keyboard again
        right_click(cx, "point-HighMid");
        assert_eq!(read(&view, cx, |m| m.band), Band::HighMid);
        cx.simulate_input("4.5");
        cx.simulate_keystrokes("shift-tab");
        cx.simulate_input("3,25k");
        cx.simulate_keystrokes("enter");
        let now = effects(cx).equalizer;
        assert_eq!((now.mid, now.mid_gain), (3250.0, 4.5));
        right_click(cx, "point-Cut");
        cx.simulate_input("1");
        cx.simulate_keystrokes("enter");
        assert_eq!(effects(cx).equalizer.cut, 20.0, "the least");
        // closing the window keeps what's typed
        right_click(cx, "dial-Makeup");
        cx.simulate_input("7");
        view.update(cx, |m, cx| m.close_options(cx));
        assert_eq!(config(&view, main).inputs[0].compressor.makeup, 7.0);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn strips_are_put_in_order(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        view.update(cx, |m, cx| {
            for name in ["Voice", "Film"] {
                m.session.add_input(&Input::new(new_id(), name.into())).unwrap();
            }
            cx.notify();
        });
        let names = |cx: &mut VisualTestContext| {
            let now = config(&view, cx);
            let inputs: Vec<_> = now.inputs.into_iter().map(|i| i.name).collect();
            let buses: Vec<_> = now.buses.into_iter().map(|b| b.name).collect();
            (inputs.join(" "), buses.join(" "))
        };
        let drag = |cx: &mut VisualTestContext, name: &'static str, by: f32| {
            cx.run_until_parked();
            let from = cx.debug_bounds(name).unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            let to = from + point(px(by), px(0.));
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            to
        };
        let strip = STRIP_WIDTH + 8.0;
        // the others make room before it's let go, and nothing has changed yet
        let to = drag(cx, "menu-input-0", strip * 1.3);
        let (place, other) = (cx.debug_bounds("strip-place").unwrap(), cx.debug_bounds("menu-input-1").unwrap());
        assert!(other.right() < place.left());
        assert_eq!(names(cx), ("Tone Voice Film".into(), "Out First Second".into()));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(names(cx).0, "Voice Tone Film");
        assert!(cx.debug_bounds("strip-place").is_none());
        assert!(read(&view, cx, |m| m.menu.is_none() && m.moving.is_none()));
        view.update(cx, |m, _| m.session.undo().unwrap());
        assert_eq!(names(cx).0, "Tone Voice Film");
        view.update(cx, |m, cx| {
            m.session.redo().unwrap();
            cx.notify();
        });
        // Escape puts it back
        let to = drag(cx, "menu-input-0", strip);
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        assert_eq!(names(cx).0, "Voice Tone Film");
        // a bus stays among those of its kind, and the buttons of all strips follow
        let above = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let y = |cx: &mut VisualTestContext, name| cx.debug_bounds(name).unwrap().top();
            y(cx, "route-input-0-2") < y(cx, "route-input-0-1")
        };
        assert!(!above(cx));
        let to = drag(cx, "menu-bus-2", -900.0);
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        assert_eq!(names(cx).1, "Out Second First");
        assert!(above(cx));
        assert_eq!(config(&view, cx).inputs[1].to, ["a"], "only the order has changed");
        // a click that isn't quite steady still opens the menu, which moves it too
        let to = drag(cx, "menu-bus-1", 2.0);
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        assert_eq!(read(&view, cx, |m| m.menu.as_ref().map(|m| m.list)), Some(List::Strip(Fader::Bus(1))));
        assert!(cx.debug_bounds("choice-Move right").is_none(), "it's the last one");
        click(cx, "choice-Move left");
        assert_eq!(names(cx).1, "Out First Second");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn a_bus_is_delayed_in_its_tab(cx: &mut TestAppContext) {
        let (view, main) = open(None, cx);
        click(main, "options-input-0");
        assert!(options(&view, main).debug_bounds("tab-delay").is_none(), "only buses have it");
        let cx = &mut tab(&view, main, "options-bus-1", "tab-delay");
        assert_eq!(shown(&view, cx), Some(List::Delay(1)));
        let delay = |cx: &mut VisualTestContext| config(&view, cx).buses[1].delay.clone();
        click(cx, "late-switch");
        assert!(delay(cx).on);
        // typed, in either unit
        click(cx, "late-all-ms");
        cx.simulate_input("40");
        cx.simulate_keystrokes("enter");
        assert_eq!(delay(cx).all, 40.0);
        click(cx, "late-1-metres");
        cx.simulate_input("12");
        // a click on another one keeps it
        click(cx, "late-0-ms");
        cx.simulate_input("nothing");
        cx.simulate_keystrokes("enter");
        assert_eq!(delay(cx).channels, [0.0, 35.0]);
        click(cx, "late-0-ms");
        cx.simulate_input("7");
        cx.simulate_keystrokes("escape");
        assert_eq!(delay(cx).channels, [0.0, 35.0]);
        assert_eq!(shown(&view, cx), Some(List::Delay(1)), "only the number was left");
        // more than there can be
        click(cx, "late-1-ms");
        cx.simulate_input("500");
        cx.simulate_keystrokes("enter");
        assert_eq!(delay(cx).channels, [0.0, 100.0]);
        // the slider, by mouse and keyboard
        let slider = cx.debug_bounds("late-0").unwrap();
        let from = point(slider.left() + px(6.), slider.center().y);
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        let to = from + point((slider.size.width - px(12.)) * 0.5, px(0.));
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        assert_eq!(delay(cx).channels[0], 50.0);
        cx.simulate_keystrokes("right right left");
        assert_eq!(delay(cx).channels[0], 50.1);
        assert!(main.debug_bounds("badge-delay-bus-1").is_some());
        // eight rows fit
        read(&view, cx, |m| m.session.set_channels(Strip::Bus(1), 8).unwrap());
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let (last, room) = (cx.debug_bounds("late-7").unwrap(), cx.update(|w, _| w.viewport_size()));
        assert!(last.bottom() < room.height, "{last:?}");
        click(cx, "late-reset");
        assert_eq!(delay(cx), Default::default());
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn loudness_is_measured_in_its_tab(cx: &mut TestAppContext) {
        let (view, main) = open(None, cx);
        let wait = |cx: &mut VisualTestContext, what: &str, seen: &dyn Fn(&Mixer) -> bool| {
            for _ in 0..400 {
                std::thread::sleep(Duration::from_millis(20));
                view.update(cx, |m, cx| {
                    m.update();
                    cx.notify();
                });
                cx.run_until_parked();
                if read(&view, cx, seen) {
                    return;
                }
            }
            panic!("no {what}");
        };
        let strip = Strip::Input(0);
        let cx = &mut tab(&view, main, "options-input-0", "tab-loudness");
        wait(cx, "momentary", &|m| m.course.measured.momentary.is_some_and(|l| (-22.0..-19.0).contains(&l)));
        assert!(read(&view, cx, |m| m.course.measured.integrated.is_none() && !m.course.last.is_empty()));
        assert!(main.debug_bounds("badge-loudness-input-0").is_none(), "looking isn't measuring");
        click(cx, "loudness-target-23");
        assert_eq!(config(&view, cx).inputs[0].loudness_target, Some(-23.0));
        click(cx, "loudness-target-off");
        assert_eq!(config(&view, cx).inputs[0].loudness_target, None);
        click(cx, "loudness-start");
        wait(cx, "result", &|m| m.course.measured.integrated.is_some());
        // it goes on without its window
        cx.simulate_keystrokes("escape");
        assert_eq!(shown(&view, main), None);
        let before = read(&view, main, |m| m.session.loudness(strip).seconds);
        wait(main, "more", &|m| m.session.loudness(strip).seconds > before + 1.0);
        click(main, "badge-loudness-input-0");
        assert_eq!(shown(&view, main), Some(List::Loudness(strip)));
        let cx = &mut options(&view, main);
        click(cx, "loudness-stop");
        wait(cx, "end", &|m| !m.course.measured.on && m.course.measured.integrated.is_some());
        let stopped = read(&view, cx, |m| m.course.measured.seconds);
        click(cx, "loudness-go-on");
        wait(cx, "more", &|m| m.course.measured.seconds > stopped);
        click(cx, "loudness-start-over");
        wait(cx, "start", &|m| m.course.measured.seconds < stopped);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn options_have_their_own_window(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let windows = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.windows().len()
        };
        // asked for twice before it's there, it's still one
        view.update_in(cx, |m, window, cx| {
            m.open_options(List::Matrix(Fader::Input(0)), window, cx);
            m.open_options(List::Effects(Strip::Input(0)), window, cx);
        });
        assert_eq!((windows(cx), shown(&view, cx)), (2, Some(List::Effects(Strip::Input(0)))));
        let first = read(&view, cx, |m| m.options_window);
        assert_eq!(options(&view, cx).window_title().as_deref(), Some("Tone"));
        // the mixer goes on beside it
        click(cx, "mute-input-0");
        click(cx, "sound");
        assert!(config(&view, cx).inputs[0].mute && read(&view, cx, |m| m.menu.is_some()));
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.menu.is_none() && m.options.is_some()));
        // another strip gets the same one
        click(cx, "options-bus-1");
        assert_eq!((windows(cx), read(&view, cx, |m| m.options_window)), (2, first));
        assert_eq!(options(&view, cx).window_title().as_deref(), Some("First"));
        read(&view, cx, |m| m.session.rename_bus(1, "Stage").unwrap());
        view.update(cx, |_, cx| cx.notify());
        assert_eq!(options(&view, cx).window_title().as_deref(), Some("Stage"));

        // it comes back where it was, and as large
        let mut there = options(&view, cx);
        there.simulate_resize(size(px(1200.), px(500.)));
        there.run_until_parked();
        there.update(|window, _| window.remove_window());
        assert_eq!((windows(cx), shown(&view, cx)), (1, None));
        assert!(read(&view, cx, |m| m.options_window.is_none()));
        click(cx, "options-bus-1");
        let now = options(&view, cx).update(|window, _| window.viewport_size());
        assert_eq!(now, size(px(1200.), px(500.)));

        // without its strip there's nothing to show
        read(&view, cx, |m| m.session.remove_bus(1));
        view.update(cx, |_, cx| cx.notify());
        assert_eq!((windows(cx), shown(&view, cx)), (1, None));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn effects_are_set_in_their_panel(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let drag = |cx: &mut VisualTestContext, name: &'static str, x: f32, y: f32| {
            cx.run_until_parked();
            let from = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}")).center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(point(from.x + px(x), from.y + px(y)), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        let input = |cx: &mut VisualTestContext| config(&view, cx).inputs.swap_remove(0);
        assert!(cx.debug_bounds("badge-gate-input-0").is_none());
        click(cx, "options-input-0");
        let main = cx;
        let cx = &mut options(&view, main);
        assert!(!input(cx).gate.on, "opening the panel changes nothing");
        ["switch-gate", "switch-equalizer", "switch-compressor"].into_iter().for_each(|s| click(cx, s));
        let now = input(cx);
        assert!(now.gate.on && now.equalizer.on && now.compressor.on);

        // all the way, and back with a double click
        drag(cx, "dial-GateThreshold", 900., 0.);
        assert_eq!(input(cx).gate.threshold, 0.0);
        drag(cx, "dial-Ratio", -900., 0.);
        assert_eq!(input(cx).compressor.ratio, 1.0);
        let ratio = cx.debug_bounds("dial-Ratio").unwrap().center();
        for clicks in 1..=2 {
            let (button, modifiers) = (MouseButton::Left, Modifiers::none());
            cx.simulate_event(gpui::MouseDownEvent {
                position: ratio,
                button,
                modifiers,
                click_count: clicks,
                first_mouse: false,
            });
            cx.simulate_mouse_up(ratio, button, modifiers);
        }
        assert_eq!(input(cx).compressor.ratio, 3.0);

        // a point goes both ways: up by a sixth of the graph is 6 dB, right by a third is ten times the frequency
        let graph = |cx: &mut VisualTestContext| read(&view, cx, |m| m.graph_size());
        let [width, height] = graph(cx);
        assert_eq!(width, 340., "with all columns beside it");
        drag(cx, "point-Low", width / 3., -height / 6.);
        let now = input(cx).equalizer;
        assert!((now.low_gain - 6.0).abs() < 0.3 && now.low == 1000.0, "{now:?}");
        drag(cx, "point-Cut", width / 6., -50.);
        let now = input(cx).equalizer;
        assert!(now.cutting && (245.0..262.0).contains(&now.cut), "{now:?}");
        // moving it chose it, so its settings are below
        click(cx, "switch-band");
        click(cx, "kind-24 dB");
        let now = input(cx).equalizer;
        assert!(!now.cutting && now.cut_steep, "{now:?}");
        assert!(cx.debug_bounds("dial-Gain(Cut)").is_none());
        for (band, dial) in [
            ("band-Low", "dial-Width(Low)"),
            ("band-LowMid", "dial-Gain(LowMid)"),
            ("band-HighCut", "dial-Frequency(HighCut)"),
        ] {
            click(cx, band);
            drag(cx, dial, -400., 0.);
        }
        click(cx, "switch-band");
        click(cx, "band-Low");
        click(cx, "kind-Bell");
        click(cx, "switch-band");
        let now = input(cx).equalizer;
        assert_eq!((now.low_q, now.low_mid_gain, now.high_cut), (0.3, -18.0, 1000.0));
        assert!(now.high_cutting && !now.high_cut_steep && now.low_bell && !now.low_on && now.low_mid_on, "{now:?}");
        // dragging its point switches it on again
        drag(cx, "point-Low", 0., 20.);
        assert!(input(cx).equalizer.low_on);

        // noise removal, and what ducking listens to and acts on
        ["switch-noise", "switch-ducking"].into_iter().for_each(|s| click(cx, s));
        drag(cx, "dial-Noise", 900., 0.);
        drag(cx, "dial-DuckRange", 900., 0.);
        let now = input(cx);
        assert!(now.noise.on && now.ducking.on);
        assert_eq!((now.noise.amount, now.ducking.range), (60.0, 40.0));
        let voice = Config::parse("[[input]]\nid = 'voice'\nname = 'Voice'").unwrap().inputs.swap_remove(0);
        read(&view, cx, |m| m.session.add_input(&voice).unwrap());
        cx.run_until_parked();
        let saved = config(&view, cx);
        let (other, bus) = (saved.inputs[1].id.clone(), saved.buses[0].id.clone());
        click(cx, "ducking-listens");
        assert!(cx.debug_bounds("reach-0").is_none(), "it can't listen to itself");
        click(cx, "reach-1");
        assert_eq!(input(cx).ducking.listens_to, [other]);
        // back to the panel, not out of it
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.options.is_some() && m.reach.is_none()));
        click(cx, "ducking-acts");
        click(cx, "reach-0");
        assert_eq!(input(cx).ducking.acts_on, Some(vec![bus]));
        click(cx, "reach-0");
        assert_eq!(input(cx).ducking.acts_on, Some(vec![]));
        click(cx, "reach-all");
        assert_eq!(input(cx).ducking.acts_on, None);
        cx.simulate_keystrokes("escape");
        // in the narrowest window there's less of the panel, and the rest is scrolled to
        cx.simulate_resize(size(px(800.), px(388.)));
        cx.run_until_parked();
        let reset = cx.debug_bounds("effects-reset").unwrap();
        assert!(reset.left() > px(0.) && reset.right() < px(800.), "{reset:?}");
        let column = |cx: &mut VisualTestContext| cx.debug_bounds("switch-ducking").unwrap();
        assert!(column(cx).right() > px(800.));
        // over a dial too
        let position = cx.debug_bounds("dial-GateHold").unwrap().center();
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(-900.), px(0.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(column(cx).right() < px(800.), "{:?}", column(cx));
        // in a larger one, the equalizer gets the rest, and its points still follow the mouse
        cx.simulate_resize(size(px(1500.), px(720.)));
        cx.run_until_parked();
        let [width, height] = graph(cx);
        assert!(width > 800. && height > 400. && column(cx).right() < px(1500.));
        click(cx, "effects-reset");
        drag(cx, "point-Low", width / 3., -height / 6.);
        let now = input(cx).equalizer;
        assert!((now.low_gain - 6.0).abs() < 0.3 && now.low == 1000.0, "{now:?}");
        // a click elsewhere closes only the list
        click(cx, "ducking-listens");
        click(cx, "switch-gate");
        assert!(read(&view, cx, |m| m.options.is_some() && m.reach.is_none()));

        click(cx, "effects-reset");
        assert_eq!(input(cx), Config::parse(SETUP).unwrap().inputs[0]);
        cx.simulate_keystrokes("escape");
        assert_eq!(shown(&view, main), None);

        // a bus has a limiter instead of the gate
        let bus = |cx: &mut VisualTestContext| config(&view, cx).buses.swap_remove(0);
        click(main, "options-bus-0");
        let cx = &mut options(&view, main);
        let [_, height] = graph(cx);
        assert!(cx.debug_bounds("switch-gate").is_none());
        assert!(cx.debug_bounds("ducking-listens").is_some() && cx.debug_bounds("ducking-acts").is_none());
        ["switch-noise", "switch-equalizer", "switch-compressor", "switch-limiter"]
            .into_iter()
            .for_each(|s| click(cx, s));
        drag(cx, "dial-Ceiling", -900., 0.);
        drag(cx, "point-Low", 0., -height / 6.);
        let now = bus(cx);
        assert!(now.noise.on && now.equalizer.on && now.compressor.on && now.limiter.on);
        assert!(main.debug_bounds("badge-noise-bus-0").is_some());
        assert_eq!(now.limiter.ceiling, -24.0);
        assert!((now.equalizer.low_gain - 6.0).abs() < 0.3);
        assert_eq!(input(cx), Config::parse(SETUP).unwrap().inputs[0], "the input is as it was");
        click(cx, "effects-reset");
        assert_eq!(bus(cx), Config::parse(SETUP).unwrap().buses[0]);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn sound_settings_can_be_tried_one_after_the_other(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "sound");
        for (choice, rate, buffer) in [
            ("choice-128 samples", 48_000, 128),
            ("choice-96 kHz", 96_000, 128),
            ("choice-32 samples", 96_000, 32),
            ("choice-64 samples", 96_000, 64),
            ("choice-128 samples", 96_000, 128),
            ("choice-44.1 kHz", 44_100, 128),
            ("choice-1024 samples", 44_100, 1024),
        ] {
            click(cx, choice);
            assert_eq!(config(&view, cx).sound, busmix_io::Sound { rate, buffer });
            assert!(read(&view, cx, |m| m.menu.is_some()), "it stays open");
        }
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.menu.is_none()));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn the_main_output_is_chosen_at_the_bottom(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "main");
        assert!(cx.debug_bounds("choice-First").is_none(), "virtual buses can't be it");
        click(cx, "choice-Out");
        assert_eq!(config(&view, cx).main.as_deref(), Some("out"));
        assert!(read(&view, cx, |m| m.menu.is_some()), "it stays open");
        click(cx, "choice-Automatic");
        assert_eq!(config(&view, cx).main, None);
        cx.simulate_keystrokes("escape");
        assert!(read(&view, cx, |m| m.menu.is_none()));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn a_device_gets_its_own_buffer(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        view.update(cx, |m, _| m.pretend = Some(2));
        let own = |cx: &mut VisualTestContext| config(&view, cx).buffers.get("decklink").copied();
        click(cx, "sound");
        click(cx, "open-DeckLink Duo 2");
        click(cx, "choice-64 samples");
        assert_eq!(own(cx), Some(64));
        assert_eq!(config(&view, cx).sound, busmix_io::Sound::default(), "that of all stays");
        click(cx, "back");
        assert!(cx.debug_bounds("back").is_none());
        click(cx, "choice-96 samples");
        assert_eq!((own(cx), config(&view, cx).sound.buffer), (Some(64), 96));
        // with the keyboard, and back to that of all
        click(cx, "open-DeckLink Duo 2");
        cx.simulate_keystrokes("down down enter");
        cx.simulate_event(gpui::KeyUpEvent { keystroke: gpui::Keystroke::parse("enter").unwrap() });
        assert_eq!(own(cx), None);
        // when it's gone, there's the list of all
        view.update(cx, |m, cx| {
            m.pretend = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("back").is_none());
        click(cx, "choice-128 samples");
        assert_eq!(config(&view, cx).sound.buffer, 128);
        cx.simulate_keystrokes("escape");
        click(cx, "sound");
        assert!(cx.debug_bounds("back").is_none());
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn plugins_are_added_moved_and_removed(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let plugins = |cx: &mut VisualTestContext| -> Vec<(String, bool)> {
            config(&view, cx).inputs[0].plugins.iter().map(|p| (p.name.clone(), p.on)).collect()
        };
        let list = |cx: &mut VisualTestContext| shown(&view, cx);
        let (ours, picker) = (Some(List::Plugins(Fader::Input(0))), Some(List::Picker(Fader::Input(0))));
        let main = cx;
        let cx = &mut tab(&view, main, "options-input-0", "tab-plugins");
        for name in ["one", "two", "three"] {
            click(cx, "add-plugin");
            assert_eq!(list(cx), picker);
            let plugin = busmix_io::FoundPlugin {
                kind: busmix_io::Kind::Test,
                id: "gain".into(),
                name: name.into(),
                maker: String::new(),
                path: String::new(),
                version: String::new(),
            };
            view.update_in(cx, |m, window, cx| m.pick(&plugin, window, cx));
            assert_eq!(list(cx), ours, "back in the list of the strip");
        }
        let on = |names: [&str; 3]| names.map(|n| (n.to_owned(), true)).to_vec();
        assert_eq!(plugins(cx), on(["one", "two", "three"]));

        // two rows down, and one back up with the keyboard
        cx.run_until_parked();
        let from = cx.debug_bounds("plugin-move-1").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(from.x + px(30.), from.y + px(50.)), MouseButton::Left, Modifiers::none());
        assert_eq!(plugins(cx), on(["two", "one", "three"]));
        cx.simulate_mouse_move(point(from.x, from.y + px(400.)), MouseButton::Left, Modifiers::none());
        assert_eq!(plugins(cx), on(["two", "three", "one"]));
        cx.simulate_mouse_move(point(from.x, from.y - px(400.)), MouseButton::Left, Modifiers::none());
        assert_eq!(plugins(cx), on(["one", "two", "three"]));
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());

        click(cx, "plugin-on-2");
        click(cx, "plugin-remove-1");
        assert_eq!(plugins(cx), [("two".to_owned(), false), ("three".into(), true)]);

        // typing goes to the search, and Escape goes back one step at a time
        click(cx, "add-plugin");
        cx.simulate_input("no such plugin");
        cx.run_until_parked();
        cx.simulate_keystrokes("down up enter");
        assert_eq!((list(cx), plugins(cx).len()), (picker, 2));
        cx.simulate_keystrokes("escape");
        assert_eq!(list(cx), ours);
        cx.simulate_keystrokes("escape");
        assert_eq!(list(main), None);
        // buses have them too, and a click beside the list closes only that
        let cx = &mut tab(&view, main, "options-bus-1", "tab-plugins");
        click(cx, "add-plugin");
        cx.simulate_click(point(px(900.), px(380.)), Modifiers::none());
        assert_eq!(list(cx), Some(List::Plugins(Fader::Bus(1))));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn channels_are_set_in_their_panels(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let list = |cx: &mut VisualTestContext| read(&view, cx, |m| m.menu.as_ref().map(|m| m.list));
        let tone = Fader::Input(0);
        // a strip gets wider in its menu, which stays open to try others
        click(cx, "menu-input-0");
        click(cx, "width-8");
        click(cx, "width-6");
        assert_eq!((config(&view, cx).inputs[0].channels, list(cx)), (6, Some(List::Strip(tone))));
        cx.simulate_keystrokes("escape");
        // plugins don't work there, and it says so instead of offering them
        let main = cx;
        let cx = &mut tab(&view, main, "options-input-0", "tab-plugins");
        assert!(cx.debug_bounds("add-plugin").is_none());

        // the panel shows the bus it goes to, with the surround fold as nothing was changed
        click(cx, "tab-matrix");
        assert_eq!(shown(&view, cx), Some(List::Matrix(tone)));
        assert!(cx.debug_bounds("cell-6-2").is_some());
        assert!(cx.debug_bounds("cell-7-1").is_none() && cx.debug_bounds("cell-1-3").is_none());
        assert!(cx.debug_bounds("matrix-to-1").is_some() && cx.debug_bounds("matrix-to-2").is_none());
        let cell = |cx: &mut VisualTestContext, i, j| read(&view, cx, |m| m.cell(tone, End::Bus(1), (i, j)));
        assert_eq!((cell(cx, 2, 0), cell(cx, 0, 1).on), (Cell { on: true, db: -3.0 }, false));
        let kept = |cx: &mut VisualTestContext| config(&view, cx).inputs[0].grids.len();
        assert_eq!(kept(cx), 0);
        click(cx, "cell-1-2");
        assert!(cell(cx, 0, 1).on && kept(cx) == 1);
        // as at first again: nothing to keep
        click(cx, "cell-1-2");
        assert_eq!(kept(cx), 0);
        // sideways it gets quieter, which is no click; all the way is off
        let drag = |cx: &mut VisualTestContext, name: &'static str, x: f32| {
            cx.run_until_parked();
            let from = cx.debug_bounds(name).unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(point(from.x + px(x), from.y), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(point(from.x + px(x), from.y), MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        assert_eq!(cx.debug_bounds("cell-1-1").unwrap().size.width, px(crate::channels::CELL));
        drag(cx, "cell-1-1", -10.);
        let now = cell(cx, 0, 0);
        assert!(now.on && (-12.0..-6.0).contains(&now.db), "{now:?}");
        drag(cx, "cell-2-2", -300.);
        assert!(!cell(cx, 1, 1).on && cell(cx, 0, 0) == now);
        click(cx, "cell-2-2");
        assert_eq!(cell(cx, 1, 1), Cell { on: true, db: 0.0 }, "at the level it had");
        cx.simulate_keystrokes("left left right");
        assert_eq!(cell(cx, 1, 1).db, -1.0);
        click(cx, "matrix-reset");
        assert_eq!((kept(cx), cell(cx, 0, 0).db), (0, 0.0));
        cx.simulate_keystrokes("escape");

        // a right click opens it for that bus, also where the strip doesn't go, and changes no route
        let cx = main;
        cx.run_until_parked();
        let at = cx.debug_bounds("route-input-0-2").unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert_eq!((shown(&view, cx), config(&view, cx).inputs[0].to.len()), (Some(List::Matrix(tone)), 1));
        let main = cx;
        let cx = &mut options(&view, main);
        click(cx, "cell-1-2");
        assert_eq!(config(&view, cx).inputs[0].grids.keys().collect::<Vec<_>>(), ["b"]);
        click(cx, "matrix-to-1");
        // one that goes nowhere has nothing to show
        let cx = &mut tab(&view, main, "options-bus-2", "tab-matrix");
        assert!(cx.debug_bounds("cell-1-1").is_none());
        cx.simulate_keystrokes("escape");
        // a grid that no longer fits is as at first
        let cx = main;
        click(cx, "menu-input-0");
        click(cx, "width-2");
        assert_eq!((config(&view, cx).inputs[0].channels, kept(cx)), (2, 0));
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("channels-bus-0").is_none(), "nothing is known of a device that isn't there");
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn applications_are_given_a_bus(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        let heard = |cx: &mut VisualTestContext| {
            config(&view, cx).buses.into_iter().map(|b| b.heard_by.join(" ")).collect::<Vec<_>>()
        };
        let found = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let app = |id: &str, name: &str| App { id: id.into(), name: name.into(), playing: false, regular: true };
            view.update(cx, |m, cx| {
                m.menu.as_mut().unwrap().found = Some((vec![], vec![app("test.chat", "Chat"), app("test.obs", "OBS")]));
                cx.notify();
            });
        };
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-listener-0").is_none(), "a physical one");
        click(cx, "add-listener-1");
        found(cx);
        // the list stays open for more
        click(cx, "choice-Chat");
        click(cx, "choice-OBS");
        assert_eq!(heard(cx), ["", "test.chat test.obs", ""]);
        cx.simulate_keystrokes("escape");
        // a row of its own, which opens the list too
        assert!(cx.debug_bounds("hears-1-test.chat").is_some());
        click(cx, "hears-1-test.obs");
        found(cx);
        click(cx, "choice-OBS");
        assert_eq!(heard(cx), ["", "test.chat", ""]);
        cx.simulate_keystrokes("escape");
        // to another bus
        click(cx, "add-listener-2");
        found(cx);
        click(cx, "choice-Chat");
        cx.simulate_keystrokes("escape");
        assert_eq!(heard(cx), ["", "", "test.chat"]);
        // one that keeps its own microphone takes a line more
        cx.run_until_parked();
        let height = |cx: &mut VisualTestContext| cx.debug_bounds("hears-2-test.chat").unwrap().size.height;
        let quiet = height(cx);
        view.update(cx, |m, cx| {
            m.pretend_listeners = Some(vec![Listener { app: "test.chat".into(), hears: vec![], others: true }]);
            m.update();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(height(cx) > quiet);
        view.update(cx, |m, _| m.session.undo().unwrap());
        assert_eq!(heard(cx), ["", "test.chat", ""]);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn strips_become_mono(cx: &mut TestAppContext) {
        let (view, main) = open(None, cx);
        let tone = Fader::Input(0);
        click(main, "menu-input-0");
        click(main, "width-1");
        assert_eq!(config(&view, main).inputs[0].channels, 1);
        main.simulate_keystrokes("escape");
        // one row, to both sides, until one is turned off
        let cx = &mut tab(&view, main, "options-input-0", "tab-matrix");
        assert!(cx.debug_bounds("cell-1-2").is_some() && cx.debug_bounds("cell-2-1").is_none());
        let on = |cx: &mut VisualTestContext| [0, 1].map(|j| read(&view, cx, |m| m.cell(tone, End::Bus(1), (0, j)).on));
        assert_eq!(on(cx), [true, true]);
        click(cx, "cell-1-2");
        assert_eq!((on(cx), config(&view, cx).inputs[0].grids.len()), ([true, false], 1));
        // plugins and an insert work as on two
        click(cx, "tab-plugins");
        assert!(cx.debug_bounds("add-plugin").is_some());
        cx.simulate_keystrokes("escape");
        // its only channel has no delay of its own
        let late = |cx: &mut VisualTestContext| {
            view.update(cx, |m, cx| {
                m.update();
                cx.notify();
            });
            let cx = &mut tab(&view, cx, "options-bus-1", "tab-delay");
            let found = cx.debug_bounds("late-1-ms").is_some();
            cx.simulate_keystrokes("escape");
            found
        };
        assert!(late(main));
        read(&view, main, |m| m.session.set_channels(Strip::Bus(1), 1).unwrap());
        assert!(!late(main));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn channels_become_more_and_fewer(cx: &mut TestAppContext) {
        use busmix_io::{
            Way,
            engine::{Downmix, Mix},
        };
        let (view, main) = open(None, cx);
        let tone = Fader::Input(0);
        read(&view, main, |m| {
            m.session.set_channels(Strip::Bus(1), 6).unwrap();
            m.session.set_channels(Strip::Bus(2), 6).unwrap();
        });
        view.update(main, |m, cx| {
            m.update();
            cx.notify();
        });
        let cx = &mut tab(&view, main, "options-input-0", "tab-matrix");
        let kept = |cx: &mut VisualTestContext| config(&view, cx).inputs[0].clone();
        assert!(cx.debug_bounds("cell-2-1").is_some() && cx.debug_bounds("downmix-film").is_none());
        click(cx, "upmix-all");
        assert_eq!(kept(cx).mixes["a"].to, Way::Everywhere);
        assert!(cx.debug_bounds("centre").is_none());
        click(cx, "upmix-surround");
        // a level for each speaker, and no more crossings
        assert!(cx.debug_bounds("cell-6-6").is_some() && cx.debug_bounds("cell-2-1").is_none());
        let centre = |cx: &mut VisualTestContext| read(&view, cx, |m| m.controls().inputs[0].routes.centre(1));
        assert_eq!(centre(cx), 70);
        let at = cx.debug_bounds("centre").unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(at.x - px(79.), at.y), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point(at.x - px(79.), at.y), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(centre(cx), 20);
        cx.simulate_keystrokes("right");
        assert_eq!(centre(cx), 25);
        click(cx, "cell-4-4");
        assert_eq!(kept(cx).grids["a"][3], Crossing(4, 4, -10.0));
        // the one that's chosen already changes nothing
        click(cx, "upmix-surround");
        assert_eq!(kept(cx).grids.len(), 1);
        click(cx, "matrix-reset");
        assert!(kept(cx).mixes.is_empty() && kept(cx).grids.is_empty() && centre(cx) == 70);

        read(&view, cx, |m| {
            m.session.set_channels(Strip::Input(0), 6).unwrap();
            m.session.set_channels(Strip::Bus(1), 2).unwrap();
        });
        view.update(cx, |m, cx| {
            m.update();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("upmix-all").is_none());
        let levels =
            |cx: &mut VisualTestContext| read(&view, cx, |m| m.layout.downmix(m.controls(), Strip::Input(0), 1));
        assert_eq!(levels(cx), Some(Downmix::Film));
        click(cx, "downmix-voices");
        click(cx, "adaptive");
        assert_eq!((levels(cx), kept(cx).mixes["a"].to), (Some(Downmix::ClearVoices), Way::Adaptive));
        click(cx, "cell-1-2");
        assert_eq!(levels(cx), None);
        click(cx, "adaptive");
        assert_eq!(read(&view, cx, |m| m.mix(tone, 1)), Mix::Plain);
        assert_eq!(kept(cx).grids.len(), 1, "levels by hand stay");
        click(cx, "downmix-film");
        assert!(kept(cx).grids.is_empty());
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn outputs_are_set_in_a_matrix(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        // as if a device with many outputs were there
        let update = |cx: &mut VisualTestContext| {
            view.update(cx, |m, cx| {
                m.pretend = Some(32);
                m.update();
                cx.notify();
            });
            cx.run_until_parked();
        };
        let press = |cx: &mut VisualTestContext, name: &'static str| {
            click(cx, name);
            update(cx);
        };
        update(cx);
        let saved = |cx: &mut VisualTestContext| config(&view, cx).buses[0].matrix.clone();
        press(cx, "channels-bus-0");
        assert_eq!(read(&view, cx, |m| m.menu.as_ref().map(|m| m.list)), Some(List::Channels(Fader::Bus(0))));
        assert!(cx.debug_bounds("cell-2-32").is_some() && cx.debug_bounds("cell-3-1").is_none());
        assert_eq!(saved(cx), None);
        press(cx, "cell-1-5");
        let on = |i, j| Crossing(i, j, 0.0);
        assert_eq!(saved(cx).unwrap(), [on(1, 1), on(1, 5), on(2, 2)]);
        let at = cx.debug_bounds("cell-1-5").unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(at.x - px(10.), at.y), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point(at.x - px(10.), at.y), MouseButton::Left, Modifiers::none());
        update(cx);
        let quieter = saved(cx).unwrap()[1].2;
        assert!((-12.0..-6.0).contains(&quieter), "{quieter}");
        // as at first again: nothing to keep
        press(cx, "cell-1-5");
        assert_eq!(saved(cx), None);

        // sideways to the last ones, while the numbers of the bus stay
        let last = cx.debug_bounds("cell-1-32").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(point(px(-5000.), px(0.))),
            ..Default::default()
        });
        update(cx);
        let now = cx.debug_bounds("cell-1-32").unwrap();
        assert_eq!(last.origin.x - now.origin.x, px(24. * 44.));
        press(cx, "cell-2-32");
        assert_eq!(saved(cx).unwrap(), [on(1, 1), on(2, 2), on(2, 32)]);

        press(cx, "outputs-3-4");
        assert_eq!((saved(cx), config(&view, cx).buses[0].outputs.clone()), (None, vec![3, 4]));
        press(cx, "cell-1-32");
        press(cx, "outputs-reset");
        assert_eq!((saved(cx), config(&view, cx).buses[0].outputs.clone()), (None, vec![]));
    }

    #[test]
    fn fader_positions_and_levels_match() {
        for db in [-60.0, -40.0, -12.0, 0.0, 6.0, 12.0] {
            for most in busmix_io::Faders::MOST.into_iter().filter(|most| db <= *most) {
                assert!((fader_decibels(fader_position(db, most), most) - db).abs() < 0.01);
            }
        }
    }

    /// Lets the time pass in which more could belong to a step.
    fn settle(view: &Entity<Mixer>, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        view.update(cx, |m, _| {
            m.touched = m.touched.map(|_| Instant::now());
            m.settle();
        });
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn what_is_done_can_be_undone(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        cx.update(|_, cx| cx.bind_keys(crate::step_keys()));
        let steps = |cx: &mut VisualTestContext| read(&view, cx, |m| m.session.steps());
        let first = config(&view, cx);
        click(cx, "mute-input-0");
        // a click after that is a step of its own, without waiting
        click(cx, "solo-input-0");
        let from = cx.debug_bounds("fader-input-0").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        for y in [10., 20., 30.] {
            cx.simulate_mouse_move(point(from.x, from.y + px(y)), MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::none());
        settle(&view, cx);
        assert_eq!(steps(cx), [Some("Level of Tone".into()), None]);
        let last = config(&view, cx);
        let (undo, redo) = if cfg!(target_os = "macos") { ("cmd-z", "cmd-shift-z") } else { ("ctrl-z", "ctrl-y") };
        cx.simulate_keystrokes(undo);
        assert_eq!(steps(cx)[1].as_deref(), Some("Level of Tone"));
        let now = config(&view, cx).inputs[0].clone();
        assert!(now.mute && now.solo && now.gain == 0.0);
        click(cx, "undo");
        click(cx, "undo");
        assert_eq!(config(&view, cx), first);
        cx.simulate_keystrokes(&format!("{redo} {redo}"));
        click(cx, "redo");
        assert_eq!(config(&view, cx), last);
        // a click that changes nothing isn't a step
        click(cx, "settings");
        cx.simulate_keystrokes("escape");
        settle(&view, cx);
        assert_eq!(steps(cx), [Some("Level of Tone".into()), None]);
        // in the other window too, while that shows something else
        let mut options = tab(&view, cx, "options-input-0", "tab-effects");
        click(&mut options, "switch-compressor");
        settle(&view, cx);
        assert!(config(&view, cx).inputs[0].compressor.on);
        options.simulate_keystrokes(undo);
        assert!(!config(&view, cx).inputs[0].compressor.on);
        assert_eq!(shown(&view, cx), Some(List::Effects(Strip::Input(0))));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn scenes_are_made_and_chosen(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        click(cx, "scenes");
        click(cx, "scene-new");
        cx.simulate_keystrokes("cmd-a");
        for _ in 0..8 {
            cx.simulate_keystrokes("backspace");
        }
        cx.simulate_input("Show");
        cx.simulate_keystrokes("enter");
        click(cx, "scene-fade-3");
        click(cx, "scene-sets-effects");
        let scene = config(&view, cx).scenes[0].clone();
        assert_eq!((&*scene.name, scene.fade, scene.effects, scene.chosen), ("Show", 3.0, false, true));
        click(cx, "scene-fade-0");
        cx.simulate_keystrokes("escape");
        click(cx, "mute-input-0");
        let summary = |cx: &mut VisualTestContext| {
            view.update(cx, |m, _| {
                m.scenes = Scenes::default();
                m.update_scenes();
                m.scene_summary()
            })
        };
        assert_eq!(summary(cx), "Scene: Show, changed");
        click(cx, "scenes");
        click(cx, "scene-0");
        assert!(!config(&view, cx).inputs[0].mute);
        assert_eq!(summary(cx), "Scene: Show");
        cx.simulate_keystrokes("escape");
        click(cx, "mute-input-0");
        summary(cx);
        click(cx, "scenes");
        click(cx, "scene-save");
        assert_eq!(summary(cx), "Scene: Show");
        click(cx, "scene-more-0");
        click(cx, "scene-remove");
        assert!(config(&view, cx).scenes.is_empty() && config(&view, cx).inputs[0].mute);
        cx.simulate_keystrokes("escape");
        settle(&view, cx);
        click(cx, "undo");
        assert_eq!(config(&view, cx).scenes.len(), 1);
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn presets_are_kept_beside_the_setup(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("busmix-presets-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("setup.toml");
        let (view, cx) = open(Some(file.clone()), cx);
        let mut options = tab(&view, cx, "options-input-0", "tab-effects");
        let on = |cx: &mut VisualTestContext| {
            let input = config(&view, cx).inputs[0].clone();
            (input.compressor.on, input.equalizer.on)
        };
        click(&mut options, "presets");
        click(&mut options, "preset-ready-0");
        assert_eq!(on(cx), (true, true));
        options.simulate_keystrokes("escape");
        click(&mut options, "switch-compressor");
        click(&mut options, "presets");
        click(&mut options, "preset-new");
        options.simulate_keystrokes("end shift-home");
        options.simulate_input("My voice");
        options.simulate_keystrokes("enter");
        options.simulate_keystrokes("escape");
        let text = std::fs::read_to_string(folder.join("presets.toml")).unwrap();
        assert!(text.contains("My voice"), "{text}");
        // on another strip, and after it starts again
        view.update(cx, |m, _| m.presets = Presets::new(Some(&file)));
        click(&mut options, "effects-reset");
        click(&mut options, "presets");
        click(&mut options, "preset-0");
        assert_eq!(on(cx), (false, true));
        // nothing goes with one click that can't be undone
        click(&mut options, "preset-0-remove");
        assert!(std::fs::read_to_string(folder.join("presets.toml")).unwrap().contains("My voice"));
        click(&mut options, "preset-0-remove");
        assert!(!std::fs::read_to_string(folder.join("presets.toml")).unwrap().contains("My voice"));
        // one that can't be read isn't written over
        std::fs::write(folder.join("presets.toml"), "what?").unwrap();
        view.update(cx, |m, _| m.presets = Presets::new(Some(&file)));
        click(&mut options, "preset-new");
        assert!(read(&view, cx, |m| m.problem.clone()).unwrap().contains("presets.toml"));
        assert_eq!(std::fs::read_to_string(folder.join("presets.toml")).unwrap(), "what?");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn keys_are_learned_in_their_window(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        cx.update(|_, cx| cx.bind_keys(crate::step_keys()));
        #[cfg(target_os = "macos")]
        cx.update(|_, cx| cx.bind_keys(crate::menus::keys()));
        click(cx, "keys");
        cx.run_until_parked();
        let window = read(&view, cx, |m| m.keys.window).expect("no window");
        let mut keys = VisualTestContext::from_window(window, cx);
        keys.update(|window, _| window.activate_window());
        let control = |cx: &mut VisualTestContext, at: usize| config(&view, cx).controls[at].clone();
        // mute is the first thing of the first strip
        click(&mut keys, "control-add");
        click(&mut keys, "offer-0-0");
        assert_eq!(control(cx, 0).does, busmix_io::Does::Mute("tone".into()));
        click(&mut keys, "control-key-0");
        // it has to be one that nobody types
        keys.simulate_keystrokes("m");
        assert_eq!(control(cx, 0).key, None);
        keys.simulate_keystrokes("ctrl-alt-m");
        assert_eq!(control(cx, 0).key.as_deref(), Some("ctrl-alt-m"));
        // even one that means something here
        let undo = if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" };
        click(&mut keys, "control-key-0");
        keys.simulate_keystrokes(undo);
        assert_eq!(control(cx, 0).key.as_deref(), Some(undo));
        keys.simulate_keystrokes(undo);
        assert_eq!(control(cx, 0).key.as_deref(), Some("ctrl-alt-m"));
        #[cfg(target_os = "macos")]
        {
            click(&mut keys, "control-key-0");
            keys.simulate_keystrokes("cmd-n");
            assert_eq!(control(cx, 0).key.as_deref(), Some("cmd-n"));
            assert_eq!(config(&view, cx).inputs.len(), 1);
            keys.simulate_keystrokes(undo);
        }
        click(&mut keys, "control-key-0");
        keys.simulate_keystrokes("escape");
        assert_eq!(control(cx, 0).key.as_deref(), Some("ctrl-alt-m"));
        click(&mut keys, "control-key-0");
        keys.simulate_keystrokes("backspace");
        assert_eq!(control(cx, 0).key, None);
        // a strip that's gone takes its controls along
        click(&mut keys, "control-midi-0");
        view.update(cx, |m, _| m.session.remove_input(0));
        keys.update(|window, _| window.refresh());
        keys.run_until_parked();
        assert!(config(&view, cx).controls.is_empty());
        assert_eq!(read(&view, cx, |m| m.keys.learns), None);
        keys.simulate_keystrokes("escape");
        keys.run_until_parked();
        assert!(!read(&view, cx, |m| m.keys.window.is_some()));
    }

    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn inputs_and_buses_share_the_window(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("busmix-split-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (view, cx) = open(Some(folder.join("setup.toml")), cx);
        cx.run_until_parked();
        let line = |cx: &mut VisualTestContext| f32::from(cx.debug_bounds("split").unwrap().left());
        let first = line(cx);
        let drag = |cx: &mut VisualTestContext, by: f32| {
            let from = cx.debug_bounds("split").unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(point(from.x + px(by), from.y), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(point(from.x + px(by), from.y), MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        drag(cx, 300.0);
        assert!((line(cx) - first - 300.0).abs() <= 1.0);
        let kept = || crate::login::Login::new(Some(&folder.join("setup.toml"))).choices.inputs_share;
        assert!((kept().unwrap() - (first + 300.0) / 1500.0).abs() < 0.002);
        // it isn't a step
        settle(&view, cx);
        assert_eq!(read(&view, cx, |m| m.session.steps()), [None, None]);
        // the buses are still whole, and the inputs are scrolled without them
        for _ in 0..8 {
            read(&view, cx, |m| m.session.add_input(&Input::new(new_id(), "More".into())).unwrap());
        }
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let bus = cx.debug_bounds("fader-bus-0").unwrap();
        let input = cx.debug_bounds("fader-input-0").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: input.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(-400.), px(0.))),
            ..Default::default()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("fader-bus-0").unwrap(), bus);
        assert!(cx.debug_bounds("fader-input-0").is_none_or(|b| b.left() < input.left() - px(300.)));
        // each side keeps room for a strip
        drag(cx, -2000.0);
        assert!(line(cx) >= 156.0);
        drag(cx, 3000.0);
        assert!(line(cx) <= 1500.0 - 156.0);
        let at = cx.debug_bounds("split").unwrap().center();
        for click_count in [1, 2] {
            cx.simulate_event(gpui::MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        }
        assert_eq!(kept(), None);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    #[cfg_attr(not(debug_assertions), ignore = "GPUI knows where things are only in debug builds")]
    fn menus_do_what_they_say(cx: &mut TestAppContext) {
        let (view, cx) = open(None, cx);
        cx.update(|_, cx| cx.bind_keys(crate::step_keys().into_iter().chain(crate::menus::keys())));
        cx.run_until_parked();
        // from another window, in the mixer's
        let mut options = tab(&view, cx, "options-input-0", "tab-effects");
        options.simulate_keystrokes("cmd-,");
        options.run_until_parked();
        assert_eq!(read(&view, cx, |m| m.menu.as_ref().map(|m| m.list)), Some(List::Settings));
        cx.simulate_keystrokes("cmd-n");
        cx.run_until_parked();
        assert_eq!(config(&view, cx).inputs.len(), 2);
        assert_eq!(read(&view, cx, |m| m.menu.as_ref().map(|m| m.list)), Some(List::Sources(1)));
        cx.simulate_keystrokes("escape");
        // a scene, its name, and a change to it
        cx.simulate_keystrokes("cmd-shift-s");
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-a cmd-x cmd-v cmd-v enter escape");
        cx.run_until_parked();
        assert_eq!(config(&view, cx).scenes[0].name, "Scene 1Scene 1");
        click(cx, "mute-input-0");
        cx.simulate_keystrokes("cmd-1");
        cx.run_until_parked();
        assert!(!config(&view, cx).inputs[0].mute);
        click(cx, "mute-input-0");
        view.update(cx, |m, cx| m.look_at_scenes(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-s cmd-1");
        cx.run_until_parked();
        assert!(config(&view, cx).inputs[0].mute);
        let shown = read(&view, cx, |m| crate::menus::Shown::of(m, false));
        assert_eq!(shown.menus().len(), 7);
        // what can't be done isn't there
        let can = |cx: &mut VisualTestContext, what: &dyn gpui::Action| {
            cx.update(|window, cx| window.is_action_available(what, cx))
        };
        assert!(can(cx, &crate::Undo) && !can(cx, &crate::Redo) && !can(cx, &crate::menus::SaveScene));
        assert!(!can(cx, &crate::field::Paste) && !can(cx, &crate::menus::Nothing));
        cx.simulate_keystrokes("cmd-k");
        cx.run_until_parked();
        assert!(read(&view, cx, |m| m.keys.window.is_some()));
    }
}

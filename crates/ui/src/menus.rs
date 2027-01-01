//! The Mac's menu bar, from the design (FigCraft, "Mac menu bar"). Menus are made again when something in them changes.
#![cfg(target_os = "macos")]

use crate::field::{CopyText, Cut, Paste, SelectAll};
use crate::mixer::{List, Mixer};
use crate::{Close, Quit, Redo, Running, Undo, updates};
use busmix_io::Does;
use gpui::{
    Action, App, Context, Div, InteractiveElement, KeyBinding, Menu, MenuItem, OsAction, Stateful, SystemMenuType,
    Window, actions,
};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{NSApplication, NSEventTrackingRunLoopMode};
use objc2_foundation::{NSRunLoop, NSString, NSUserDefaults, ns_string};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const PAGES: &str = "https://github.com/cipi1965/Busmix";
/// How often it's looked whether something in the menus is different
const LOOK: Duration = Duration::from_millis(200);

actions!(
    busmix,
    [
        About,
        CheckForUpdates,
        ShowSettings,
        Hide,
        HideOthers,
        ShowAll,
        NewInput,
        NewPhysicalBus,
        NewVirtualBus,
        NewRecorder,
        NextScene,
        SaveScene,
        NewScene,
        ShowSound,
        ShowKeys,
        ShowRemote,
        Minimize,
        Zoom,
        FullScreen,
        ShowMixer,
        Guide,
        News,
        Report,
        // nobody does it, so what has it is grey
        Nothing,
    ]
);

/// The scene at this place
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = busmix, no_json)]
struct SceneAt(usize);
/// Something that keys can do too
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = busmix, no_json)]
struct Do(Does);
/// The bus that's the main output, by ID
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = busmix, no_json)]
struct Main(Option<String>);

pub fn keys() -> Vec<KeyBinding> {
    let mut keys = vec![
        KeyBinding::new("cmd-,", ShowSettings, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-n", NewInput, None),
        KeyBinding::new("cmd-x", Cut, None),
        KeyBinding::new("cmd-c", CopyText, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("cmd-a", SelectAll, None),
        KeyBinding::new("cmd-e", NextScene, None),
        KeyBinding::new("cmd-s", SaveScene, None),
        KeyBinding::new("cmd-shift-s", NewScene, None),
        KeyBinding::new("cmd-k", ShowKeys, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", FullScreen, None),
        KeyBinding::new("cmd-0", ShowMixer, None),
    ];
    let scenes = ["cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9"];
    keys.extend(scenes.into_iter().enumerate().map(|(at, key)| KeyBinding::new(key, SceneAt(at), None)));
    keys
}

/// What's in the menus
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Shown {
    updates: bool,
    /// What they're about
    steps: [Option<String>; 2],
    /// Their names, and whether they're chosen
    scenes: Vec<(String, bool)>,
    /// Whether the chosen scene has changes to save
    changed: bool,
    /// Inputs and buses: ID, name, and whether they're muted
    strips: [Vec<(String, String, bool)>; 2],
    /// The same, and whether they record
    recorders: Vec<(String, String, bool)>,
    /// Physical buses, and whether they were chosen as the main output
    outputs: Vec<(String, String, bool)>,
    full_screen: bool,
}

impl Shown {
    pub fn of(mixer: &Mixer, full_screen: bool) -> Self {
        let (layout, controls) = (mixer.session.layout(), mixer.controls());
        let inputs = layout.inputs.iter().map(|i| (i.id.clone(), i.name.clone(), &controls.inputs[i.index].level));
        let buses = layout.buses.iter().map(|b| (b.id.clone(), b.name.clone(), &controls.buses[b.index].level));
        let muted = |(id, name, level): (_, _, &busmix_io::engine::Level)| (id, name, level.mute.load(Relaxed));
        let recorders = layout.buses.iter().filter(|b| b.recorder.is_some());
        let outputs = layout.buses.iter().filter(|b| b.goes.is_physical());
        Self {
            updates: updates::state().is_some(),
            steps: mixer.session.steps(),
            scenes: layout.scenes.iter().map(|s| (s.name.clone(), s.chosen)).collect(),
            changed: mixer.scenes.changed,
            strips: [inputs.map(muted).collect(), buses.map(muted).collect()],
            recorders: recorders
                .map(|b| (b.id.clone(), b.name.clone(), mixer.session.recorder(b.index).recording))
                .collect(),
            outputs: outputs.map(|b| (b.id.clone(), b.name.clone(), layout.main == Some(b.index))).collect(),
            full_screen,
        }
    }

    pub fn menus(&self) -> Vec<Menu> {
        let line = MenuItem::separator;
        let step = |name: &str, step: &Option<String>| match step {
            Some(step) => format!("{name} {step}"),
            None => name.to_owned(),
        };
        let updates = match self.updates {
            true => MenuItem::action("Check for Updates…", CheckForUpdates),
            false => MenuItem::action("Check for Updates…", Nothing),
        };
        let busmix = vec![
            MenuItem::action("About Busmix", About),
            updates,
            line(),
            MenuItem::action("Settings…", ShowSettings),
            line(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            line(),
            MenuItem::action("Hide Busmix", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            line(),
            MenuItem::action("Quit and Stop Mixing", Quit),
        ];
        let file = vec![
            MenuItem::action("New Input", NewInput),
            MenuItem::action("New Physical Bus…", NewPhysicalBus),
            MenuItem::action("New Virtual Bus", NewVirtualBus),
            MenuItem::action("New Recorder", NewRecorder),
            line(),
            MenuItem::action("Close Window", Close),
        ];
        let edit = vec![
            MenuItem::os_action(step("Undo", &self.steps[0]), Undo, OsAction::Undo),
            MenuItem::os_action(step("Redo", &self.steps[1]), Redo, OsAction::Redo),
            line(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", CopyText, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ];
        let all = self.scenes.iter().enumerate();
        let mut scenes: Vec<_> =
            all.map(|(at, (name, chosen))| MenuItem::action(name.clone(), SceneAt(at)).checked(*chosen)).collect();
        if !scenes.is_empty() {
            scenes.extend([line(), MenuItem::action("Next Scene", NextScene), line()]);
        }
        let chosen = self.scenes.iter().find(|(_, chosen)| *chosen);
        let save = chosen.map_or("Save Changes".to_owned(), |(name, _)| format!("Save Changes to {name}"));
        scenes.extend([MenuItem::action(save, SaveScene), MenuItem::action("New Scene", NewScene)]);
        let does = |does: fn(String) -> Does, (id, name, on): &(String, String, bool)| {
            MenuItem::action(name.clone(), Do(does(id.clone()))).checked(*on)
        };
        let [inputs, buses] = &self.strips;
        let mut mute: Vec<_> = inputs.iter().map(|s| does(Does::Mute, s)).collect();
        if !inputs.is_empty() && !buses.is_empty() {
            mute.push(line());
        }
        mute.extend(buses.iter().map(|s| does(Does::Mute, s)));
        // one without items is grey
        let submenu = |name: &'static str, items: Vec<MenuItem>| match items.is_empty() {
            true => MenuItem::action(name, Nothing),
            false => MenuItem::submenu(Menu::new(name).items(items)),
        };
        let automatic = self.outputs.iter().all(|(_, _, chosen)| !chosen);
        let mut outputs = vec![MenuItem::action("Automatic", Main(None)).checked(automatic)];
        let one = |(id, name, on): &(String, String, bool)| {
            MenuItem::action(name.clone(), Main(Some(id.clone()))).checked(*on)
        };
        outputs.extend(self.outputs.iter().map(one));
        let mixer = vec![
            submenu("Mute", mute),
            submenu("Record", self.recorders.iter().map(|s| does(Does::Record, s)).collect()),
            line(),
            submenu("Main Output", outputs),
            MenuItem::action("Buffer and Sample Rate…", ShowSound),
            line(),
            MenuItem::action("Keys and MIDI…", ShowKeys),
            MenuItem::action("Remote Control…", ShowRemote),
        ];
        let full = if self.full_screen { "Exit Full Screen" } else { "Enter Full Screen" };
        // the Mac adds the open windows to this one by its name
        let window = vec![
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::action(full, FullScreen),
            line(),
            MenuItem::action("Mixer", ShowMixer),
        ];
        let help = vec![
            MenuItem::action("Busmix Guide", Guide),
            MenuItem::action("What's New", News),
            MenuItem::action("Report a Problem", Report),
        ];
        let all = [
            ("Busmix", busmix),
            ("File", file),
            ("Edit", edit),
            ("Scenes", scenes),
            ("Mixer", mixer),
            ("Window", window),
            ("Help", help),
        ];
        all.into_iter().map(|(name, items)| Menu::new(name).items(items)).collect()
    }
}

/// While one is open, or something is dragged, they'd be gone from under the mouse.
fn is_tracking() -> bool {
    let mode = NSRunLoop::mainRunLoop().currentMode();
    // SAFETY: a constant of the system
    mode.is_some_and(|mode| &*mode == unsafe { NSEventTrackingRunLoopMode })
}

/// Shows the menus, and keeps them as the mixer is.
pub fn start(cx: &mut App) {
    // ours has a name for what it does now, and is where it was designed to be
    let (own, off) = (ns_string!("NSFullScreenMenuItemEverywhere"), false);
    NSUserDefaults::standardUserDefaults().setBool_forKey(off, own);
    cx.bind_keys(keys());
    cx.set_menus(Shown::default().menus());
    // these work without the mixer too
    cx.on_action(|_: &About, cx| {
        cx.spawn(async move |_| {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let app = NSApplication::sharedApplication(mtm);
            // SAFETY: it takes whatever asks for it, or nothing
            let _: () = unsafe { msg_send![&app, orderFrontStandardAboutPanel: std::ptr::null::<NSString>()] };
        })
        .detach();
    });
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Guide, cx| cx.open_url(&format!("{PAGES}/blob/main/docs/guide.md")));
    cx.on_action(|_: &News, cx| cx.open_url(&format!("{PAGES}/releases")));
    cx.on_action(|_: &Report, cx| cx.open_url(&format!("{PAGES}/issues")));
    cx.spawn(async move |cx| {
        let mut shown = Shown::default();
        loop {
            cx.background_executor().timer(LOOK).await;
            cx.update(|cx| {
                if is_tracking() || cx.windows().is_empty() || !cx.has_global::<Running>() {
                    return;
                }
                let full = cx.active_window().and_then(|w| w.update(cx, |_, w, _| w.is_fullscreen()).ok());
                let now = Shown::of(cx.global::<Running>().mixer.read(cx), full.unwrap_or(shown.full_screen));
                if now != shown {
                    cx.set_menus(now.menus());
                    shown = now;
                }
            });
        }
    })
    .detach();
}

impl Mixer {
    /// Does something in the mixer's window, which comes to the front.
    fn in_front(
        &self,
        cx: &mut Context<Self>,
        what: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (Some(mixer), this) = (self.window, cx.entity()) else { return };
        // it may be the one that's asking
        cx.defer(move |cx| {
            let _ = mixer.update(cx, |_, window, cx| {
                window.activate_window();
                this.update(cx, |this, cx| {
                    this.touch_key();
                    what(this, window, cx);
                });
            });
        });
    }

    /// What the menus do, for each window. What can't be done now isn't there, which makes it grey.
    pub fn menu_actions(&self, what: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = |list: List| {
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.open_menu(list, window, cx)
        };
        let mut what = what
            .on_action(cx.listener(|_, _: &CheckForUpdates, _, cx| cx.spawn(async |_, _| updates::check()).detach()))
            .on_action(cx.listener(move |this, _: &ShowSettings, _, cx| this.in_front(cx, open(List::Settings))))
            .on_action(cx.listener(move |this, _: &ShowSound, _, cx| this.in_front(cx, open(List::Sound))))
            .on_action(cx.listener(move |this, _: &ShowRemote, _, cx| this.in_front(cx, open(List::Remote))))
            .on_action(cx.listener(move |this, _: &NewPhysicalBus, _, cx| this.in_front(cx, open(List::Outputs(None)))))
            .on_action(cx.listener(|this, _: &NewInput, _, cx| {
                this.in_front(cx, |this, window, cx| {
                    this.close_menu(window, cx);
                    this.add_input(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &NewVirtualBus, _, cx| {
                this.in_front(cx, |this, window, cx| this.add_virtual(false, window, cx));
            }))
            .on_action(cx.listener(|this, _: &NewRecorder, _, cx| {
                this.in_front(cx, |this, window, cx| this.add_virtual(true, window, cx));
            }))
            .on_action(cx.listener(|this, _: &NewScene, _, cx| {
                this.in_front(cx, |this, window, cx| {
                    this.open_menu(List::Scenes, window, cx);
                    this.add_scene(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ShowKeys, _, cx| this.in_front(cx, Self::open_keys)))
            .on_action(cx.listener(|this, _: &ShowMixer, _, cx| this.in_front(cx, |_, _, _| {})))
            .on_action(cx.listener(|this, Do(does): &Do, _, cx| {
                this.touch_key();
                this.problem = this.session.press(does, true).err();
                cx.notify();
            }))
            .on_action(cx.listener(|this, Main(id): &Main, _, cx| {
                this.touch_key();
                let layout = this.session.layout();
                let bus = id.as_ref().and_then(|id| layout.buses.iter().find(|b| b.id == *id)).map(|b| b.index);
                if bus.is_some() == id.is_some() {
                    this.problem = this.session.set_main(bus).err();
                }
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &Minimize, window, _| window.minimize_window()))
            .on_action(cx.listener(|_, _: &Zoom, window, _| window.zoom_window()))
            .on_action(cx.listener(|_, _: &FullScreen, window, _| window.toggle_fullscreen()));
        if !self.layout.scenes.is_empty() {
            what = what
                .on_action(cx.listener(|this, SceneAt(at): &SceneAt, _, cx| {
                    let scene = this.session.layout().scenes.get(*at).map(|s| s.id.clone());
                    this.choose(scene.map(Does::Scene), cx);
                }))
                .on_action(cx.listener(|this, _: &NextScene, _, cx| this.choose(Some(Does::NextScene), cx)));
        }
        if self.scenes.changed {
            what = what.on_action(cx.listener(|this, _: &SaveScene, _, cx| this.save_chosen(cx)));
        }
        what
    }

    fn choose(&mut self, scene: Option<Does>, cx: &mut Context<Self>) {
        if let Some(scene) = scene {
            self.problem = self.session.press(&scene, true).err();
            self.look_at_scenes(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[MenuItem]) -> Vec<String> {
        let name = |i: &MenuItem| match i {
            MenuItem::Separator => "-".into(),
            MenuItem::Submenu(m) => format!("{} >", m.name),
            MenuItem::SystemMenu(m) => m.name.to_string(),
            MenuItem::Action { name, checked, .. } => format!("{}{name}", if *checked { "*" } else { "" }),
        };
        items.iter().map(name).collect()
    }

    #[test]
    fn menus_say_how_the_mixer_is() {
        let strip = |name: &str, on| (name.to_lowercase(), name.to_owned(), on);
        let shown = Shown {
            steps: [Some("Level of Music".into()), None],
            scenes: vec![("Show".into(), true), ("Break".into(), false)],
            strips: [vec![strip("Mic", true)], vec![strip("Speakers", false)]],
            outputs: vec![strip("Speakers", false)],
            ..Default::default()
        };
        let menus = shown.menus();
        let all: Vec<_> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(all, ["Busmix", "File", "Edit", "Scenes", "Mixer", "Window", "Help"]);
        assert_eq!(names(&menus[2].items)[..2], ["Undo Level of Music", "Redo"]);
        let scenes = ["*Show", "Break", "-", "Next Scene", "-", "Save Changes to Show", "New Scene"];
        assert_eq!(names(&menus[3].items), scenes);
        let mixer = &menus[4].items;
        // without recorders, it's one that can't be chosen
        assert_eq!(names(mixer)[..4], ["Mute >", "Record", "-", "Main Output >"]);
        let (MenuItem::Submenu(mute), MenuItem::Submenu(main)) = (&mixer[0], &mixer[3]) else { panic!() };
        assert_eq!(names(&mute.items), ["*Mic", "-", "Speakers"]);
        assert_eq!(names(&main.items), ["*Automatic", "Speakers"]);
        assert_eq!(names(&Shown::default().menus()[3].items), ["Save Changes", "New Scene"]);
    }
}

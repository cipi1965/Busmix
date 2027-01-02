//! Brings a running mixer to another setup. Only what differs is touched, so that everything else plays on.

use super::*;
use crate::control::Control;
use crate::effects::Preset;
use crate::scenes::Scene;

/// A level on its way to where a scene wants it
pub(super) struct Fade {
    strip: Strip,
    /// The strip in that place could be another one by now
    id: String,
    from: f32,
    to: f32,
    start: Instant,
    time: Duration,
    /// What it was set to the last time
    last: f32,
}

fn level(controls: &Controls, strip: Strip) -> &busmix_engine::Level {
    match strip {
        Strip::Input(i) => &controls.inputs[i].level,
        Strip::Bus(b) => &controls.buses[b].level,
    }
}

impl Shared {
    /// Where a level is going, in dB
    pub(super) fn going(&self, strip: Strip) -> Option<f32> {
        let fades = lock(&self.fades);
        // one that somebody has moved isn't going anywhere
        let moves = |f: &&Fade| f.strip == strip && (level(&self.controls, strip).db() - f.last).abs() <= 0.02;
        fades.iter().find(moves).map(|f| f.to)
    }
    /// Moves all levels on. Returns whether any has to go further.
    fn step_fades(&self) -> bool {
        // never waits for the layout while it has the fades, as others take them the other way round
        let layout = lock(&self.layout).clone();
        let mut fades = lock(&self.fades);
        fades.retain_mut(|f| {
            let there = match f.strip {
                Strip::Input(i) => layout.input(i).is_some_and(|i| i.id == f.id),
                Strip::Bus(b) => layout.bus(b).is_some_and(|b| b.id == f.id),
            };
            let level = level(&self.controls, f.strip);
            // who moves it wants it elsewhere
            if !there || (level.db() - f.last).abs() > 0.02 {
                return false;
            }
            let part = (f.start.elapsed().as_secs_f32() / f.time.as_secs_f32()).min(1.0);
            level.set_db(f.from + (f.to - f.from) * part);
            f.last = level.db();
            part < 1.0
        });
        !fades.is_empty()
    }
}

/// The places of plugins for those wanted: each that's there keeps its own, and what was set in it.
fn arrange(
    now: &[PluginPlace],
    wanted: &[config::Plugin],
    new: impl Fn(&config::Plugin) -> PluginPlace,
) -> Vec<PluginPlace> {
    let mut left = now.to_vec();
    let place = |p: &config::Plugin| match left.iter().position(|l| l.kind == p.kind && l.id == p.id) {
        Some(at) => PluginPlace { on: p.on, ..left.remove(at) },
        None => new(p),
    };
    wanted.iter().map(place).collect()
}
fn same_plugins(a: &[config::Plugin], b: &[config::Plugin]) -> bool {
    let what = |p: &config::Plugin| (p.kind, p.id.clone(), p.on);
    a.iter().map(what).eq(b.iter().map(what))
}

impl Session {
    /// Makes everything as in `wanted`. Strips are the same ones if they have the same ID. Levels of those that are
    /// there get to where they go in `fade` seconds.
    pub fn apply(&self, wanted: &Config, fade: f32) -> Result<()> {
        wanted.check()?;
        let wanted = &wanted.clone().numbered();
        let mut problem = Ok(());
        let mut tried = |result: Result<()>| {
            if problem.is_ok() {
                problem = result;
            }
        };
        let layout = self.layout();
        // first, as levels may need it
        if wanted.faders.most != self.controls().most() {
            tried(self.set_faders(wanted.faders));
        }
        tried(self.set_sound(wanted.sound));
        if wanted.buffers != layout.buffers {
            self.edit(|l| l.buffers = wanted.buffers.clone());
        }
        if wanted.microphone != layout.microphone {
            self.set_microphone(wanted.microphone.clone());
        }
        tried(self.set_vban_port(wanted.vban_port.port));

        // what there is
        for input in layout.inputs.iter().filter(|i| !wanted.inputs.iter().any(|w| w.id == i.id)) {
            self.remove_input(input.index);
        }
        for bus in layout.buses.iter().filter(|b| !wanted.buses.iter().any(|w| w.id == b.id)) {
            self.remove_bus(bus.index);
        }
        for bus in &wanted.buses {
            match layout.buses.iter().find(|b| b.id == bus.id) {
                Some(place) => tried(self.rebuild_bus(place, bus)),
                None => tried(self.add_bus(&Bus { to: vec![], ..bus.clone() }).map(drop)),
            }
        }
        for input in &wanted.inputs {
            match layout.inputs.iter().find(|i| i.id == input.id) {
                Some(place) => tried(self.rebuild_input(place, input)),
                None => tried(self.add_input(input).map(drop)),
            }
        }
        let order = |l: &Layout| {
            let inputs = l.inputs.iter().map(|i| &i.id).eq(wanted.inputs.iter().map(|i| &i.id));
            inputs && l.buses.iter().map(|b| &b.id).eq(wanted.buses.iter().map(|b| &b.id))
        };
        if !order(&self.layout()) {
            self.edit(|l| {
                l.inputs.sort_by_key(|i| wanted.inputs.iter().position(|w| w.id == i.id));
                l.buses.sort_by_key(|b| wanted.buses.iter().position(|w| w.id == b.id));
            });
        }

        // how it's set
        let (now, layout) = (self.config(), self.layout());
        let bus = |id: &String| layout.buses.iter().find(|b| b.id == *id).map(|b| b.index);
        tried(self.set_main(wanted.main.as_ref().and_then(bus)));
        let input = |id: &String| layout.inputs.iter().find(|i| i.id == *id).map(|i| i.index);
        tried(self.keep_output(wanted.output.as_ref().and_then(input)));
        tried(self.set_volume_buttons(wanted.volume_buttons.as_ref().and_then(bus)));
        // a way that ends may be in the way of one that begins
        for begins in [false, true] {
            for (wanted, now) in wanted.buses.iter().filter_map(|w| Some((w, now.buses.iter().find(|n| n.id == w.id)?)))
            {
                let (from, to) = if begins { (wanted, now) } else { (now, wanted) };
                for other in from.to.iter().filter(|id| !to.to.contains(id)) {
                    if let (Some(from), Some(to)) = (bus(&wanted.id), bus(other)) {
                        self.controls().send_bus(from, to, begins);
                    }
                }
            }
        }
        let mut fades = vec![];
        macro_rules! strip {
            ($strip:expr, $place:ident, $now:ident, $wanted:ident) => {{
                let (strip, effects) = ($strip, $strip.effects(self.controls()));
                if $wanted.gain != $now.gain {
                    fades.push((strip, $place.id.clone(), $wanted.gain));
                }
                if $wanted.mute != $now.mute {
                    level(self.controls(), strip).mute.store($wanted.mute, Relaxed);
                }
                let routes = strip.routes(self.controls());
                for bus in &layout.buses {
                    let (was, is) = ($now.levels.get(&bus.id), $wanted.levels.get(&bus.id));
                    if was != is {
                        routes.set_db(bus.index, is.copied().unwrap_or(0.0));
                    }
                    let (was, is) = ($now.mixes.get(&bus.id), $wanted.mixes.get(&bus.id));
                    let other = was != is;
                    if other {
                        let usual = Conversion { to: config::Way::Adaptive, centre: Routes::CENTRE };
                        routes.set_mix(bus.index, is.map_or(Mix::Plain, |c| c.mix()));
                        routes.set_centre(bus.index, is.unwrap_or(&usual).centre);
                    }
                    let (was, is) = ($now.grids.get(&bus.id), $wanted.grids.get(&bus.id));
                    if other || was != is {
                        routes.set_grid(bus.index, is.map(|g| config::grid(g)));
                    }
                }
                if $wanted.noise != $now.noise {
                    $wanted.noise.apply(&effects.noise);
                }
                if $wanted.equalizer != $now.equalizer {
                    $wanted.equalizer.apply(&effects.equalizer);
                }
                if $wanted.compressor != $now.compressor {
                    $wanted.compressor.apply(&effects.compressor);
                }
                if $wanted.ducking != $now.ducking {
                    $wanted.ducking.apply(&effects.ducking);
                    self.listen(strip, &$wanted.ducking);
                }
                if $wanted.detour != $now.detour {
                    tried(self.set_detour(strip, DetourPlace::of(&$wanted.detour)));
                    let (to, from) = (strip.detour(self.controls()), &$wanted.detour);
                    to.on.store(from.on, Relaxed);
                    to.silent.store(from.silent, Relaxed);
                    to.send.set_db(from.send);
                    to.back.set_db(from.back);
                }
                if !same_plugins(&$wanted.plugins, &$now.plugins) {
                    let places =
                        arrange(&$place.plugins, &$wanted.plugins, |p| self.places(std::slice::from_ref(p)).remove(0));
                    self.edit(|l| l.plugins_mut(strip).into_iter().for_each(|p| *p = places.clone()));
                }
                if $wanted.loudness_target != $now.loudness_target {
                    strip.loudness(self.controls()).set_target($wanted.loudness_target);
                }
            }};
        }
        for place in &layout.inputs {
            let is = wanted.inputs.iter().find(|w| w.id == place.id);
            let (Some(wanted), Some(now)) = (is, now.inputs.iter().find(|n| n.id == place.id)) else { continue };
            let controls = &self.controls().inputs[place.index];
            if wanted.solo != now.solo {
                controls.solo.store(wanted.solo, Relaxed);
            }
            for bus in layout.buses.iter().filter(|b| wanted.to.contains(&b.id) != now.to.contains(&b.id)) {
                controls.route(bus.index, wanted.to.contains(&bus.id));
            }
            if wanted.gate != now.gate {
                wanted.gate.apply(&controls.effects.gate);
            }
            strip!(Strip::Input(place.index), place, now, wanted);
        }
        for place in &layout.buses {
            let is = wanted.buses.iter().find(|w| w.id == place.id);
            let (Some(wanted), Some(now)) = (is, now.buses.iter().find(|n| n.id == place.id)) else { continue };
            let controls = &self.controls().buses[place.index];
            if wanted.limiter != now.limiter {
                wanted.limiter.apply(&controls.effects.limiter);
            }
            if wanted.delay != now.delay {
                wanted.delay.apply(&controls.lag);
            }
            if wanted.matrix != now.matrix {
                controls.outputs.set(wanted.matrix.as_deref().map(config::matrix));
            }
            if wanted.adaptive != now.adaptive {
                controls.outputs.set_adaptive(wanted.adaptive);
            }
            strip!(Strip::Bus(place.index), place, now, wanted);
        }
        self.fade(fades, fade);
        // the engine gets what it needs for delays and for other numbers of channels
        self.edit(|l| {
            l.scenes = wanted.scenes.iter().cloned().map(Arc::new).collect();
            l.controls = wanted.controls.clone();
            l.midi = wanted.midi.clone();
        });
        problem
    }

    fn fade(&self, levels: Vec<(Strip, String, f32)>, seconds: f32) {
        if levels.is_empty() {
            return;
        }
        let mut fades = lock(&self.shared.fades);
        let idle = fades.is_empty();
        for (strip, id, to) in levels {
            fades.retain(|f| f.strip != strip);
            let level = level(self.controls(), strip);
            let from = level.db();
            if seconds > 0.0 {
                let (start, time) = (Instant::now(), Duration::from_secs_f32(seconds));
                fades.push(Fade { strip, id, from, to, start, time, last: from });
            } else {
                level.set_db(to);
            }
        }
        // it ends when there's nothing left to do, which it finds out while nobody can add something
        if idle && !fades.is_empty() {
            let shared = self.shared.clone();
            let run = move || {
                while !shared.stop.load(SeqCst) && shared.step_fades() {
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            if std::thread::Builder::new().name("fades".into()).spawn(run).is_err() {
                for f in fades.drain(..) {
                    level(self.controls(), f.strip).set_db(f.to);
                }
            }
        }
    }

    fn rebuild_input(&self, place: &InputPlace, wanted: &Input) -> Result<()> {
        let strip = Strip::Input(place.index);
        if place.name != wanted.name {
            self.rename_input(place.index, &wanted.name)?;
        }
        self.set_channels(strip, wanted.channels)?;
        let mut left = place.sources.clone();
        let mut there = |s: &Source| left.iter().position(|l| l.from == s.from).map(|at| left.remove(at).index);
        let found: Vec<_> = wanted.sources.iter().map(|s| (there(s), s)).collect();
        // first, as an input can be some things only once
        left.iter().for_each(|s| self.remove_source(s.index));
        let mut order = vec![];
        for (index, source) in found {
            order.push((index.map_or_else(|| self.add_source(place.index, source), Ok)?, source));
        }
        for (index, source) in &order {
            let level = &self.controls().sources[*index];
            if (level.db() * 10.0).round() / 10.0 != source.gain {
                level.set_db(source.gain);
            }
            level.mute.store(source.mute, Relaxed);
            let now = self.layout();
            let now = now.inputs.iter().flat_map(|i| &i.sources).find(|s| s.index == *index).cloned();
            let Some(now) = now else { continue };
            if now.channels != source.channels {
                self.set_source_channels(*index, &source.channels)?;
            }
            if now.direct != source.direct {
                self.set_direct(*index, source.direct);
            }
            if now.delay != source.delay {
                self.set_delay(*index, source.delay)?;
            }
        }
        let order: Vec<_> = order.iter().map(|(index, _)| *index).collect();
        self.edit(|l| {
            let input = l.inputs.iter_mut().filter(|i| i.index == place.index);
            input.for_each(|i| i.sources.sort_by_key(|s| order.iter().position(|o| *o == s.index)));
        });
        Ok(())
    }

    fn rebuild_bus(&self, place: &BusPlace, wanted: &Bus) -> Result<()> {
        let index = place.index;
        if place.name != wanted.name {
            self.rename_bus(index, &wanted.name)?;
        }
        self.set_channels(Strip::Bus(index), wanted.channels)?;
        let goes = Goes::of(wanted);
        if place.goes != goes {
            self.set_goes(index, goes);
        }
        if place.recorder != wanted.recorder {
            match &wanted.recorder {
                Some(recorder) if place.recorder.is_some() => self.set_recorder(index, recorder.clone())?,
                recorder => self.edit(|l| {
                    l.buses.iter_mut().filter(|b| b.index == index).for_each(|b| b.recorder = recorder.clone());
                }),
            }
        }
        if self.layout().bus(index).is_some_and(|b| b.outputs != wanted.outputs) {
            self.set_bus_outputs(index, &wanted.outputs)?;
        }
        if place.heard_by != wanted.heard_by {
            // it may just have been taken from another one, which gets there on its own
            self.edit(|l| {
                let all = &wanted.heard_by;
                l.buses.iter_mut().for_each(|b| b.heard_by.retain(|a| !all.iter().any(|w| w.eq_ignore_ascii_case(a))));
                l.buses.iter_mut().filter(|b| b.index == index).for_each(|b| b.heard_by = all.clone());
            });
        }
        if place.sendspin != wanted.sendspin {
            self.set_sendspin(index, wanted.sendspin);
        }
        if place.vban != wanted.vban {
            self.set_vban(index, wanted.vban.clone())?;
        }
        self.edit(|l| {
            l.buses.iter_mut().filter(|b| b.index == index).for_each(|b| b.number = wanted.number);
        });
        self.set_device_volume(index, wanted.device_volume)
    }

    /// A person begins to change something. What they did before is a step of its own.
    pub fn begin(&self) {
        self.end(None);
        let now = self.config();
        lock(&self.shared.history).began = Some(now);
    }
    /// That's done, so it can be undone. Without a name, it's called what it is.
    pub fn end(&self, name: Option<String>) {
        let began = lock(&self.shared.history).began.take();
        if let Some(before) = began {
            let now = self.config();
            // it only fails for what can't be written into a file either
            let _ = lock(&self.shared.history).add(&before, &now, name);
        }
    }
    /// What undoing and redoing would be about, such as "Level of Music"
    pub fn steps(&self) -> [Option<String>; 2] {
        lock(&self.shared.history).names()
    }
    pub fn undo(&self) -> Result<()> {
        self.step_back(false)
    }
    pub fn redo(&self) -> Result<()> {
        self.step_back(true)
    }
    fn step_back(&self, redo: bool) -> Result<()> {
        self.end(None);
        let now = self.config();
        let wanted = lock(&self.shared.history).back(&now, redo)?;
        wanted.map_or(Ok(()), |w| self.apply(&w, 0.0))
    }
    /// Does something that can be undone, whoever wants it. What a person is in the middle of isn't part of it.
    fn whole<T>(&self, name: String, what: impl FnOnce() -> Result<T>) -> Result<T> {
        self.end(None);
        let before = self.config();
        let done = what()?;
        let _ = lock(&self.shared.history).add(&before, &self.config(), Some(name));
        Ok(done)
    }

    /// Changes a strip's effects, but for its ducking, to those of a preset.
    pub fn set_effects(&self, strip: Strip, name: &str, effects: &Preset) -> Result<()> {
        self.whole(format!("Preset {name}"), || {
            effects.apply(strip, self.controls());
            Ok(())
        })
    }

    /// Sets the mixer as a scene has it.
    pub fn choose_scene(&self, id: &str) -> Result<()> {
        let layout = self.layout();
        let scene = layout.scenes.iter().find(|s| s.id == id).ok_or(format!("there is no scene with the ID {id}"))?;
        self.whole(format!("Scene {}", scene.name), || {
            let mut config = self.config();
            scene.put(&mut config);
            config.scenes.iter_mut().for_each(|s| s.chosen = s.id == id);
            self.apply(&config, scene.fade)
        })
    }
    /// The one after the one that was chosen last, and after the last one the first
    pub fn next_scene(&self) -> Result<()> {
        let scenes = self.layout().scenes;
        let at = scenes.iter().position(|s| s.chosen).map_or(0, |at| (at + 1) % scenes.len());
        scenes.get(at).map_or(Err("there are no scenes".into()), |s| self.choose_scene(&s.id))
    }
    /// Whether the mixer isn't any more as the scene that was chosen last has it
    pub fn is_scene_changed(&self) -> bool {
        let now = self.config();
        let Some(scene) = now.scenes.iter().find(|s| s.chosen) else { return false };
        let mut wanted = now.clone();
        scene.put(&mut wanted);
        wanted != now
    }
    /// Keeps how it is now as a scene, which is then the chosen one.
    pub fn add_scene(&self, name: &str) -> Result<String> {
        check_name(name)?;
        let scene = Scene::of(new_id(), name.trim().into(), &self.config());
        let id = scene.id.clone();
        self.edit(|l| {
            l.scenes.iter_mut().filter(|s| s.chosen).for_each(|s| Arc::make_mut(s).chosen = false);
            l.scenes.push(Arc::new(Scene { chosen: true, ..scene }));
        });
        Ok(id)
    }
    /// The same for one that's there
    pub fn save_scene(&self, id: &str) {
        let now = self.config();
        self.edit(|l| {
            for scene in l.scenes.iter_mut().map(Arc::make_mut) {
                scene.chosen = scene.id == id;
                if scene.chosen {
                    scene.keep(&now);
                }
            }
        });
    }
    pub fn set_scene(&self, id: &str, change: impl FnOnce(&mut Scene)) -> Result<()> {
        let layout = self.layout();
        let Some(scene) = layout.scenes.iter().find(|s| s.id == id) else { return Ok(()) };
        let mut scene = Scene::clone(scene);
        change(&mut scene);
        scene.check()?;
        self.edit(|l| l.scenes.iter_mut().filter(|s| s.id == id).for_each(|s| *s = Arc::new(scene.clone())));
        Ok(())
    }
    pub fn remove_scene(&self, id: &str) {
        self.edit(|l| {
            l.scenes.retain(|s| s.id != id);
            l.controls.retain(|c| !c.does.is_about(id));
        });
    }

    pub fn set_controls(&self, controls: Vec<Control>) {
        self.edit(|l| l.controls = controls);
    }
    /// Whether a MIDI device is told what changes
    pub fn set_sends_back(&self, device: &str, on: bool) {
        self.edit(|l| {
            l.midi.sends_back.retain(|d| d != device);
            if on {
                l.midi.sends_back.push(device.into());
            }
        });
    }
}

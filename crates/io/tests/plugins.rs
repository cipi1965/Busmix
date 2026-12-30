//! Plugins in their own program, also ones that go wrong. Build `busmix-plugin-host` first.

use busmix_io::{Condition, Config, Kind, Plugin, Session, Sound, Strip};
use std::ops::Deref;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Once, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

fn prepare() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let name = if cfg!(windows) { "busmix-plugins.exe" } else { "busmix-plugins" };
        let here = std::env::current_exe().unwrap();
        let helper = here.ancestors().map(|a| a.join(name)).find(|p| p.is_file());
        let helper = helper.expect("build busmix-plugin-host first");
        let home = std::env::temp_dir().join(format!("busmix-plugins-{}", std::process::id()));
        // the only test threads there are wait for this
        unsafe {
            std::env::set_var("BUSMIX_PLUGINS", helper);
            std::env::set_var("BUSMIX_HOME", home);
        }
    });
}

/// Held by every session here, and alone by one that ends the plugins' programs: it would end those of the others too
static PROGRAMS: RwLock<()> = RwLock::new(());

/// A session, and its hold on [`PROGRAMS`], which goes after it
struct Running<T>(Session, #[allow(dead_code)] T);
impl<T> Deref for Running<T> {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.0
    }
}

fn start(input: &str, bus: &str) -> Running<RwLockReadGuard<'static, ()>> {
    run(&setup(input, bus))
}
fn run(config: &Config) -> Running<RwLockReadGuard<'static, ()>> {
    let hold = PROGRAMS.read().unwrap_or_else(PoisonError::into_inner);
    prepare();
    Running(Session::start(config, None).unwrap(), hold)
}
fn start_alone() -> Running<RwLockWriteGuard<'static, ()>> {
    let hold = PROGRAMS.write().unwrap_or_else(PoisonError::into_inner);
    prepare();
    Running(Session::start(&setup("", ""), None).unwrap(), hold)
}
fn setup(input: &str, bus: &str) -> Config {
    let text = format!(
        "[[input]]\nid = \"i\"\nname = \"Tone\"\nto = [\"b\"]\nsource = [{{ from = {{ tone = 440.0 }} }}]\n{input}\n\
         [[bus]]\nid = \"b\"\nname = \"Bus\"\n{bus}\n"
    );
    Config::parse(&text).unwrap()
}
fn test(id: &str) -> Plugin {
    Plugin { kind: Kind::Test, id: id.into(), name: id.into(), maker: String::new(), on: true, state: String::new() }
}
const INPUT: Strip = Strip::Input(0);
const BUS: Strip = Strip::Bus(0);
/// How loud the tone is
const LEVEL: f32 = 0.1;

#[track_caller]
fn until(session: &Session, what: &str, seconds: f32, ready: impl Fn(&Session) -> bool) {
    let started = Instant::now();
    while !ready(session) {
        let status = session.plugin_status();
        assert!(started.elapsed().as_secs_f32() < seconds, "{what}: {status:#?}, peak {}", peak(session));
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("{what}: after {} ms", started.elapsed().as_millis());
}
fn peak(session: &Session) -> f32 {
    session.controls().buses[0].level.take_peaks();
    std::thread::sleep(Duration::from_millis(60));
    session.controls().buses[0].level.take_peaks()[0]
}
fn hears(level: f32) -> impl Fn(&Session) -> bool {
    move |s| (peak(s) - level).abs() < level * 0.04
}
fn is(key: u64, wanted: Condition) -> impl Fn(&Session) -> bool {
    move |s| s.plugin_status().plugins.get(&key) == Some(&wanted)
}

fn delayed(strip: Strip, ms: f64) -> impl Fn(&Session) -> bool {
    move |s| s.plugin_status().delays_ms.get(&strip).is_some_and(|d| (d - ms).abs() < 0.01)
}

#[test]
fn sound_goes_through_plugins_that_can_change_while_it_runs() {
    let session = start("", "");
    until(&session, "without", 5.0, hears(LEVEL));
    let first = session.add_plugin(INPUT, &test("gain")).unwrap();
    until(&session, "one", 5.0, hears(LEVEL / 2.0));
    let second = session.add_plugin(INPUT, &test("gain")).unwrap();
    until(&session, "two", 5.0, hears(LEVEL / 4.0));
    let on_bus = session.add_plugin(BUS, &test("gain")).unwrap();
    until(&session, "one on the bus", 5.0, hears(LEVEL / 8.0));
    // a block of 10 ms, and what they say they add
    until(&session, "the delay of the input", 5.0, delayed(INPUT, 10.0 + 128.0 / 48.0));
    until(&session, "the delay of the bus", 5.0, delayed(BUS, 10.0 + 64.0 / 48.0));
    session.set_plugin_on(first, false);
    until(&session, "one is off", 5.0, hears(LEVEL / 4.0));
    session.move_plugin(first, 1);
    assert_eq!(session.layout().inputs[0].plugins.iter().map(|p| p.key).collect::<Vec<_>>(), [second, first]);
    session.remove_plugin(second);
    until(&session, "only one that's off", 5.0, hears(LEVEL / 2.0));
    until(&session, "no delay is left", 5.0, |s| !s.plugin_status().delays_ms.contains_key(&INPUT));
    session.remove_plugin(on_bus);
    until(&session, "none works", 5.0, hears(LEVEL));
    let nothing = session.add_plugin(INPUT, &test("nothing")).unwrap();
    until(&session, "it doesn't exist", 5.0, is(nothing, Condition::Failed("there's no such test".into())));
    assert_eq!(session.plugin_status().crashes, 0);
}

#[test]
fn settings_are_kept_and_follow_a_copy() {
    let session = start("", "");
    let key = session.add_plugin(INPUT, &test("gain")).unwrap();
    until(&session, "it works", 5.0, is(key, Condition::Works));
    // the test plugin is half as loud with each opening, and remembers that
    session.open_plugin(key);
    until(&session, "it was opened", 5.0, hears(LEVEL / 4.0));
    until(&session, "it has no window", 5.0, |s| s.plugin_status().windowless.contains(&key));
    session.update_plugins();
    let config = session.config();
    assert_eq!(config.inputs[0].plugins[0].state, "MQ==");
    let text = toml::to_string(&config).unwrap();
    assert_eq!(Config::parse(&text).unwrap(), config);

    let copy = session.duplicate_input(0).unwrap();
    session.remove_input(0);
    until(&session, "the copy is as loud", 5.0, |s| {
        let key = s.layout().input(copy).unwrap().plugins[0].key;
        is(key, Condition::Works)(s)
    });
    // another rate starts everything again
    session.set_sound(Sound { rate: 96_000, buffer: 256 }).unwrap();
    until(&session, "the new rate", 5.0, delayed(Strip::Input(copy), 10.0 + 64.0 / 96.0));
    assert_eq!(session.plugin_status().crashes, 0);
    drop(session);
    let session = run(&config);
    until(&session, "after a restart", 5.0, hears(LEVEL / 4.0));
}

#[test]
fn a_crash_leaves_the_sound_and_ends_after_three_times() {
    let session = start("", "");
    let good = session.add_plugin(BUS, &test("gain")).unwrap();
    until(&session, "the good one works", 5.0, hears(LEVEL / 2.0));
    let bad = session.add_plugin(INPUT, &test("crash")).unwrap();
    until(&session, "it crashed", 10.0, |s| s.plugin_status().crashes == 1);
    // the sound goes on, with or without plugins
    let started = Instant::now();
    while !is(bad, Condition::GaveUp)(&session) {
        assert!(peak(&session) > LEVEL * 0.2, "it was silent");
        assert!(started.elapsed() < Duration::from_secs(15), "{:#?}", session.plugin_status());
    }
    assert_eq!(session.plugin_status().crashes, 3);
    until(&session, "the good one goes on", 5.0, hears(LEVEL / 2.0));
    assert_eq!(session.plugin_status().plugins[&good], Condition::Works);
    session.retry_plugin(bad);
    until(&session, "it gets another chance", 5.0, is(bad, Condition::Works));
    until(&session, "and crashes", 5.0, |s| s.plugin_status().crashes == 4);
    session.remove_plugin(bad);
    until(&session, "it's gone", 5.0, hears(LEVEL / 2.0));
}

#[test]
fn one_that_crashes_when_it_starts_gives_up_too() {
    let session = start("", "");
    let bad = session.add_plugin(INPUT, &test("crash-loading")).unwrap();
    until(&session, "it gave up", 10.0, is(bad, Condition::GaveUp));
    until(&session, "the sound is there", 5.0, hears(LEVEL));
}

#[test]
fn one_that_hangs_is_ended() {
    let session = start("", "");
    let bad = session.add_plugin(INPUT, &test("hang")).unwrap();
    let good = session.add_plugin(BUS, &test("gain")).unwrap();
    until(&session, "it hangs", 10.0, |s| s.plugin_status().crashes == 1);
    until(&session, "it gave up", 20.0, is(bad, Condition::GaveUp));
    until(&session, "the good one goes on", 5.0, hears(LEVEL / 2.0));
    assert_eq!(session.plugin_status().plugins[&good], Condition::Works);
}

#[test]
fn a_slow_one_is_skipped_and_doesnt_hold_up_others() {
    let session = start("", "");
    let slow = session.add_plugin(INPUT, &test("slow")).unwrap();
    until(&session, "it was late", 10.0, |s| s.plugin_status().late >= 2);
    let status = session.plugin_status();
    assert_eq!((status.crashes, &status.plugins[&slow]), (0, &Condition::Works));
    until(&session, "it's still used", 5.0, hears(LEVEL / 2.0));
}

#[cfg(unix)]
#[test]
fn ending_the_program_only_leaves_plugins_out_for_a_moment() {
    let session = start_alone();
    let key = session.add_plugin(INPUT, &test("gain")).unwrap();
    until(&session, "it works", 5.0, hears(LEVEL / 2.0));
    let ours = std::process::id().to_string();
    let killed = std::process::Command::new("pkill").args(["-9", "-P", &ours, "busmix-plugins"]).status().unwrap();
    assert!(killed.success());
    until(&session, "it's noticed", 5.0, |s| s.plugin_status().crashes == 1);
    until(&session, "it's back", 5.0, |s| is(key, Condition::Works)(s) && hears(LEVEL / 2.0)(s));
}

#[test]
fn one_that_isnt_here_keeps_its_settings() {
    let plugin = "[[input.plugin]]\nkind = \"vst3\"\nid = \"00\"\nname = \"Far away\"\nstate = \"TQ==\"";
    let session = start(plugin, "");
    let key = session.layout().inputs[0].plugins[0].key;
    until(&session, "it's missing", 60.0, is(key, Condition::Missing));
    until(&session, "the sound is there", 5.0, hears(LEVEL));
    assert_eq!(session.config().inputs[0].plugins[0].state, "TQ==");
    assert!(session.controls().inputs[0].routed(0) && !session.controls().inputs[0].level.mute.load(Relaxed));
    let found = session.found_plugins();
    println!("{} plugins, {:?}", found.plugins.len(), found.unusable);
}

/// Every plugin on this computer: it works, and goes on with its settings after a restart.
#[test]
#[ignore = "depends on what's installed"]
fn real_plugins_work() {
    let session = start("", "");
    session.look_for_plugins(false);
    until(&session, "all were found", 120.0, |s| s.found_plugins().complete);
    let found = session.found_plugins();
    println!("can't be used: {:?}", found.unusable);
    let only = std::env::var("BUSMIX_ONLY").unwrap_or_default();
    let mut problems = vec![];
    for plugin in found.plugins.iter().filter(|p| only.split(',').any(|o| p.name.contains(o))) {
        let key = session.add_plugin(INPUT, &Plugin::new(plugin)).unwrap();
        let started = Instant::now();
        let mut condition = Condition::Starting;
        while condition == Condition::Starting && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
            condition = session.plugin_status().plugins.get(&key).cloned().unwrap_or_default();
        }
        std::thread::sleep(Duration::from_millis(600));
        let (level, delay) = (peak(&session), session.plugin_status().delays_ms.get(&INPUT).copied());
        session.update_plugins();
        let state = session.config().inputs[0].plugins[0].clone();
        session.remove_plugin(key);
        // again, with its settings
        let key = session.add_plugin(INPUT, &state).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        session.update_plugins();
        let same = session.config().inputs[0].plugins[0].state == state.state;
        println!(
            "{:10} {:22} {condition:?}, peak {level:.3}, delay {delay:.1?} ms, {} letters of settings, same after a \
             restart: {same}",
            plugin.kind.name(),
            plugin.name,
            state.state.len()
        );
        let now = session.plugin_status();
        if condition != Condition::Works || now.plugins.get(&key) != Some(&Condition::Works) || state.state.is_empty() {
            problems.push(plugin.name.clone());
        }
        session.remove_plugin(key);
    }
    let status = session.plugin_status();
    assert_eq!((problems, status.crashes), (vec![], 0));
}

/// Shows the window of each plugin whose name has `BUSMIX_ONLY` in it, for a moment.
#[test]
#[ignore = "shows windows"]
fn windows_open() {
    let session = start("", "");
    session.look_for_plugins(false);
    until(&session, "all were found", 120.0, |s| s.found_plugins().complete);
    let only = std::env::var("BUSMIX_ONLY").unwrap_or_default();
    let found = session.found_plugins();
    for plugin in found.plugins.iter().filter(|p| only.split(',').any(|o| p.name.contains(o))) {
        let key = session.add_plugin(INPUT, &Plugin::new(plugin)).unwrap();
        until(&session, &plugin.name, 20.0, is(key, Condition::Works));
        session.open_plugin(key);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!session.plugin_status().windowless.contains(&key), "{} has no window", plugin.name);
        session.remove_plugin(key);
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(session.plugin_status().crashes, 0);
}

/// Plays silently for `BUSMIX_SECONDS` through plugins named in `BUSMIX_ONLY`, on an input and a bus.
#[test]
#[ignore = "opens the default output (silently), for a while"]
fn long_run() {
    let session = start("", "device = \"default\"\nmute = true");
    session.look_for_plugins(false);
    until(&session, "all were found", 120.0, |s| s.found_plugins().complete);
    let only = std::env::var("BUSMIX_ONLY").unwrap_or_default();
    let found = session.found_plugins();
    let wanted: Vec<_> = found.plugins.iter().filter(|p| only.split(',').any(|o| p.name == o)).collect();
    assert!(!wanted.is_empty() || only == "none", "none of them is here");
    let keys = [INPUT, BUS]
        .map(|s| wanted.iter().map(|p| session.add_plugin(s, &Plugin::new(p)).unwrap()).collect::<Vec<_>>());
    for key in keys.iter().flatten() {
        until(&session, "one works", 20.0, is(*key, Condition::Works));
    }
    std::thread::sleep(Duration::from_secs(2));
    let count = |s: &Session| {
        let now = s.status();
        ([now.sources[0].glitches, now.buses[0].glitches], s.plugin_status().late)
    };
    let before = count(&session);
    println!("running: {} plugins, delays {:?} ms, {before:?}", wanted.len() * 2, session.plugin_status().delays_ms);
    let seconds: u64 = std::env::var("BUSMIX_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
    let (mut last, mut told) = (before, 0);
    for second in 1..=seconds {
        std::thread::sleep(Duration::from_secs(1));
        let now = count(&session);
        if now != last && told < 40 {
            let clock = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() % 86_400;
            println!("after {second} s, at {clock}: source and bus {:?}, {} times late", now.0, now.1);
            told += 1;
        }
        last = now;
    }
    let bus = session.status().buses[0].clone();
    println!("{seconds} s with {} frames at {} Hz: {:?} glitches, {} times late", bus.block, bus.rate, last.0, last.1);
    assert_eq!((last, session.plugin_status().crashes), (before, 0));
}

/// Settings that aren't the usual ones are heard, and stay. `BUSMIX_STATE` is such settings of `BUSMIX_ONLY`.
#[test]
#[ignore = "needs a plugin's settings"]
fn changed_settings_stay() {
    let var = |name| std::env::var(name).unwrap_or_default();
    let session = start("", "");
    session.look_for_plugins(false);
    until(&session, "all were found", 120.0, |s| s.found_plugins().complete);
    let found = session.found_plugins();
    for plugin in found.plugins.iter().filter(|p| p.name == var("BUSMIX_ONLY") && p.kind.name() == var("BUSMIX_KIND")) {
        for state in [String::new(), var("BUSMIX_STATE")] {
            let key = session.add_plugin(INPUT, &Plugin { state: state.clone(), ..Plugin::new(plugin) }).unwrap();
            until(&session, "it works", 20.0, is(key, Condition::Works));
            std::thread::sleep(Duration::from_millis(500));
            session.update_plugins();
            let now = session.config().inputs[0].plugins[0].state.clone();
            println!("given {state:?}: peak {:.3}, has {now}", peak(&session));
            // an Audio Unit's are in any order
            assert!(state.is_empty() || now.len() == state.len(), "it has other settings");
            session.remove_plugin(key);
        }
    }
}

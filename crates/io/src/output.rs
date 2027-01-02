//! Keeps one of our virtual outputs as the system's default output, so that all sound comes to the mixer whatever is
//! connected. Meanwhile the system's volume, which is that output's, is the fader of a bus.

use crate::platform::{self, Dial};
use crate::session::{Shared, lock};
use crate::volume::{AGAIN, Follow, OFTEN};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The system takes a moment to change its output.
const TAKES: Duration = Duration::from_millis(150);
/// Another program may want its own default output all the time. Then it gets that.
const FIGHTS: (usize, Duration) = (5, Duration::from_secs(10));
/// How long the system may take to go back
const BACK: Duration = Duration::from_secs(1);

/// What others need to know of it
#[derive(Default)]
pub(crate) struct Kept {
    /// The real output that was the default for a moment, as it was connected or the user chose it
    pub chosen: Mutex<Option<String>>,
    /// Another program wants its own too much
    pub lost: AtomicBool,
}

/// The system's choice of an output. Tests have their own.
trait System {
    /// Our output's ID, if it's there
    fn ours(&self) -> Option<String>;
    /// The default output, or one for each role where there are some
    fn defaults(&self) -> Vec<Option<String>>;
    /// The answer is false if there's no such device.
    fn make_default(&self, role: usize, id: &str) -> bool;
    /// One of the mixer's devices, not only the one that's kept
    fn is_own(&self, id: &str) -> bool;
    /// Some real output
    fn any(&self) -> Option<String>;
}

struct Real(String);

impl System for Real {
    fn ours(&self) -> Option<String> {
        platform::output_of(&self.0)
    }
    fn defaults(&self) -> Vec<Option<String>> {
        platform::default_outputs()
    }
    fn make_default(&self, role: usize, id: &str) -> bool {
        platform::set_default_output(role, id)
    }
    fn is_own(&self, id: &str) -> bool {
        platform::is_own_output(id)
    }
    fn any(&self) -> Option<String> {
        let devices = platform::devices().ok()?;
        let mut real: Vec<_> = devices.into_iter().filter(|d| !d.own && d.outputs > 0 && !d.is_asio()).collect();
        real.sort_by_key(|d| !d.built_in);
        real.into_iter().next().map(|d| d.id)
    }
}

struct Keeping<S> {
    system: S,
    /// The last real ones, by role
    before: Vec<Option<String>>,
    /// When it was taken back
    taken: Vec<Instant>,
    lost: bool,
}

impl<S: System> Keeping<S> {
    /// `before` is the last real default that's known, as ours may be it already.
    fn new(system: S, before: Option<String>) -> Self {
        let before = vec![before; system.defaults().len()];
        Self { system, before, taken: vec![], lost: false }
    }

    /// Makes ours the default if it isn't. The answer is the real one that was it instead, if that's another than before.
    fn step(&mut self, now: Instant) -> Option<String> {
        if self.taken.last().is_some_and(|t| now < *t + TAKES) {
            return None;
        }
        let (defaults, mut chosen) = (self.system.defaults(), None);
        for (role, (is, before)) in defaults.iter().zip(&mut self.before).enumerate() {
            if let Some(real) = is.as_ref().filter(|id| !self.system.is_own(id)) {
                if role == 0 && before.as_ref() != Some(real) {
                    chosen = Some(real.clone());
                }
                *before = Some(real.clone());
            }
        }
        let Some(ours) = self.system.ours() else { return chosen };
        let away: Vec<_> = (0..defaults.len()).filter(|r| defaults[*r].as_ref() != Some(&ours)).collect();
        if away.is_empty() {
            // the user may have chosen it again
            self.lost = false;
            return chosen;
        }
        self.taken.retain(|t| now < *t + FIGHTS.1);
        self.lost |= self.taken.len() >= FIGHTS.0;
        if !self.lost {
            self.taken.push(now);
            for role in away {
                self.system.make_default(role, &ours);
            }
        }
        chosen
    }

    /// Gives the system its last real one back. The answer is false if it isn't there yet.
    fn end(&self) -> bool {
        let Some(ours) = self.system.ours() else { return true };
        let mut done = true;
        for (role, _) in self.system.defaults().iter().enumerate().filter(|(_, is)| **is == Some(ours.clone())) {
            done = false;
            let before = self.before.get(role).cloned().flatten();
            if !before.is_some_and(|id| self.system.make_default(role, &id))
                && let Some(any) = self.system.any()
            {
                self.system.make_default(role, &any);
            }
        }
        done
    }
}

/// Keeps it until it's dropped. Then the system has its last real output again.
pub(crate) struct Keeper {
    /// Of the input
    pub id: String,
    shared: Arc<Shared>,
    ends: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Keeper {
    pub fn start(shared: Arc<Shared>, id: String, before: Option<String>) -> Option<Self> {
        let ends = Arc::new(AtomicBool::new(false));
        let (its, run, cable) = (ends.clone(), shared.clone(), id.clone());
        let keep = move || keep(&run, Keeping::new(Real(cable), before), &its);
        let thread = std::thread::Builder::new().name("system output".into()).spawn(keep).ok()?;
        Some(Self { id, shared, ends, thread: Some(thread) })
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.ends.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.shared.output.lost.store(false, Relaxed);
    }
}

/// The bus that the volume buttons control
fn controlled(shared: &Shared, last: Option<usize>) -> Option<usize> {
    let master = shared.master();
    let layout = lock(&shared.layout);
    let there = |bus: &usize| layout.bus(*bus).is_some();
    // for a moment there may be no main output
    let main = || {
        let physical = layout.buses.iter().find(|b| b.goes.is_physical()).map(|b| b.index);
        master.filter(there).or(last.filter(there)).or(layout.main).or(physical)
    };
    layout.volume_buttons.filter(there).or_else(main)
}

fn keep(shared: &Shared, mut keeping: Keeping<Real>, ends: &AtomicBool) {
    let mut follow: Option<(usize, String, Follow<Dial>)> = None;
    let (mut bus, mut tried): (Option<usize>, Option<Instant>) = (None, None);
    while !ends.load(Relaxed) {
        let now = Instant::now();
        if let Some(chosen) = keeping.step(now) {
            *lock(&shared.output.chosen) = Some(chosen);
            shared.nudge();
        }
        shared.output.lost.store(keeping.lost, Relaxed);

        bus = controlled(shared, bus);
        let ours = keeping.system.ours();
        if follow.as_ref().is_some_and(|(b, id, _)| bus != Some(*b) || ours.as_ref() != Some(id)) {
            (follow, tried) = (None, None);
        }
        if let (None, Some(bus), Some(ours)) = (&follow, bus, ours)
            && tried.is_none_or(|t| now >= t + AGAIN)
        {
            tried = Some(now);
            let level = &shared.controls().buses[bus].level;
            let dial = Dial::open(&ours).ok().and_then(|d| Follow::show(d, level, now));
            follow = dial.map(|f| (bus, ours, f));
        }
        if let Some((bus, _, dial)) = &mut follow
            && dial.step(&shared.controls().buses[*bus].level, now).is_none()
        {
            follow = None;
        }
        std::thread::sleep(OFTEN);
    }
    let ended = Instant::now();
    while !keeping.end() && ended.elapsed() < BACK {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Two roles, and devices of which those with a capital letter are the mixer's
    struct Fake {
        defaults: RefCell<[Option<String>; 2]>,
        there: RefCell<Vec<&'static str>>,
    }
    impl Fake {
        fn choose(&self, id: &str) {
            *self.defaults.borrow_mut() = [Some(id.into()), Some(id.into())];
        }
        fn is(&self) -> [String; 2] {
            self.defaults.borrow().clone().map(Option::unwrap_or_default)
        }
    }
    impl System for &Fake {
        fn ours(&self) -> Option<String> {
            self.there.borrow().contains(&"Ours").then(|| "Ours".into())
        }
        fn defaults(&self) -> Vec<Option<String>> {
            self.defaults.borrow().to_vec()
        }
        fn make_default(&self, role: usize, id: &str) -> bool {
            let there = self.there.borrow().contains(&id);
            if there {
                self.defaults.borrow_mut()[role] = Some(id.into());
            }
            there
        }
        fn is_own(&self, id: &str) -> bool {
            id.starts_with(char::is_uppercase)
        }
        fn any(&self) -> Option<String> {
            Some("speakers".into())
        }
    }

    #[test]
    fn the_system_stays_at_our_output_and_goes_back() {
        let fake = Fake { defaults: Default::default(), there: RefCell::new(vec!["speakers", "desk", "Other"]) };
        *fake.defaults.borrow_mut() = [Some("speakers".into()), Some("desk".into())];
        let mut keeping = Keeping::new(&fake, Some("speakers".into()));
        let mut now = Instant::now();
        let mut step = |keeping: &mut Keeping<&Fake>, ms: u64| {
            now += Duration::from_millis(ms);
            keeping.step(now)
        };
        // not before it's there
        assert_eq!(step(&mut keeping, 0), None);
        assert_eq!(fake.is(), ["speakers", "desk"]);
        fake.there.borrow_mut().push("Ours");
        assert_eq!(step(&mut keeping, 40), None);
        assert_eq!(fake.is(), ["Ours", "Ours"]);

        // headphones are connected
        fake.there.borrow_mut().push("phones");
        fake.choose("phones");
        assert_eq!(step(&mut keeping, 40), None, "it may still be on its way");
        assert_eq!(step(&mut keeping, 200).as_deref(), Some("phones"));
        assert_eq!(fake.is(), ["Ours", "Ours"]);
        assert_eq!(step(&mut keeping, 200), None);
        // another one of the mixer's is no place for a bus
        fake.choose("Other");
        assert_eq!(step(&mut keeping, 200), None);
        assert_eq!(fake.is(), ["Ours", "Ours"]);

        // they go, and then the mixer
        fake.there.borrow_mut().retain(|d| *d != "phones");
        assert!(!keeping.end() && keeping.end());
        assert_eq!(fake.is(), ["speakers", "speakers"], "there are no headphones to go back to");
        fake.choose("desk");
        assert!(keeping.end());
        assert_eq!(fake.is(), ["desk", "desk"], "somebody else's choice");
    }

    #[test]
    fn it_gives_up_when_another_program_insists() {
        let fake = Fake { defaults: Default::default(), there: RefCell::new(vec!["desk", "Ours"]) };
        let mut keeping = Keeping::new(&fake, None);
        let start = Instant::now();
        for n in 0..8 {
            fake.choose("desk");
            keeping.step(start + Duration::from_millis(200 * n));
            assert_eq!((keeping.lost, fake.is()[0] == "Ours"), (n >= 5, n < 5), "{n}");
        }
        keeping.step(start + Duration::from_secs(60));
        assert_eq!((keeping.lost, fake.is()[0].as_str()), (true, "desk"), "it stays lost");
        // until the user chooses it
        fake.choose("Ours");
        keeping.step(start + Duration::from_secs(61));
        assert!(!keeping.lost);
    }
}

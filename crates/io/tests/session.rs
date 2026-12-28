//! Sessions with devices that come and go. Everything played is silent.

use busmix_io::{Config, Session, SlotStatus};
use std::time::{Duration, Instant};

fn until(session: &Session, what: &str, ready: impl Fn(&Session) -> bool) {
    let started = Instant::now();
    while !ready(session) {
        assert!(started.elapsed() < Duration::from_secs(10), "{what}: {:#?}", session.status());
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn running(s: &SlotStatus) -> bool {
    s.problem.is_none() && s.frames > 0
}

#[test]
fn the_mixer_runs_without_any_output() {
    let text = "[[input]]\nsource = { tone = 440.0 }\nto = [\"A1\", \"B1\"]\ngain = -20.0";
    let session = Session::start(&Config::parse(text).unwrap()).unwrap();
    until(&session, "the tone arrives", |s| s.controls().buses[0].level.take_peaks()[0] > 0.009);
    let status = session.status();
    assert_eq!(status.master, None);
    assert!(status.buses.iter().all(|b| b.unused));
    let saved = session.config();
    assert_eq!((saved.inputs[0].gain.round(), &saved.inputs[0].to), (-20.0, &vec!["A1".into(), "B1".into()]));
    // a changed source replaces the old one
    session.set_input(0, None);
    until(&session, "the input ends", |s| s.status().inputs[0].unused);
    session.controls().buses[0].level.take_peaks();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(session.controls().buses[0].level.take_peaks(), [0.0; 2]);
}

#[test]
fn a_saved_setup_comes_back_the_same() {
    let text = "[[input]]\nstrip = 3\nsource = { tone = 440.0 }\nto = [\"B2\"]\ngain = -8.7\n\
                [[input]]\nstrip = 7\nsource = { app = \"no.such.app\" }\nmute = true";
    let config = Config::parse(text).unwrap();
    let session = Session::start(&config).unwrap();
    assert_eq!(session.config(), config);
    let again = Config::parse(&toml::to_string(&session.config()).unwrap()).unwrap();
    assert_eq!(again, config);
    until(&session, "names are known", |s| !s.status().inputs[2].name.is_empty());
    assert!(session.status().inputs[0].unused && session.status().inputs[6].name == "no.such.app");
}

#[test]
fn a_missing_device_is_reported_and_harms_nothing() {
    let text = "[[input]]\nsource = { tone = 440.0 }\nto = [\"A1\"]\n[[input]]\nsource = { device = \"nothing\" }\n\
                [[input]]\nsource = { app = \"no.such.app\" }\n[[output]]\nbus = \"A1\"\ndevice = \"nothing\"";
    let session = Session::start(&Config::parse(text).unwrap()).unwrap();
    until(&session, "problems are reported", |s| {
        let s = s.status();
        s.inputs[1].problem.is_some() && s.inputs[2].problem.is_some() && s.buses[0].problem.is_some()
    });
    until(&session, "the tone still runs", |s| running(&s.status().inputs[0]));
}

/// Needs an output device; plays only silence to it.
#[cfg(target_os = "macos")]
mod unplugging {
    use super::*;
    use busmix_io::platform;
    use objc2_core_audio::*;
    use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFString, CFType};
    use std::ptr::NonNull;

    /// A device that can be unplugged: an aggregate of the default output, which only this program sees.
    struct Fake(AudioObjectID);
    impl Fake {
        fn plug_in(uid: &str) -> Self {
            let real = platform::devices().unwrap().into_iter().find(|d| d.default_output).expect("no output device");
            let text = |s: &str| CFString::from_str(s);
            let dictionary = |items: &[(&std::ffi::CStr, &CFType)]| {
                let keys: Vec<_> = items.iter().map(|(k, _)| text(k.to_str().unwrap())).collect();
                let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
                let values: Vec<&CFType> = items.iter().map(|(_, v)| *v).collect();
                CFDictionary::from_slices(&keys, &values)
            };
            let (uid, real) = (text(uid), text(&real.id));
            let part = dictionary(&[(kAudioSubDeviceUIDKey, &real)]);
            let parts = CFArray::from_objects(&[&*part]);
            let all = dictionary(&[
                (kAudioAggregateDeviceUIDKey, &uid),
                (kAudioAggregateDeviceNameKey, &uid),
                (kAudioAggregateDeviceIsPrivateKey, CFBoolean::new(true)),
                (kAudioAggregateDeviceSubDeviceListKey, &parts),
            ]);
            let mut id = 0;
            let status = unsafe { AudioHardwareCreateAggregateDevice(all.as_opaque(), NonNull::from(&mut id)) };
            assert_eq!(status, 0);
            Self(id)
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            unsafe { AudioHardwareDestroyAggregateDevice(self.0) };
        }
    }

    #[test]
    #[ignore = "opens the Mac's default output (silently)"]
    fn outputs_reconnect_and_hand_over_the_clock() {
        let one = Fake::plug_in("busmix-test-1");
        let _two = Fake::plug_in("busmix-test-2");
        let text = "[[input]]\nsource = { tone = 440.0 }\nto = [\"A1\", \"A2\"]\n\
                    [[output]]\nbus = \"A1\"\ndevice = \"busmix-test-1\"\nmute = true\n\
                    [[output]]\nbus = \"A2\"\ndevice = \"busmix-test-2\"\nmute = true";
        let session = Session::start(&Config::parse(text).unwrap()).unwrap();
        let both = |s: &Session| running(&s.status().buses[0]) && running(&s.status().buses[1]);
        until(&session, "both outputs run", both);
        assert_eq!(session.status().master, Some(0));

        drop(one);
        until(&session, "A2 becomes the clock", |s| {
            let s = s.status();
            s.master == Some(1) && running(&s.buses[1]) && s.buses[0].problem.is_some()
        });
        // the input's audio keeps moving
        session.controls().inputs[0].level.take_peaks();
        std::thread::sleep(Duration::from_millis(300));
        assert!(session.controls().inputs[0].level.take_peaks()[0] > 0.09);

        let _one = Fake::plug_in("busmix-test-1");
        until(&session, "A1 returns", |s| both(s) && s.status().buses[0].opened == 2);
        assert_eq!(session.status().master, Some(1), "it doesn't interrupt A2 to take the clock back");
        let before = session.status();
        std::thread::sleep(Duration::from_secs(4));
        let after = session.status();
        for (b, a) in before.inputs.iter().chain(&before.buses).zip(after.inputs.iter().chain(&after.buses)) {
            assert_eq!(b.glitches, a.glitches, "{a:?}");
        }
    }
}

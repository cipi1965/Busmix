//! A small stand-in for a music program: plays numbers to a driver, and finds out when they come back.
//!
//!     daw <driver's file or name> [--size <samples>] [--seconds <n>] [--quiet] [--untold]
//!
//! It plays to the first two outputs and listens to the first two inputs. With `--quiet` it plays silence. With
//! `--untold` it doesn't say when its outputs are ready. When the driver asks for it, it starts again.

#[cfg(windows)]
fn main() -> Result<(), String> {
    windows_only::main()
}
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod windows_only {
    use busmix_asio::*;
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::*};
    use std::time::{Duration, Instant};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

    static RESET: AtomicBool = AtomicBool::new(false);
    static OVERLOADS: AtomicI32 = AtomicI32::new(0);
    static STATE: Mutex<Option<State>> = Mutex::new(None);

    struct State {
        driver: std::mem::ManuallyDrop<Driver>,
        channels: Vec<BufferInfo>,
        kinds: Vec<Sample>,
        size: usize,
        quiet: bool,
        tells: bool,
        position: u64,
        switches: u64,
        /// How far back what comes in was played, and how often that changed
        delay: Option<u64>,
        changes: u64,
        matched: u64,
        loudest: f32,
        slowest: Duration,
        last: Option<Instant>,
        longest_gap: Duration,
    }
    unsafe impl Send for State {}

    /// 2^20 different samples, which stay exact in floating point
    fn number(position: u64) -> f32 {
        (position % (1 << 20) + 1) as f32 / (1 << 21) as f32
    }

    unsafe extern "C" fn switch(half: i32, _: i32) {
        let started = Instant::now();
        let mut state = STATE.lock().unwrap();
        let Some(s) = &mut *state else { return };
        if let Some(last) = s.last.replace(started) {
            s.longest_gap = s.longest_gap.max(started - last);
        }
        let mut heard = vec![0.0; s.size];
        let mut first = true;
        for (info, kind) in s.channels.iter().zip(&s.kinds) {
            let at = { info.halves }[half as usize];
            if info.input != 0 {
                if std::mem::take(&mut first) {
                    unsafe { kind.read(at, heard.iter_mut().map(|to| |x| *to = x)) };
                }
            } else {
                let sound = info.channel < 2 && !s.quiet;
                let side = if info.channel == 0 { 1.0 } else { -1.0 };
                let from = s.position;
                let samples = (0..s.size as u64).map(|i| if sound { side * number(from + i) } else { 0.0 });
                unsafe { kind.write(at, samples) };
            }
        }
        for (i, x) in heard.iter().enumerate() {
            s.loudest = s.loudest.max(x.abs());
            let played = (*x as f64 * (1 << 21) as f64).round() as i64 - 1;
            if s.quiet || *x <= 0.0 || (number(played.max(0) as u64) - x).abs() > 1e-9 {
                continue;
            }
            s.matched += 1;
            let delay = (s.position + i as u64).wrapping_sub(played as u64) % (1 << 20);
            if s.delay.replace(delay).is_some_and(|before| before != delay) {
                s.changes += 1;
            }
        }
        s.position += s.size as u64;
        s.switches += 1;
        if s.tells {
            s.driver.output_ready();
        }
        s.slowest = s.slowest.max(started.elapsed());
    }
    unsafe extern "C" fn rate_changed(_: f64) {
        RESET.store(true, Release);
    }
    unsafe extern "C" fn ask(selector: i32, value: i32, _: *mut c_void, _: *mut f64) -> i32 {
        match selector {
            message::SELECTOR_SUPPORTED => {
                [message::ENGINE_VERSION, message::RESET_REQUEST, message::LATENCIES_CHANGED, message::OVERLOAD]
                    .contains(&value) as i32
            }
            message::ENGINE_VERSION => 2,
            message::RESET_REQUEST => {
                RESET.store(true, Release);
                1
            }
            message::LATENCIES_CHANGED => 1,
            message::OVERLOAD => {
                OVERLOADS.fetch_add(1, Relaxed);
                1
            }
            _ => 0,
        }
    }
    unsafe extern "C" fn switch_with_time(time: *mut Time, half: i32, direct: i32) -> *mut Time {
        unsafe { switch(half, direct) };
        time
    }
    static CALLBACKS: Callbacks = Callbacks { switch, rate_changed, message: ask, switch_with_time };

    fn text(name: [std::ffi::c_char; 32]) -> String {
        name.iter().take_while(|c| **c != 0).map(|c| *c as u8 as char).collect()
    }

    pub fn main() -> Result<(), String> {
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        let mut flag = |name: &str| args.iter().position(|a| a == name).map(|i| args.remove(i)).is_some();
        let (quiet, untold) = (flag("--quiet"), flag("--untold"));
        let mut value = |name: &str| {
            let i = args.iter().position(|a| a == name)?;
            args.remove(i);
            args.remove(i).parse::<u64>().ok()
        };
        let (size, seconds) = (value("--size"), value("--seconds").unwrap_or(5));
        let all = installed();
        let Some(which) = args.first() else {
            all.iter().for_each(|e| println!("{} ({})", e.name, e.file.as_deref().unwrap_or("no file")));
            return Ok(());
        };
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let ends = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < ends {
            let driver = match all.iter().find(|e| e.name == *which) {
                Some(entry) => Driver::new(entry.id)?,
                None => Driver::load(std::path::Path::new(which), BUSMIX)?,
            };
            if let Err(e) = unsafe { driver.init(std::ptr::null_mut()) } {
                println!("init: {e}");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            let [inputs, outputs] = driver.channels()?;
            let sizes = driver.sizes()?;
            let size = size.map_or(sizes.best, |s| sizes.nearest(s as i32));
            println!("{}: {inputs} in, {outputs} out, {} Hz, {sizes:?}, now {size}", driver.name(), driver.rate()?);
            let which = |input: bool, count| (0..count).map(move |c| (input, c));
            let mut channels = vec![];
            let mut kinds = vec![];
            for (input, channel) in which(true, inputs).chain(which(false, outputs)) {
                let info = driver.channel(input, channel)?;
                println!("  {} {}: {}", if input { "in " } else { "out" }, channel + 1, text(info.name));
                kinds.push(Sample::of(info.kind).ok_or("unknown samples")?);
                let halves = [std::ptr::null_mut(); 2];
                channels.push(BufferInfo { input: input as i32, channel: channel as i32, halves });
            }
            unsafe { driver.create_buffers(&mut channels, size, &CALLBACKS)? };
            let tells = !untold && driver.output_ready();
            println!("latencies {:?}, says when it's ready: {tells}", driver.latencies()?);
            *STATE.lock().unwrap() = Some(State {
                driver: unsafe { driver.alias() },
                channels,
                kinds,
                size: size as usize,
                quiet,
                tells,
                position: 0,
                switches: 0,
                delay: None,
                changes: 0,
                matched: 0,
                loudest: 0.0,
                slowest: Duration::ZERO,
                last: None,
                longest_gap: Duration::ZERO,
            });
            RESET.store(false, Release);
            let started = Instant::now();
            driver.start()?;
            while Instant::now() < ends && !RESET.load(Acquire) {
                let mut message = MSG::default();
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&message) };
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            driver.stop();
            let time = started.elapsed().as_secs_f64();
            if let Some(s) = STATE.lock().unwrap().take() {
                println!(
                    "{time:.1} s, {} switches ({:.1} samples a second), longest gap {:.1} ms, slowest {:.2} ms, {} overloads",
                    s.switches,
                    s.position as f64 / time,
                    s.longest_gap.as_secs_f64() * 1e3,
                    s.slowest.as_secs_f64() * 1e3,
                    OVERLOADS.load(Relaxed)
                );
                println!(
                    "  back after {:?} samples, {} came back, {} jumps, loudest {:.3}",
                    s.delay, s.matched, s.changes, s.loudest
                );
            }
            driver.dispose_buffers();
            if RESET.load(Acquire) {
                println!("the driver wants to start again");
            }
        }
        Ok(())
    }
}

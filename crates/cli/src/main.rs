use busmix_io::engine::{CHANNELS, Level};
use busmix_io::files::Only;
use busmix_io::{Config, Result, Session, SlotStatus, platform};
use busmix_remote::{Remote, Settings};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

mod tone;

const HELP: &str = "\
busmix devices                    audio devices
busmix apps                       applications that can be recorded
busmix run <file> [options]       run a mixer; Ctrl-C ends it, and its virtual devices stay
    --seconds <n>                 end after n seconds
    --plain                       a line for each second instead of live meters
    --remote                      let controllers connect, as remote.toml in Busmix's folder says

For testing, a tone and a check that it arrives without gaps:
busmix play <device> [--hz 997] [--apart 0] [--db -20] [--wait 0] [--seconds <n>]
busmix listen <device> [--hz 997] [--apart 0] [--db -20] [--settle 3] [--seconds 10]
busmix listen --app <application> ...
A device is `default`, a name or an ID. See examples/ for configuration files.";

static STOP: AtomicBool = AtomicBool::new(false);

/// Waits; false once it's time to end.
fn wait(time: Duration, end: Option<Instant>) -> bool {
    let until = Instant::now() + time;
    while Instant::now() < until {
        if STOP.load(Relaxed) || end.is_some_and(|e| Instant::now() >= e) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        let found = self.0.iter().position(|a| a == name);
        found.map(|i| self.0.remove(i)).is_some()
    }
    fn text(&mut self, name: &str) -> Result<Option<String>> {
        let Some(i) = self.0.iter().position(|a| a == name) else {
            return Ok(None);
        };
        self.0.remove(i);
        if i < self.0.len() { Ok(Some(self.0.remove(i))) } else { Err(format!("{name} needs a value")) }
    }
    fn number(&mut self, name: &str) -> Result<Option<f64>> {
        let Some(text) = self.text(name)? else {
            return Ok(None);
        };
        text.parse().map(Some).map_err(|_| format!("{name} needs a number, not {text:?}"))
    }
    fn next(&mut self, what: &str) -> Result<String> {
        if self.0.is_empty() { Err(format!("missing {what}")) } else { Ok(self.0.remove(0)) }
    }
    fn done(self) -> Result<()> {
        self.0.first().map_or(Ok(()), |a| Err(format!("unexpected {a:?}")))
    }
}

fn main() {
    if let Err(e) = command() {
        eprintln!("busmix: {e}");
        std::process::exit(1);
    }
}

fn command() -> Result<()> {
    let mut args = Args(std::env::args().skip(1).collect());
    let _ = ctrlc::set_handler(|| STOP.store(true, Relaxed));
    match args.next("command").unwrap_or_default().as_str() {
        "devices" => {
            args.done()?;
            // it takes a moment to find out what ASIO devices have
            platform::try_devices();
            while platform::devices()?.iter().any(|d| d.is_tried()) {
                std::thread::sleep(Duration::from_millis(100));
            }
            for d in platform::devices()? {
                let mut notes = vec![];
                if let Some(problem) = &d.problem {
                    println!("{}\n    {problem}\n    ID: {}", d.name, d.id);
                    continue;
                }
                if d.inputs > 0 {
                    notes.push(format!("{} in", d.inputs));
                }
                if d.outputs > 0 {
                    notes.push(format!("{} out", d.outputs));
                }
                notes.push(format!("{} Hz", d.rate));
                if d.own {
                    notes.push("one of Busmix's own".into());
                }
                if d.default_input {
                    notes.push("default input".into());
                }
                if d.default_output {
                    notes.push("default output".into());
                }
                #[cfg(windows)]
                if !d.is_asio()
                    && let Ok((db, [least, most, _], muted)) = platform::volume(&d.id)
                {
                    let muted = if muted { ", muted" } else { "" };
                    notes.push(format!("volume {db:.1} dB of {least:.0} to {most:.0}{muted}"));
                }
                println!("{}\n    {}\n    ID: {}", d.name, notes.join(", "), d.id);
            }
        }
        "apps" => {
            args.done()?;
            for a in platform::apps()? {
                println!("{}  {}{}", a.id, a.name, if a.playing { "    (playing)" } else { "" });
            }
        }
        "run" => {
            let (seconds, plain, remote) = (args.number("--seconds")?, args.flag("--plain"), args.flag("--remote"));
            let file = args.next("configuration file")?;
            args.done()?;
            let text = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
            let config = Config::parse(&text).map_err(|e| format!("{file}: {e}"))?;
            run(&config, busmix_io::files::only_one()?, seconds, plain, remote)?;
        }
        "play" => {
            let tones = tones(&mut args)?;
            let (delay, seconds) = (args.number("--wait")?.unwrap_or(0.0), args.number("--seconds")?);
            let device = args.next("device")?;
            args.done()?;
            tone::play(&device, tones, delay, seconds)?;
        }
        "listen" => {
            let tones = tones(&mut args)?;
            let settle = args.number("--settle")?.unwrap_or(3.0);
            let seconds = args.number("--seconds")?.unwrap_or(10.0);
            let app = args.text("--app")?;
            #[cfg(windows)]
            platform::raw(args.flag("--raw"));
            let device = if app.is_none() { args.next("device")? } else { String::new() };
            args.done()?;
            tone::listen(&device, app.as_deref(), tones, settle, seconds)?;
        }
        _ => println!("{HELP}"),
    }
    Ok(())
}

fn db(peak: f32) -> f32 {
    (20.0 * peak.log10()).max(-99.0)
}

fn tones(args: &mut Args) -> Result<tone::Tones> {
    Ok(tone::Tones {
        hz: args.number("--hz")?.unwrap_or(997.0),
        apart: args.number("--apart")?.unwrap_or(0.0),
        db: args.number("--db")?.unwrap_or(-20.0),
    })
}

fn meter(peaks: &[f32]) -> String {
    const WIDTH: f32 = 24.0;
    let peak = db(peaks.iter().fold(0.0, |a, b| a.max(*b)));
    let full = ((peak - Level::MIN_DB) / -Level::MIN_DB * WIDTH).clamp(0.0, WIDTH) as usize;
    format!("{:<24} {peak:>5.1} dB", "█".repeat(full))
}

fn describe(s: &SlotStatus, master: bool) -> String {
    if let Some(problem) = &s.problem {
        return format!("{} - {problem}", s.name);
    }
    // music programs have no device
    if s.rate == 0 {
        return s.name.clone();
    }
    let mut text = format!("{}, {} Hz", s.name, s.rate);
    if s.block > 0 {
        text += &format!(", {} samples", s.block);
    }
    if master {
        text += ", the clock";
    } else {
        text += &format!(", {:.0} ms, {:+.0} ppm", s.delay_ms, s.drift_ppm);
    }
    if s.glitches > 0 {
        text += &format!(", {} glitches", s.glitches);
    }
    if s.opened > 1 {
        text += &format!(", opened {} times", s.opened);
    }
    if s.silent {
        text += ", only silence so far (is recording allowed?)";
    }
    text
}

/// Those of the window, but on. The first time there are none, and the file is made.
fn remote_settings() -> Result<Settings> {
    let file = Settings::file()?;
    let settings = Settings::load(&file)?;
    if !file.exists() {
        settings.save(&file)?;
    }
    let from = if settings.network { "all computers, with the password" } else { "this computer only" };
    println!("Remote control: port {}, from {from} ({})", settings.port, file.display());
    Ok(Settings { on: true, ..settings })
}

fn run(config: &Config, only: Only, seconds: Option<f64>, plain: bool, remote: bool) -> Result<()> {
    let settings = remote.then(remote_settings).transpose()?;
    let session = Arc::new(Session::start(config, Some(only))?);
    session.start_midi();
    // it ends before the session
    let _remote = settings.map(|s| Remote::start(session.clone(), s));
    let end = seconds.map(|s| Instant::now() + Duration::from_secs_f64(s));
    let started = Instant::now();
    let mut lines = 0;
    let every = Duration::from_millis(if plain { 1000 } else { 50 });
    while wait(every, end) {
        let (layout, status, controls) = (session.layout(), session.status(), session.controls());
        let mut text = String::new();
        let mut line = |name: &str, peaks: [f32; CHANNELS], about: &str| {
            text += &format!("{name:<20.20} {}  {about}\n", meter(&peaks))
        };
        for i in &layout.inputs {
            line(&i.name, controls.inputs[i.index].level.take_peaks(), "");
            for s in &i.sources {
                line("  +", controls.sources[s.index].take_peaks(), &describe(&status.sources[s.index], false));
            }
        }
        for b in &layout.buses {
            let slot = &status.buses[b.index];
            let about = if slot.unused { String::new() } else { describe(slot, status.master == Some(b.index)) };
            line(&format!("> {}", b.name), controls.buses[b.index].level.take_peaks(), &about);
        }
        let (programs, late) = status.daws;
        if programs > 0 {
            text += &format!("{programs} in DAWs, late {late} times\n");
        }
        if plain {
            println!("{:.0} s\n{text}", started.elapsed().as_secs_f32());
        } else {
            // redraw over the last one
            let up = if lines > 0 { format!("\x1b[{lines}A") } else { String::new() };
            print!("{up}{}", text.lines().map(|l| format!("\x1b[2K{l}\n")).collect::<String>());
            let _ = std::io::Write::flush(&mut std::io::stdout());
            lines = text.lines().count();
        }
    }
    session.stop_midi();
    Ok(())
}

use busmix_io::{Config, Goes, Input, Session};
use busmix_remote::{Remote, Settings};
use serde_json::{Value, json};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const SETUP: &str = r#"
    [[input]]
    id = "voice"
    name = "Voice"
    to = ["main"]
    levels = { call = -12.0 }
    source = [{ from = { tone = 440.0 } }, { from = { app = "no-such-app" }, gain = -20.0 }]
    plugin = [
        { kind = "vst3", id = "none", name = "None" }, { kind = "vst3", id = "none", name = "None", on = false }
    ]
    [[input]]
    id = "music"
    name = "Music"
    source = [{ from = { tone = 880.0 } }]
    [[bus]]
    id = "main"
    name = "Main"
    [[bus]]
    id = "call"
    name = "Call"
"#;

fn session() -> Arc<Session> {
    static HOME: std::sync::Once = std::sync::Once::new();
    HOME.call_once(|| {
        let home = std::env::temp_dir().join(format!("busmix-remote-{}", std::process::id()));
        // the other tests wait here
        unsafe { std::env::set_var("BUSMIX_HOME", home) }
    });
    Arc::new(Session::start(&Config::parse(SETUP).unwrap(), None).unwrap())
}
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}
fn settings() -> Settings {
    Settings { on: true, port: free_port(), ..Settings::default() }
}
fn until(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < Duration::from_secs(8), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn start() -> (Arc<Session>, Remote) {
    let session = session();
    let remote = Remote::start(session.clone(), settings());
    until("open", || remote.status().open);
    (session, remote)
}

struct Controller {
    socket: WebSocket<TcpStream>,
    state: Value,
    meters: Option<Value>,
}

impl Controller {
    fn connect(remote: &Remote, name: &str) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", remote.settings().port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let socket = tungstenite::client("ws://127.0.0.1/", stream).unwrap().0;
        let mut new = Self { socket, state: Value::Null, meters: None };
        let hello = new.next();
        assert_eq!(
            (&hello["type"], &hello["protocol"], &hello["challenge"]),
            (&json!("hello"), &json!(1), &Value::Null)
        );
        new.say(json!({ "type": "login", "name": name }));
        assert_eq!(new.next()["type"], "state");
        new
    }
    fn say(&mut self, message: Value) {
        self.socket.send(Message::text(message.to_string())).unwrap();
    }
    /// Keeps the state up to date, as a controller has to.
    fn next(&mut self) -> Value {
        let text = loop {
            if let Message::Text(text) = self.socket.read().unwrap() {
                break text;
            }
        };
        let message: Value = serde_json::from_str(text.as_str()).unwrap();
        match message["type"].as_str().unwrap() {
            "state" => self.state = message.clone(),
            "changed" => {
                for kind in ["inputs", "buses"] {
                    for strip in message[kind].as_array().unwrap() {
                        let old = self.state[kind].as_array_mut().unwrap().iter_mut().find(|s| s["id"] == strip["id"]);
                        *old.unwrap() = strip.clone();
                    }
                }
            }
            "meters" => self.meters = Some(message.clone()),
            _ => {}
        }
        message
    }
    /// The answer to a command: none if it worked
    fn set(&mut self, mut what: Value) -> Option<String> {
        what["type"] = json!("set");
        self.ask(what)
    }
    fn ask(&mut self, mut what: Value) -> Option<String> {
        what["id"] = json!("a1");
        self.say(what);
        loop {
            let answer = self.next();
            if answer["id"] == "a1" {
                return (answer["type"] == "error").then(|| answer["message"].as_str().unwrap().into());
            }
        }
    }
    fn until(&mut self, what: &str, is: impl Fn(&Value) -> bool) {
        let start = Instant::now();
        while !is(&self.state) {
            assert!(start.elapsed() < Duration::from_secs(8), "{what}: {:#}", self.state);
            self.next();
        }
    }
}

#[test]
fn every_command_works_and_others_hear_of_it() {
    let (session, remote) = start();
    let (mut a, mut b) = (Controller::connect(&remote, "A"), Controller::connect(&remote, " B\n"));
    until("both are there", || remote.status().clients.len() == 2);
    let names: Vec<_> = remote.status().clients.into_iter().map(|c| c.name).collect();
    assert!(names.contains(&"A".into()) && names.contains(&"B".into()));

    let voice = &a.state["inputs"][0];
    assert_eq!(voice["name"], "Voice");
    assert_eq!(
        voice["sends"],
        json!({ "virtual1": { "on": true, "level": 0.0 }, "virtual2": { "on": false, "level": -12.0 } })
    );
    assert_eq!(voice["sources"][1]["id"], "app:no-such-app");
    assert_eq!((&voice["plugins"][0]["id"], &voice["plugins"][1]["id"]), (&json!("none"), &json!("none#2")));
    assert_eq!(a.state["buses"][0]["sends"], json!({ "virtual2": { "on": false, "level": 0.0 } }));
    assert_eq!(a.state["buses"][0]["physical"], false);

    // (what to set, where to see it, what it is then)
    let steps = [
        (json!({ "input": "input1", "level": -10.0 }), "/inputs/0/level", json!(-10.0)),
        (json!({ "input": "input1", "by": 2.5 }), "/inputs/0/level", json!(-7.5)),
        (json!({ "input": "input1", "level": 99 }), "/inputs/0/level", json!(12.0)),
        (json!({ "input": "input1", "by": -500 }), "/inputs/0/level", json!(-60.0)),
        (json!({ "input": "input1", "mute": true }), "/inputs/0/mute", json!(true)),
        (json!({ "input": "input1", "mute": "toggle" }), "/inputs/0/mute", json!(false)),
        (json!({ "input": "input2", "solo": "toggle" }), "/inputs/1/solo", json!(true)),
        (
            json!({ "input": "input1", "source": "app:no-such-app", "level": -3 }),
            "/inputs/0/sources/1/level",
            json!(-3.0),
        ),
        (json!({ "input": "input1", "source": "tone:440", "mute": true }), "/inputs/0/sources/0/mute", json!(true)),
        (
            json!({ "input": "input1", "send": "virtual2", "on": true }),
            "/inputs/0/sends/virtual2",
            json!({ "on": true, "level": -12.0 }),
        ),
        (json!({ "input": "input1", "send": "virtual1", "level": 6 }), "/inputs/0/sends/virtual1/level", json!(0.0)),
        (
            json!({ "input": "input1", "send": "virtual1", "level": -6, "on": false }),
            "/inputs/0/sends/virtual1",
            json!({ "on": false, "level": -6.0 }),
        ),
        (json!({ "input": "input1", "effect": "gate", "on": true }), "/inputs/0/effects/gate", json!(true)),
        (json!({ "input": "input1", "effect": "noise", "on": true }), "/inputs/0/effects/noise", json!(true)),
        (json!({ "bus": "virtual1", "effect": "noise", "on": true }), "/buses/0/bus_effects/noise", json!(true)),
        (json!({ "input": "input1", "effect": "ducking", "on": true }), "/inputs/0/effects/ducking", json!(true)),
        (json!({ "bus": "virtual1", "effect": "ducking", "on": true }), "/buses/0/bus_effects/ducking", json!(true)),
        (
            json!({ "input": "input1", "effect": "equalizer", "on": "toggle" }),
            "/inputs/0/effects/equalizer",
            json!(true),
        ),
        (json!({ "input": "input1", "effect": "compressor", "on": true }), "/inputs/0/effects/compressor", json!(true)),
        (
            json!({ "bus": "virtual1", "effect": "equalizer", "on": true }),
            "/buses/0/bus_effects/equalizer",
            json!(true),
        ),
        (
            json!({ "bus": "virtual1", "effect": "limiter", "on": "toggle" }),
            "/buses/0/bus_effects/limiter",
            json!(true),
        ),
        (json!({ "input": "input1", "plugin": "none", "on": false }), "/inputs/0/plugins/0/on", json!(false)),
        (json!({ "input": "input1", "plugin": "none#2", "on": "toggle" }), "/inputs/0/plugins/1/on", json!(true)),
        (json!({ "bus": "virtual1", "level": -20.04 }), "/buses/0/level", json!(-20.0)),
        (json!({ "bus": "virtual1", "mute": true }), "/buses/0/mute", json!(true)),
        (json!({ "bus": "virtual1", "send": "virtual2", "on": true }), "/buses/0/sends/virtual2/on", json!(true)),
    ];
    for (what, at, value) in steps {
        assert_eq!(a.set(what.clone()), None, "{what}");
        let near = |v: Option<&Value>| match (v.and_then(Value::as_f64), value.as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() < 0.01,
            _ => v == Some(&value),
        };
        for controller in [&mut a, &mut b] {
            controller.until(&format!("{what}"), |s| near(s.pointer(at)));
        }
    }
    assert_eq!(session.config().inputs[0].to, ["call"]);

    // controllers know inputs by these, so a bus must have neither
    b.until("buses are told from inputs", |s| {
        s["buses"][0].get("effects").is_none() && s["buses"][0].get("sources").is_none()
    });

    // what the window does arrives too
    session.controls().inputs[1].level.set_db(-33.0);
    b.until("from elsewhere", |s| s["inputs"][1]["level"] == -33.0);
    assert_eq!(b.state["most"], 12.0);
    session.set_faders(busmix_io::Faders { most: 24.0 }).unwrap();
    b.until("how far up faders go", |s| s["most"] == 24.0);
    assert_eq!(b.set(json!({ "input": "input1", "level": 99 })), None);
    assert_eq!(b.set(json!({ "input": "input1", "source": "tone:440", "level": 99 })), None);
    b.until("that far", |s| s["inputs"][0]["level"] == 24.0 && s["inputs"][0]["sources"][0]["level"] == 12.0);
    session.rename_input(session.layout().inputs[1].index, "Songs").unwrap();
    b.until("a name", |s| s["inputs"][1]["name"] == "Songs");
    session.remove_input(session.layout().inputs[1].index);
    b.until("one less", |s| s["inputs"].as_array().unwrap().len() == 1);
}

#[test]
fn mistakes_change_nothing_and_are_explained() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    let before = session.config();
    let wrong = [
        (json!({ "input": "nobody", "mute": true }), "no input with the ID nobody"),
        (json!({ "bus": "input1", "mute": true }), "no bus"),
        (json!({ "mute": true }), "which input or bus"),
        (json!({ "input": "input1", "bus": "virtual1", "mute": true }), "which input or bus"),
        (json!({ "input": "input1" }), "what to set"),
        (json!({ "input": "input1", "volume": 3 }), "volume"),
        (json!({ "input": "input1", "mute": "yes" }), ""),
        (json!({ "input": "input1", "level": "loud" }), ""),
        (json!({ "input": "input1", "level": 1e300, "mute": true }), "too large"),
        (json!({ "input": "input1", "level": 1, "by": 1 }), "either"),
        (json!({ "input": "input1", "fade": 1 }), "needs a level"),
        (json!({ "input": "input1", "level": 0, "fade": -1 }), "0 to 3600"),
        (json!({ "input": "input1", "on": true, "level": -5 }), "no on"),
        (json!({ "bus": "virtual1", "solo": true, "mute": true }), "no solo"),
        (json!({ "bus": "virtual1", "effect": "gate", "on": true }), "only inputs"),
        (json!({ "input": "input1", "effect": "limiter", "on": true }), "only buses"),
        (json!({ "bus": "virtual1", "send": "virtual1", "on": true }), "itself"),
        (json!({ "input": "input1", "send": "virtual2", "plugin": "none", "on": true }), "only one of"),
        (json!({ "input": "input1", "plugin": "none#3", "on": true }), "no plugin"),
        (json!({ "input": "input1", "source": "output", "mute": true }), "no source"),
        (json!({ "input": "input1", "effect": "gate", "level": 1 }), "no level"),
        (json!({ "bus": "virtual1", "record": true }), "no recorder"),
    ];
    for (what, why) in wrong {
        let answer = c.set(what.clone()).unwrap_or_else(|| panic!("{what} worked"));
        assert!(answer.contains(why), "{what}: {answer}");
    }
    assert_eq!(session.config(), before);
    // not in a circle
    assert_eq!(c.set(json!({ "bus": "virtual1", "send": "virtual2", "on": true })), None);
    assert!(
        c.set(json!({ "bus": "virtual2", "send": "virtual1", "on": true, "level": -9 }))
            .unwrap()
            .contains("comes back")
    );
    assert_eq!(session.controls().buses[1].routes.db(0), 0.0);
    // messages that aren't any
    assert!(c.ask(json!({ "type": "dance" })).unwrap().contains("dance"));
    assert!(c.ask(json!({ "type": "meters" })).unwrap().contains("true or false"));
    for text in ["{", "[]", "7", "{}"] {
        c.socket.send(Message::text(text)).unwrap();
        while c.next()["type"] != "error" {}
    }
    c.socket.send(Message::binary(vec![0u8; 9])).unwrap();
    while c.next()["type"] != "error" {}
    assert_eq!(c.set(json!({ "input": "input1", "mute": true })), None, "it still listens");
    // one that's far too long ends it, but not the others
    let mut other = Controller::connect(&remote, "");
    let _ = c.socket.send(Message::text("x".repeat(200_000)));
    until("it's gone", || remote.status().clients.len() == 1);
    assert_eq!(other.set(json!({ "input": "input1", "mute": false })), None);
}

#[test]
fn levels_fade_until_something_else_moves_them() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    let strip = &session.controls().inputs[0];
    let begun = Instant::now();
    assert_eq!(c.set(json!({ "input": "input1", "level": -40, "fade": 0.6 })), None);
    assert_eq!(c.set(json!({ "input": "input1", "send": "virtual1", "level": -30, "fade": 0.6 })), None);
    until("half way", || strip.level.db() < -20.0);
    assert!((0.25..0.6).contains(&begun.elapsed().as_secs_f32()), "{:?}", begun.elapsed());
    until("there", || (strip.level.db() + 40.0).abs() < 0.01 && (strip.routes.db(0) + 30.0).abs() < 0.01);
    assert!(begun.elapsed().as_secs_f32() > 0.55);
    // steps add up while it moves
    (0..3).for_each(|_| assert_eq!(c.set(json!({ "input": "input1", "by": 10, "fade": 0.3 })), None));
    until("all three", || (strip.level.db() + 10.0).abs() < 0.01);
    // the window takes over
    assert_eq!(c.set(json!({ "input": "input1", "level": -50, "fade": 0.5 })), None);
    until("on its way", || strip.level.db() < -15.0);
    strip.level.set_db(3.0);
    std::thread::sleep(Duration::from_millis(600));
    assert!((strip.level.db() - 3.0).abs() < 0.01);
    // and a removed strip's place isn't faded for the next one
    assert_eq!(c.set(json!({ "input": "input2", "level": -50, "fade": 0.5 })), None);
    session.remove_input(1);
    let new = session.add_input(&busmix_io::Input::new("new".into(), "New".into())).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!((new, session.controls().inputs[1].level.db()), (1, 0.0));
}

/// How many seconds as many pauses take as there should be in one, if a late one doesn't delay the others
fn paced(rate: u32) -> f32 {
    let (start, period) = (Instant::now(), Duration::from_secs(1) / rate);
    let mut next = start;
    for _ in 0..rate {
        next = (next + period).max(Instant::now());
        std::thread::sleep(next - Instant::now());
    }
    start.elapsed().as_secs_f32()
}

#[test]
fn meters_come_when_asked_for() {
    let (session, remote) = start();
    let (mut a, mut b) = (Controller::connect(&remote, ""), Controller::connect(&remote, ""));
    assert_eq!(a.ask(json!({ "type": "meters", "on": true })), None);
    let start = Instant::now();
    for _ in 0..10 {
        while a.next()["type"] != "meters" {}
    }
    assert!((0.7..2.5).contains(&start.elapsed().as_secs_f32()), "{:?}", start.elapsed());
    // another rate takes effect for those that are connected
    for rate in [50, 25, 5] {
        remote.set(Settings { meters: rate, ..remote.settings() });
        // those of the rate before that are still on their way come without any pause between
        for _ in 0..200 {
            let start = Instant::now();
            while a.next()["type"] != "meters" {}
            if start.elapsed() > Duration::from_secs(1) / rate / 2 {
                break;
            }
        }
        // a busy computer wakes programs late: it's compared with what such pauses take here at the same time
        let mut tried = Vec::new();
        while !tried.last().is_some_and(|(took, pauses)| (0.8..1.3 * pauses).contains(took)) {
            assert!(tried.len() < 5, "{rate} per second, and the pauses alone: {tried:?}");
            let pauses = std::thread::spawn(move || paced(rate));
            let start = Instant::now();
            for _ in 0..rate {
                while a.next()["type"] != "meters" {}
            }
            tried.push((start.elapsed().as_secs_f32(), pauses.join().unwrap()));
        }
    }
    let peak = a.meters.as_ref().unwrap()["inputs"]["input1"][0].as_f64().unwrap();
    assert!((-21.0..-19.0).contains(&peak), "{peak}");
    // the window still has its own
    assert!(session.controls().inputs[0].level.take_peaks()[0] > 0.09);
    assert_eq!(a.ask(json!({ "type": "meters", "on": false })), None);
    std::thread::sleep(Duration::from_millis(300));
    a.meters = None;
    assert_eq!(a.set(json!({ "input": "input1", "mute": true })), None);
    assert_eq!(b.set(json!({ "input": "input1", "mute": false })), None);
    assert!(a.meters.is_none() && b.meters.is_none());
}

#[test]
fn pages_are_refused_and_settings_change_while_it_runs() {
    let session = session();
    let remote = Remote::start(session.clone(), Settings { on: false, ..settings() });
    std::thread::sleep(Duration::from_millis(200));
    let port = remote.settings().port;
    assert!(!remote.status().open && TcpStream::connect(("127.0.0.1", port)).is_err());
    remote.set(Settings { on: true, ..remote.settings() });
    until("open", || remote.status().open);
    let mut request = format!("ws://127.0.0.1:{port}/").into_client_request().unwrap();
    request.headers_mut().insert("origin", "null".parse().unwrap());
    let refused = tungstenite::connect(request).unwrap_err();
    assert!(matches!(refused, tungstenite::Error::Http(r) if r.status() == 403));

    // another port: everyone has to come again
    let mut c = Controller::connect(&remote, "");
    until("it's there", || remote.status().clients.len() == 1);
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    remote.set(Settings { port: taken.local_addr().unwrap().port(), ..remote.settings() });
    let start = Instant::now();
    while c.socket.read().is_ok() {}
    assert!(start.elapsed() < Duration::from_secs(1));
    until("it says why", || remote.status().problem.is_some_and(|p| p.contains("Another program")));
    assert!(remote.status().clients.is_empty());
    drop(taken);
    until("once it's free", || remote.status().open);
    assert_eq!(remote.status().problem, None);
    let mut c = Controller::connect(&remote, "");

    // ending it lets go of the session at once, whoever is connected or half way there
    let _silent = TcpStream::connect(("127.0.0.1", remote.settings().port)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let start = Instant::now();
    drop(remote);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    assert_eq!(Arc::strong_count(&session), 1);
    while c.socket.read().is_ok() {}
}

#[test]
fn one_that_doesnt_listen_is_dropped() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    let mut fine = Controller::connect(&remote, "");
    // it asks, but never reads the answers
    let stream = c.socket.get_ref().try_clone().unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
    let begun = Instant::now();
    while remote.status().clients.len() == 2 {
        assert!(begun.elapsed() < Duration::from_secs(20));
        for _ in 0..100 {
            if c.socket.send(Message::text(json!({ "type": "x".repeat(9000), "id": 1 }).to_string())).is_err() {
                break;
            }
        }
        // meanwhile the others and the sound go on
        assert_eq!(fine.set(json!({ "bus": "virtual1", "mute": "toggle" })), None);
    }
    session.controls().inputs[0].level.take_peaks();
    until("sound", || session.controls().inputs[0].level.take_peaks()[0] > 0.09);
    assert!(!session.controls().inputs[0].level.mute.load(Relaxed));
}

#[test]
fn settings_are_kept_for_this_user_only() {
    let folder = std::env::temp_dir().join(format!("busmix-remote-settings-{}", std::process::id()));
    let file = Settings::beside(&folder.join("setup.toml"));
    assert!(!Settings::load(&file).unwrap().on);
    let settings = Settings { on: true, network: true, port: 9000, password: "correct horse".into(), meters: 25 };
    settings.save(&file).unwrap();
    assert_eq!(Settings::load(&file).unwrap(), settings);
    assert!(Settings { password: "x".into(), ..settings.clone() }.save(&file).is_err());
    assert!(Settings { meters: 0, ..settings }.save(&file).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    std::fs::write(&file, "port = 9000\npassword = \"correct horse\"\ncolour = 3").unwrap();
    assert!(Settings::load(&file).unwrap_err().contains("colour"));
    // from before there was a choice
    std::fs::write(&file, "port = 9000\npassword = \"correct horse\"").unwrap();
    assert_eq!(Settings::load(&file).unwrap().meters, 10);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn strips_keep_their_ids() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    let ids = |state: &Value, of: &str| -> Vec<String> {
        state[of].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().into()).collect()
    };
    assert_eq!(ids(&c.state, "inputs"), ["input1", "input2"]);
    assert_eq!(ids(&c.state, "buses"), ["virtual1", "virtual2"]);
    // the others don't move up, and the next one gets the free number
    session.remove_input(0);
    c.until("one is left", |s| ids(s, "inputs") == ["input2"]);
    session.add_input(&Input::new("new".into(), "Guitar".into())).unwrap();
    c.until("it's there", |s| ids(s, "inputs") == ["input2", "input1"]);
    let bus = session.layout().buses[0].index;
    session.set_goes(bus, Goes::Device("no-such-device".into()));
    c.until("each kind has its own", |s| ids(s, "buses") == ["physical1", "virtual2"]);
    let numbers: Vec<_> = session.config().inputs.iter().map(|i| (i.id.clone(), i.number)).collect();
    assert_eq!(numbers, [("music".to_owned(), 2), ("new".to_owned(), 1)]);
}

#[test]
fn speakers_of_surround_have_levels() {
    use busmix_io::{Strip, engine::Mix};
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "surround");
    let layout = session.layout();
    let (input, bus) = (Strip::Input(layout.inputs[0].index), layout.buses[0].index);
    session.set_channels(Strip::Bus(bus), 6).unwrap();
    session.set_mix(input, bus, Mix::Surround).unwrap();
    let id = c.state["buses"][0]["id"].as_str().unwrap().to_owned();
    let at = format!("/inputs/0/sends/{id}");
    let is = |crossings: Value| {
        let at = at.clone();
        move |s: &Value| {
            let send = s.pointer(&at).unwrap();
            send["conversion"]["to"] == "surround" && send["crossings"] == crossings
        }
    };
    let usual = json!([[1, 1, 0.0], [2, 2, 0.0], [3, 3, 0.0], [5, 5, 0.0], [6, 6, 0.0]]);
    c.until("five speakers", is(usual));
    let cross =
        |i: usize, j: usize| json!({ "input": "input1", "send": id, "crossing": [i, j], "on": true, "level": -3 });
    assert_eq!(c.set(cross(4, 4)), None);
    c.until("the bass too", is(json!([[1, 1, 0.0], [2, 2, 0.0], [3, 3, 0.0], [4, 4, -3.0], [5, 5, 0.0], [6, 6, 0.0]])));
    for (i, j) in [(1, 2), (7, 7), (0, 0)] {
        assert!(c.set(cross(i, j)).unwrap().contains("from 1, 1 to 6, 6"));
    }
}

#[test]
fn crossings_of_wide_strips_can_be_set() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "matrix");
    assert_eq!((&c.state["inputs"][0]["channels"], &c.state["buses"][0]["channels"]), (&json!(2), &json!(2)));
    let input = session.layout().inputs[0].index;
    session.set_channels(busmix_io::Strip::Input(input), 4).unwrap();
    let at = "/inputs/0/sends/virtual1/crossings";
    let is = |list: Value| move |s: &Value| s.pointer(at) == Some(&list);
    // all of it, folded into two
    c.until("four", is(json!([[1, 1, 0.0], [2, 2, 0.0], [3, 1, 0.0], [4, 2, 0.0]])));
    assert_eq!(c.state["inputs"][0]["channels"], 4);
    let cross = |i: usize, j: usize, more: Value| {
        let mut set = json!({ "input": "input1", "send": "virtual1", "crossing": [i, j] });
        set.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        set
    };
    assert_eq!(c.set(cross(3, 1, json!({ "on": "toggle" }))), None);
    assert_eq!(c.set(cross(4, 1, json!({ "level": -6, "on": true }))), None);
    c.until("others", is(json!([[1, 1, 0.0], [2, 2, 0.0], [4, 1, -6.0], [4, 2, 0.0]])));
    // the level alone doesn't turn it on, and is remembered
    assert_eq!(c.set(cross(3, 1, json!({ "by": -3 }))), None);
    assert_eq!(c.set(cross(3, 1, json!({ "on": true }))), None);
    c.until("quieter", is(json!([[1, 1, 0.0], [2, 2, 0.0], [3, 1, -3.0], [4, 1, -6.0], [4, 2, 0.0]])));
    assert_eq!(c.set(cross(3, 1, json!({ "level": -20, "fade": 0.3 }))), None);
    c.until("faded", is(json!([[1, 1, 0.0], [2, 2, 0.0], [3, 1, -20.0], [4, 1, -6.0], [4, 2, 0.0]])));
    assert_eq!(session.config().inputs[0].grids["main"].len(), 5);
    // back as it was: nothing is left of it
    for set in [cross(3, 1, json!({ "level": 0 })), cross(4, 1, json!({ "on": false }))] {
        assert_eq!(c.set(set), None);
    }
    until("as usual", || session.config().inputs[0].grids.is_empty());
    for wrong in
        [cross(5, 1, json!({ "on": true })), cross(1, 3, json!({ "on": true })), cross(0, 1, json!({ "on": true }))]
    {
        assert!(c.set(wrong).unwrap().contains("4 and 2 channels"));
    }
    assert!(c.set(cross(1, 1, json!({ "mute": true }))).unwrap().contains("no mute"));
    let without = json!({ "input": "input1", "crossing": [1, 1], "on": true });
    assert!(c.set(without).unwrap().contains("needs a send"));
    // and as many meters as channels
    assert_eq!(c.ask(json!({ "type": "meters", "on": true })), None);
    while c.next()["type"] != "meters" {}
    assert_eq!(c.meters.as_ref().unwrap()["inputs"]["input1"].as_array().unwrap().len(), 4);
}

#[test]
fn recorders_start_and_stop() {
    let folder = std::env::temp_dir().join(format!("busmix-remote-records-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (session, remote) = start();
    let recorder = busmix_io::Recorder { folder: Some(folder.clone()), ..Default::default() };
    let bus = busmix_io::Bus { recorder: Some(recorder), ..busmix_io::Bus::new("tape".into(), "Tape".into()) };
    session.add_bus(&bus).unwrap();
    let mut c = Controller::connect(&remote, "");
    assert_eq!(c.state["buses"][0].get("recording"), None);
    let off = json!({ "on": false, "seconds": 0, "file": null, "problem": null });
    assert_eq!(c.state["buses"][2]["recording"], off);
    assert_eq!(c.set(json!({ "bus": "virtual3", "record": "toggle" })), None);
    c.until("it records", |s| s["buses"][2]["recording"]["on"] == true);
    c.until("time passes", |s| s["buses"][2]["recording"]["seconds"] == 1);
    assert!(c.state["buses"][2]["recording"]["file"].as_str().unwrap().starts_with("Tape 20"));
    assert_eq!(c.set(json!({ "bus": "virtual3", "record": false })), None);
    c.until("it ended", |s| s["buses"][2]["recording"]["on"] == false);
    session.end_recordings();
    std::fs::remove_dir_all(&folder).unwrap();
    // why not
    assert!(c.set(json!({ "bus": "virtual3", "record": true, "mute": true })).unwrap().contains("folder is gone"));
    c.until("that's in the state", |s| !s["buses"][2]["recording"]["problem"].is_null());
    assert_eq!(c.state["buses"][2]["mute"], false);
}

#[test]
fn buses_play_later() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    assert_eq!(c.state["buses"][0]["delay"], json!({ "on": false, "all": 0.0, "channels": [0.0, 0.0] }));
    assert_eq!(c.state["inputs"][0].get("delay"), None);
    assert_eq!(c.set(json!({ "bus": "virtual1", "effect": "delay", "ms": 40, "on": "toggle" })), None);
    assert_eq!(c.set(json!({ "bus": "virtual1", "effect": "delay", "channel": 2, "ms": 12.5 })), None);
    let now = json!({ "on": true, "all": 40.0, "channels": [0.0, 12.5] });
    c.until("it's later", |s| s["buses"][0]["delay"] == now);
    for (wrong, why) in [
        (json!({ "input": "input1", "effect": "delay", "on": true }), "only buses"),
        (json!({ "bus": "virtual1", "effect": "delay", "ms": 1001, "on": false }), "0 to 1000"),
        (json!({ "bus": "virtual1", "effect": "delay", "ms": 101, "channel": 1 }), "0 to 100 "),
        (json!({ "bus": "virtual1", "effect": "delay", "ms": 1, "channel": 3 }), "2 channels"),
        (json!({ "bus": "virtual1", "effect": "delay", "on": true, "channel": 1 }), "needs ms"),
        (json!({ "bus": "virtual1", "effect": "limiter", "ms": 1 }), "no delay"),
        (json!({ "bus": "virtual1", "ms": 1 }), "no delay"),
    ] {
        let error = c.set(wrong.clone()).unwrap();
        assert!(error.contains(why), "{wrong}: {error}");
    }
    let delay = &session.config().buses[0].delay;
    assert_eq!((delay.on, delay.all, &delay.channels[..]), (true, 40.0, &[0.0, 12.5][..]));
}

#[test]
fn loudness_is_measured_and_told() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    assert_eq!(c.state["buses"][0]["loudness"], json!({ "on": false, "target": null }));
    assert_eq!(c.ask(json!({ "type": "meters", "on": true })), None);
    while c.next()["type"] != "meters" {}
    assert_eq!(c.meters.as_ref().unwrap().get("loudness"), None);
    until("the tone arrives", || session.controls().buses[0].level.take_peaks()[0] > 0.09);
    assert_eq!(c.set(json!({ "bus": "virtual1", "measure": "toggle", "target": -16 })), None);
    c.until("it's measured", |s| s["buses"][0]["loudness"] == json!({ "on": true, "target": -16.0 }));
    let told = |c: &mut Controller, is: &dyn Fn(&Value) -> bool| {
        for _ in 0..80 {
            while c.next()["type"] != "meters" {}
            if is(&c.meters.as_ref().unwrap()["loudness"]["virtual1"]) {
                return;
            }
        }
        panic!("{:?}", c.meters);
    };
    told(&mut c, &|l| l["integrated"].as_f64().is_some_and(|l| (-23.0..-19.0).contains(&l)) && l["seconds"] == 2);
    assert!(c.meters.as_ref().unwrap()["loudness"].get("virtual2").is_none());
    assert_eq!(c.set(json!({ "bus": "virtual1", "measure": false, "target": 0 })), None);
    c.until("it ended", |s| s["buses"][0]["loudness"] == json!({ "on": false, "target": null }));
    // the last result stays
    told(&mut c, &|l| !l["integrated"].is_null());
    assert!(c.set(json!({ "bus": "virtual1", "target": 3 })).unwrap().contains("-60 to -1"));
    assert!(c.set(json!({ "bus": "virtual1", "effect": "limiter", "measure": true })).unwrap().contains("no loudness"));
    assert!(!session.is_measured(busmix_io::Strip::Bus(0)));
}

#[test]
fn scenes_are_told_and_chosen() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    assert_eq!(c.state["scenes"], json!([]));
    assert!(c.ask(json!({ "type": "scene", "next": true })).unwrap().contains("no scenes"));
    let quiet = session.add_scene("Quiet").unwrap();
    session.controls().inputs[0].level.set_db(-20.0);
    session.add_scene("Loud").unwrap();
    c.until("there are two", |s| s["scenes"][1]["chosen"] == true);
    assert_eq!(c.state["scenes"][0], json!({ "id": quiet, "name": "Quiet", "chosen": false }));
    let before = session.config().inputs[0].gain;
    assert_eq!(c.ask(json!({ "type": "scene", "scene": "Quiet" })), None);
    assert_ne!(session.config().inputs[0].gain, before);
    c.until("the other one is chosen", |s| s["scenes"][0]["chosen"] == true);
    assert_eq!(c.ask(json!({ "type": "scene", "next": true })), None);
    assert_eq!(session.config().inputs[0].gain, before);
    assert_eq!(c.ask(json!({ "type": "scene", "scene": quiet })), None);
    for wrong in
        [json!({}), json!({ "scene": "Gone" }), json!({ "scene": "Quiet", "next": true }), json!({ "next": 1 })]
    {
        let mut wrong = wrong;
        wrong["type"] = "scene".into();
        assert!(c.ask(wrong).unwrap().contains("scene"));
    }
}

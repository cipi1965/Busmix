use busmix_io::{Config, Session};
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
        json!({ "main": { "on": true, "level": 0.0 }, "call": { "on": false, "level": -12.0 } })
    );
    assert_eq!(voice["sources"][1]["id"], "app:no-such-app");
    assert_eq!((&voice["plugins"][0]["id"], &voice["plugins"][1]["id"]), (&json!("none"), &json!("none#2")));
    assert_eq!(a.state["buses"][0]["sends"], json!({ "call": { "on": false, "level": 0.0 } }));
    assert_eq!(a.state["buses"][0]["physical"], false);

    // (what to set, where to see it, what it is then)
    let steps = [
        (json!({ "input": "voice", "level": -10.0 }), "/inputs/0/level", json!(-10.0)),
        (json!({ "input": "voice", "by": 2.5 }), "/inputs/0/level", json!(-7.5)),
        (json!({ "input": "voice", "level": 99 }), "/inputs/0/level", json!(12.0)),
        (json!({ "input": "voice", "by": -500 }), "/inputs/0/level", json!(-60.0)),
        (json!({ "input": "voice", "mute": true }), "/inputs/0/mute", json!(true)),
        (json!({ "input": "voice", "mute": "toggle" }), "/inputs/0/mute", json!(false)),
        (json!({ "input": "music", "solo": "toggle" }), "/inputs/1/solo", json!(true)),
        (
            json!({ "input": "voice", "source": "app:no-such-app", "level": -3 }),
            "/inputs/0/sources/1/level",
            json!(-3.0),
        ),
        (json!({ "input": "voice", "source": "tone:440", "mute": true }), "/inputs/0/sources/0/mute", json!(true)),
        (
            json!({ "input": "voice", "send": "call", "on": true }),
            "/inputs/0/sends/call",
            json!({ "on": true, "level": -12.0 }),
        ),
        (json!({ "input": "voice", "send": "main", "level": 6 }), "/inputs/0/sends/main/level", json!(0.0)),
        (
            json!({ "input": "voice", "send": "main", "level": -6, "on": false }),
            "/inputs/0/sends/main",
            json!({ "on": false, "level": -6.0 }),
        ),
        (json!({ "input": "voice", "effect": "gate", "on": true }), "/inputs/0/effects/gate", json!(true)),
        (
            json!({ "input": "voice", "effect": "equalizer", "on": "toggle" }),
            "/inputs/0/effects/equalizer",
            json!(true),
        ),
        (json!({ "input": "voice", "effect": "compressor", "on": true }), "/inputs/0/effects/compressor", json!(true)),
        (json!({ "input": "voice", "plugin": "none", "on": false }), "/inputs/0/plugins/0/on", json!(false)),
        (json!({ "input": "voice", "plugin": "none#2", "on": "toggle" }), "/inputs/0/plugins/1/on", json!(true)),
        (json!({ "bus": "main", "level": -20.04 }), "/buses/0/level", json!(-20.0)),
        (json!({ "bus": "main", "mute": true }), "/buses/0/mute", json!(true)),
        (json!({ "bus": "main", "send": "call", "on": true }), "/buses/0/sends/call/on", json!(true)),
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

    // what the window does arrives too
    session.controls().inputs[1].level.set_db(-33.0);
    b.until("from elsewhere", |s| s["inputs"][1]["level"] == -33.0);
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
        (json!({ "bus": "voice", "mute": true }), "no bus"),
        (json!({ "mute": true }), "which input or bus"),
        (json!({ "input": "voice", "bus": "main", "mute": true }), "which input or bus"),
        (json!({ "input": "voice" }), "what to set"),
        (json!({ "input": "voice", "volume": 3 }), "volume"),
        (json!({ "input": "voice", "mute": "yes" }), ""),
        (json!({ "input": "voice", "level": "loud" }), ""),
        (json!({ "input": "voice", "level": 1e300, "mute": true }), "too large"),
        (json!({ "input": "voice", "level": 1, "by": 1 }), "either"),
        (json!({ "input": "voice", "fade": 1 }), "needs a level"),
        (json!({ "input": "voice", "level": 0, "fade": -1 }), "0 to 3600"),
        (json!({ "input": "voice", "on": true, "level": -5 }), "no on"),
        (json!({ "bus": "main", "solo": true, "mute": true }), "no solo"),
        (json!({ "bus": "main", "effect": "gate", "on": true }), "only inputs"),
        (json!({ "bus": "main", "send": "main", "on": true }), "itself"),
        (json!({ "input": "voice", "send": "call", "plugin": "none", "on": true }), "only one of"),
        (json!({ "input": "voice", "plugin": "none#3", "on": true }), "no plugin"),
        (json!({ "input": "voice", "source": "output", "mute": true }), "no source"),
        (json!({ "input": "voice", "effect": "gate", "level": 1 }), "no level"),
    ];
    for (what, why) in wrong {
        let answer = c.set(what.clone()).unwrap_or_else(|| panic!("{what} worked"));
        assert!(answer.contains(why), "{what}: {answer}");
    }
    assert_eq!(session.config(), before);
    // not in a circle
    assert_eq!(c.set(json!({ "bus": "main", "send": "call", "on": true })), None);
    assert!(c.set(json!({ "bus": "call", "send": "main", "on": true, "level": -9 })).unwrap().contains("comes back"));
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
    assert_eq!(c.set(json!({ "input": "voice", "mute": true })), None, "it still listens");
    // one that's far too long ends it, but not the others
    let mut other = Controller::connect(&remote, "");
    let _ = c.socket.send(Message::text("x".repeat(200_000)));
    until("it's gone", || remote.status().clients.len() == 1);
    assert_eq!(other.set(json!({ "input": "voice", "mute": false })), None);
}

#[test]
fn levels_fade_until_something_else_moves_them() {
    let (session, remote) = start();
    let mut c = Controller::connect(&remote, "");
    let strip = &session.controls().inputs[0];
    let begun = Instant::now();
    assert_eq!(c.set(json!({ "input": "voice", "level": -40, "fade": 0.6 })), None);
    assert_eq!(c.set(json!({ "input": "voice", "send": "main", "level": -30, "fade": 0.6 })), None);
    until("half way", || strip.level.db() < -20.0);
    assert!((0.25..0.6).contains(&begun.elapsed().as_secs_f32()), "{:?}", begun.elapsed());
    until("there", || (strip.level.db() + 40.0).abs() < 0.01 && (strip.routes.db(0) + 30.0).abs() < 0.01);
    assert!(begun.elapsed().as_secs_f32() > 0.55);
    // steps add up while it moves
    (0..3).for_each(|_| assert_eq!(c.set(json!({ "input": "voice", "by": 10, "fade": 0.3 })), None));
    until("all three", || (strip.level.db() + 10.0).abs() < 0.01);
    // the window takes over
    assert_eq!(c.set(json!({ "input": "voice", "level": -50, "fade": 0.5 })), None);
    until("on its way", || strip.level.db() < -15.0);
    strip.level.set_db(3.0);
    std::thread::sleep(Duration::from_millis(600));
    assert!((strip.level.db() - 3.0).abs() < 0.01);
    // and a removed strip's place isn't faded for the next one
    assert_eq!(c.set(json!({ "input": "music", "level": -50, "fade": 0.5 })), None);
    session.remove_input(1);
    let new = session.add_input(&busmix_io::Input::new("new".into(), "New".into())).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!((new, session.controls().inputs[1].level.db()), (1, 0.0));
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
        while a.next()["type"] != "meters" {}
        while a.next()["type"] != "meters" {}
        let start = Instant::now();
        for _ in 0..rate {
            while a.next()["type"] != "meters" {}
        }
        assert!((0.8..1.3).contains(&start.elapsed().as_secs_f32()), "{rate} per second: {:?}", start.elapsed());
    }
    let peak = a.meters.as_ref().unwrap()["inputs"]["voice"][0].as_f64().unwrap();
    assert!((-21.0..-19.0).contains(&peak), "{peak}");
    // the window still has its own
    assert!(session.controls().inputs[0].level.take_peaks()[0] > 0.09);
    assert_eq!(a.ask(json!({ "type": "meters", "on": false })), None);
    std::thread::sleep(Duration::from_millis(300));
    a.meters = None;
    assert_eq!(a.set(json!({ "input": "voice", "mute": true })), None);
    assert_eq!(b.set(json!({ "input": "voice", "mute": false })), None);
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
        assert_eq!(fine.set(json!({ "bus": "main", "mute": "toggle" })), None);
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

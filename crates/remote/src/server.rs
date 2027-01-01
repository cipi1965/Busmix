//! Takes connections and talks to controllers, one thread for each.

use crate::commands::{self, Fades, Set};
use crate::settings::{hex, proof, random, same};
use crate::state::{Changes, Meters, State};
use crate::{PROTOCOL, Settings};
use busmix_io::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tungstenite::handshake::HandshakeError;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

/// How soon a message is seen, and how finely fades move
const TICK: Duration = Duration::from_millis(20);
const IDLE: Duration = Duration::from_millis(50);
/// Between two looks at the mixer for a controller
const UPDATE: Duration = Duration::from_millis(33);
/// Meters that a controller can be behind before it misses some
const BEHIND: usize = 16;
/// To connect and log in
const LOGIN: Duration = Duration::from_secs(10);
/// For a controller that doesn't take what's sent
const STUCK: Duration = Duration::from_secs(2);
const PING: Duration = Duration::from_secs(5);
/// Without a sign of life, a controller is gone
const GONE: Duration = Duration::from_secs(16);
const RETRY: Duration = Duration::from_secs(1);
const MOST: usize = 32;
const LONGEST: usize = 64 * 1024;

/// A connected controller
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    /// What it calls itself
    pub name: String,
    pub address: IpAddr,
    number: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Whether it can be connected to
    pub open: bool,
    /// Why not, though it's on
    pub problem: Option<String>,
    pub clients: Vec<Client>,
}

struct Shared {
    session: Arc<Session>,
    settings: Mutex<Settings>,
    /// Goes up when all have to connect again
    version: AtomicU64,
    stop: AtomicBool,
    status: Mutex<Status>,
    fades: Fades,
    /// How many want meters, and the last ones with their numbers
    metered: AtomicUsize,
    meters: Mutex<VecDeque<(u64, Arc<Meters>)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lets go of the session when it's dropped.
pub struct Remote {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Remote {
    pub fn start(session: Arc<Session>, settings: Settings) -> Self {
        let shared = Arc::new(Shared {
            session,
            settings: Mutex::new(settings),
            version: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            status: Mutex::default(),
            fades: Fades::default(),
            metered: AtomicUsize::new(0),
            meters: Mutex::default(),
        });
        let thread = std::thread::Builder::new().name("remote".into()).spawn({
            let shared = shared.clone();
            move || run(&shared)
        });
        let thread = match thread {
            Ok(thread) => Some(thread),
            Err(e) => {
                lock(&shared.status).problem = Some(e.to_string());
                None
            }
        };
        Self { shared, thread }
    }
    pub fn settings(&self) -> Settings {
        lock(&self.shared.settings).clone()
    }
    /// Takes effect a moment later. All controllers have to connect again, unless it's only about the meters.
    pub fn set(&self, settings: Settings) {
        let mut now = lock(&self.shared.settings);
        let same = *now == Settings { meters: now.meters, ..settings.clone() };
        *now = settings;
        if !same {
            self.shared.version.fetch_add(1, SeqCst);
        }
    }
    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Between two meters
fn period(settings: &Settings) -> Duration {
    Duration::from_secs(1) / settings.meters.max(1)
}

fn open(settings: &Settings) -> std::io::Result<TcpListener> {
    let address = if settings.network { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
    let listener = TcpListener::bind((address, settings.port))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn run(shared: &Arc<Shared>) {
    let mut version = None;
    let mut listener: Option<TcpListener> = None;
    let mut retry = Instant::now();
    let mut clients: Vec<JoinHandle<()>> = vec![];
    let (mut metered, mut next_meters, mut number) = (false, Instant::now(), 0);
    while !shared.stop.load(SeqCst) {
        let now = shared.version.load(SeqCst);
        if version != Some(now) {
            (version, listener, retry) = (Some(now), None, Instant::now());
            let mut status = lock(&shared.status);
            (status.open, status.problem) = (false, None);
        }
        let settings = lock(&shared.settings).clone();
        if settings.on && listener.is_none() && Instant::now() >= retry {
            let opened = open(&settings);
            let mut status = lock(&shared.status);
            status.open = opened.is_ok();
            status.problem = opened.as_ref().err().map(|e| match e.kind() {
                ErrorKind::AddrInUse => "Another program uses this port".into(),
                _ => e.to_string(),
            });
            (listener, retry) = (opened.ok(), Instant::now() + RETRY);
        }
        clients.retain(|c| !c.is_finished());
        while let Some(Ok((stream, address))) = listener.as_ref().map(|l| l.accept()) {
            // more than any use needs: closed at once
            if clients.len() >= MOST {
                continue;
            }
            number += 1;
            let (shared, settings) = (shared.clone(), settings.clone());
            let talk = move || talk(&shared, stream, address, now, number, &settings);
            clients.extend(std::thread::Builder::new().name("remote client".into()).spawn(talk));
        }
        shared.fades.step(&shared.session);
        if shared.metered.load(SeqCst) == 0 {
            metered = false;
        } else if Instant::now() >= next_meters {
            // a late one doesn't delay the others, but after a long pause they don't all come at once
            next_meters = (next_meters + period(&settings)).max(Instant::now());
            let meters = Meters::take(&shared.session);
            // the first ones are of all the time before
            if std::mem::replace(&mut metered, true) {
                let mut last = lock(&shared.meters);
                let number = last.back().map_or(1, |(n, _)| n + 1);
                last.push_back((number, Arc::new(meters)));
                if last.len() > BEHIND {
                    last.pop_front();
                }
            }
        }
        let pause = if clients.is_empty() && shared.fades.is_empty() { IDLE } else { TICK };
        std::thread::sleep(if metered { pause.min(next_meters - Instant::now()) } else { pause });
    }
    drop(listener);
    clients.into_iter().for_each(|c| drop(c.join()));
}

type Socket = WebSocket<TcpStream>;

/// Browsers always say which page a connection is from. No page may control the mixer.
#[allow(clippy::result_large_err, reason = "that's how the library wants it")]
fn no_pages(request: &Request, response: Response) -> Result<Response, ErrorResponse> {
    if request.headers().contains_key("origin") {
        let mut refused = ErrorResponse::new(Some("Web pages can't control Busmix".into()));
        *refused.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
        return Err(refused);
    }
    Ok(response)
}

fn is_wait(e: &std::io::Error) -> bool {
    // what a time limit is called differs by system
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

struct Talk<'a> {
    shared: &'a Shared,
    socket: Socket,
    version: u64,
    heard: Instant,
}

/// Why a conversation ends
struct End;

impl Talk<'_> {
    fn over(&self) -> bool {
        self.shared.stop.load(SeqCst) || self.shared.version.load(SeqCst) != self.version
    }
    fn send(&mut self, message: &impl Serialize) -> Result<(), End> {
        let text = serde_json::to_string(message).map_err(|_| End)?;
        // a time limit for writing is on the socket
        self.socket.send(Message::text(text)).map_err(|_| End)
    }
    /// The next message, if there's one soon
    fn read(&mut self) -> Result<Option<String>, End> {
        let message = match self.socket.read() {
            Ok(message) => message,
            Err(tungstenite::Error::Io(e)) if is_wait(&e) => return Ok(None),
            Err(_) => return Err(End),
        };
        self.heard = Instant::now();
        match message {
            Message::Text(text) => Ok(Some(text.as_str().to_owned())),
            Message::Binary(_) => {
                self.send(&json!({ "type": "error", "message": "send text, not binary" }))?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }
    fn close(&mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}

#[derive(Deserialize)]
struct Login {
    #[serde(default)]
    name: String,
    #[serde(default)]
    proof: String,
}

#[derive(Serialize)]
struct Told<'a, T> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    what: &'a T,
}

fn talk(shared: &Shared, stream: TcpStream, from: SocketAddr, version: u64, number: u64, settings: &Settings) {
    let since = Instant::now();
    let ready = stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_read_timeout(Some(TICK)))
        .and_then(|()| stream.set_write_timeout(Some(STUCK)))
        .and_then(|()| stream.set_nodelay(true));
    if ready.is_err() {
        return;
    }
    let over = || shared.stop.load(SeqCst) || shared.version.load(SeqCst) != version || since.elapsed() > LOGIN;
    let config = WebSocketConfig::default().max_message_size(Some(LONGEST)).max_frame_size(Some(LONGEST));
    let mut shaking = tungstenite::accept_hdr_with_config(stream, no_pages, Some(config));
    let socket = loop {
        match shaking {
            Ok(socket) => break socket,
            Err(HandshakeError::Interrupted(more)) if !over() => shaking = more.handshake(),
            Err(_) => return,
        }
    };
    let mut talk = Talk { shared, socket, version, heard: Instant::now() };
    let Ok(name) = log_in(&mut talk, from, settings, since) else {
        talk.close();
        return;
    };
    let client = Client { name, address: from.ip().to_canonical(), number };
    lock(&shared.status).clients.push(client);
    let mut metered = false;
    let _ = serve(&mut talk, &mut metered);
    if metered {
        shared.metered.fetch_sub(1, SeqCst);
    }
    lock(&shared.status).clients.retain(|c| c.number != number);
    talk.close();
}

fn log_in(talk: &mut Talk, from: SocketAddr, settings: &Settings, since: Instant) -> Result<String, End> {
    let challenge = (!from.ip().to_canonical().is_loopback()).then(|| hex(&random()));
    talk.send(&json!({
        "type": "hello", "app": "Busmix", "version": env!("CARGO_PKG_VERSION"), "protocol": PROTOCOL,
        "challenge": challenge,
    }))?;
    while !talk.over() && since.elapsed() < LOGIN {
        let Some(text) = talk.read()? else { continue };
        let message = serde_json::from_str::<Value>(&text).ok();
        let login = message.filter(|m| m["type"] == "login").and_then(|m| serde_json::from_value::<Login>(m).ok());
        let Some(login) = login else {
            talk.send(&json!({ "type": "error", "message": "log in first" }))?;
            return Err(End);
        };
        if challenge.as_ref().is_some_and(|c| !same(&login.proof, &proof(&settings.password, c))) {
            // guessing takes a while
            std::thread::sleep(Duration::from_secs(1));
            talk.send(&json!({ "type": "refused", "message": "The password is wrong" }))?;
            return Err(End);
        }
        let name: String = login.name.chars().filter(|c| !c.is_control()).take(64).collect();
        return Ok(if name.trim().is_empty() { "Controller".into() } else { name.trim().into() });
    }
    Err(End)
}

fn serve(talk: &mut Talk, metered: &mut bool) -> Result<(), End> {
    let shared = talk.shared;
    let mut state = State::of(&shared.session);
    talk.send(&Told { kind: "state", what: &state })?;
    let (mut next, mut ping) = (Instant::now() + UPDATE, Instant::now() + PING);
    let (mut seen, mut patience) = (None, TICK);
    while !talk.over() {
        // so that no meters wait long
        let wanted = if *metered { TICK.min(period(&lock(&shared.settings)) / 4) } else { TICK };
        if wanted != std::mem::replace(&mut patience, wanted) {
            talk.socket.get_ref().set_read_timeout(Some(wanted)).map_err(|_| End)?;
        }
        if let Some(text) = talk.read()? {
            let (id, done) = obey(shared, &text, metered);
            match done {
                Ok(()) if id.is_null() => {}
                Ok(()) => talk.send(&json!({ "type": "done", "id": id }))?,
                Err(message) => talk.send(&json!({ "type": "error", "id": id, "message": message }))?,
            }
        }
        let now = Instant::now();
        if now >= next {
            next = now + UPDATE;
            let new = State::of(&shared.session);
            match state.changes(&new) {
                None => talk.send(&Told { kind: "state", what: &new })?,
                Some(Changes { inputs, buses }) if inputs.is_empty() && buses.is_empty() => {}
                Some(changes) => talk.send(&Told { kind: "changed", what: &changes })?,
            }
            state = new;
        }
        if *metered {
            let last = lock(&shared.meters).back().map_or(0, |(n, _)| *n);
            // those from before it asked are old
            let after = seen.replace(last).unwrap_or(last);
            let new = |(n, _): &&(u64, Arc<Meters>)| (after + 1..=last).contains(n);
            let new: Vec<_> = lock(&shared.meters).iter().filter(new).map(|(_, m)| m.clone()).collect();
            for meters in new {
                talk.send(&Told { kind: "meters", what: &*meters })?;
            }
        } else {
            seen = None;
        }
        if now >= ping {
            ping = now + PING;
            talk.socket.send(Message::Ping(Default::default())).map_err(|_| End)?;
        }
        if talk.heard.elapsed() > GONE {
            return Err(End);
        }
    }
    Ok(())
}

/// Does what a message says. Also returns its ID, for the answer.
fn obey(shared: &Shared, text: &str, metered: &mut bool) -> (Value, busmix_io::Result<()>) {
    let mut message = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(message)) => message,
        Ok(_) => return (Value::Null, Err("a message has to be an object".into())),
        Err(e) => return (Value::Null, Err(format!("this isn't JSON: {e}"))),
    };
    let id = message.remove("id").unwrap_or_default();
    let kind = message.remove("type").unwrap_or_default();
    let done = match kind.as_str() {
        Some("set") => serde_json::from_value::<Set>(Value::Object(message))
            .map_err(|e| e.to_string())
            .and_then(|set| commands::set(&set, &shared.session, &shared.fades)),
        Some("scene") => match (message.get("scene"), message.get("next")) {
            (Some(Value::String(scene)), None) => commands::scene(Some(scene), &shared.session),
            (None, Some(Value::Bool(true))) => commands::scene(None, &shared.session),
            _ => Err("say which scene, or next: true".into()),
        },
        Some("meters") => match message.get("on").and_then(Value::as_bool) {
            Some(on) => {
                if on && !*metered {
                    shared.metered.fetch_add(1, SeqCst);
                } else if !on && *metered {
                    shared.metered.fetch_sub(1, SeqCst);
                }
                *metered = on;
                Ok(())
            }
            None => Err("meters needs on: true or false".into()),
        },
        Some(other) => Err(format!("there is no message of the type {other:?}")),
        None => Err("a message needs a type".into()),
    };
    (id, done)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Connects over this computer, but as if from another one.
    fn from_elsewhere(password: &str, answer: impl Fn(&str) -> Value) -> (Value, Vec<Client>, Duration) {
        let session = Arc::new(Session::start(&Default::default(), None).unwrap());
        let settings = Settings { on: false, password: password.into(), ..Settings::default() };
        let remote = Remote::start(session, settings.clone());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shared = remote.shared.clone();
        let server = std::thread::spawn(move || {
            let stream = listener.accept().unwrap().0;
            talk(&shared, stream, "192.168.1.9:50000".parse().unwrap(), 0, 1, &settings);
        });
        let stream = TcpStream::connect(address).unwrap();
        let mut socket = tungstenite::client("ws://localhost/", stream).unwrap().0;
        let next = |socket: &mut Socket| loop {
            if let Message::Text(text) = socket.read().unwrap() {
                return serde_json::from_str::<Value>(text.as_str()).unwrap();
            }
        };
        let hello = next(&mut socket);
        let challenge = hello["challenge"].as_str().unwrap().to_owned();
        assert_eq!(challenge.len(), 64);
        let start = Instant::now();
        socket.send(Message::text(answer(&challenge).to_string())).unwrap();
        let answer = next(&mut socket);
        let result = (answer, remote.status().clients, start.elapsed());
        drop(remote);
        server.join().unwrap();
        result
    }

    #[test]
    fn other_computers_need_the_password() {
        let login = |proof: &str| json!({ "type": "login", "name": "Desk", "proof": proof });
        let (answer, clients, _) = from_elsewhere("correct horse", |c| login(&proof("correct horse", c)));
        assert_eq!(answer["type"], "state");
        assert_eq!((&*clients[0].name, clients[0].address.to_string()), ("Desk", "192.168.1.9".into()));
        std::thread::scope(|s| {
            for wrong in ["wrong", "none", "command"] {
                s.spawn(move || {
                    let (answer, clients, time) = from_elsewhere("correct horse", |c| match wrong {
                        "wrong" => login(&proof("wrong horse", c)),
                        "none" => login(""),
                        _ => json!({ "type": "set", "input": "voice", "mute": true }),
                    });
                    let command = wrong == "command";
                    assert_eq!(answer["type"], if command { "error" } else { "refused" });
                    assert!(clients.is_empty() && (command || time > Duration::from_millis(900)));
                });
            }
        });
    }
}

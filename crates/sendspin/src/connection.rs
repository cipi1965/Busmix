//! Talks to a server.

use crate::device::{Admitted, PATH, Rank, Role, Shared, Volume, lock, short};
use crate::keys::{Key, Paired, base64, from_base64, key, name_of};
use crate::noise::{self, Channel, Handshake};
use crate::time::Measured;
use crate::timeline::{RATE, Timeline};
use busmix_engine::{Frame, now_ns};
use serde_json::{Map, Value, json};
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::MutexGuard;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use tungstenite::handshake::HandshakeError;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::StatusCode;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

/// How soon a change on this side is told
const TICK: Duration = Duration::from_millis(20);
/// The same for sound
const SOUND_TICK: Duration = Duration::from_millis(5);
/// For each step until a server says what it wants
const PATIENCE: Duration = Duration::from_secs(30);
/// For a pairing
const ATTEMPT: Duration = Duration::from_secs(120);
/// For a server that doesn't take what's sent
const STUCK: Duration = Duration::from_secs(2);
const PING: Duration = Duration::from_secs(5);
/// For a server to say goodbye, too
const CLOSING: Duration = Duration::from_millis(300);
const GONE: Duration = Duration::from_secs(16);
/// Above the longest encrypted message
const LONGEST: usize = 70_000;

/// Messages in a row that measure the server's clock, of which the fastest counts
const BURST: u32 = 8;
const ANSWER: Duration = Duration::from_secs(1);
/// Between bursts, until the clock is known well and after that
const SOON: Duration = Duration::from_secs(1);
const LATER: Duration = Duration::from_secs(5);
const WELL: u32 = 10;

/// Sound that may be waiting here, in bytes: ten seconds
const CAPACITY: u32 = RATE * 6 * 10;
/// How far ahead sound has to come, in milliseconds: enough for the mixer's own buffers and a Wi-Fi's hiccups
const LEAD: u32 = 200;

const JSON: u8 = 0;
const SOUND: u8 = 4;
const CAPTURED: u8 = 12;

/// Why a connection ends
enum End {
    /// It's gone, or the server did something it mustn't
    Broken(String),
    /// With the reason that the server is told
    Goodbye(&'static str),
}

impl From<String> for End {
    fn from(why: String) -> Self {
        Self::Broken(why)
    }
}
impl From<&str> for End {
    fn from(why: &str) -> Self {
        Self::Broken(why.into())
    }
}

type Result<T> = std::result::Result<T, End>;

/// Which key a connection has
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Paired,
    Pairing,
    /// The one everyone knows
    None,
}

pub(crate) fn run(shared: &Shared, stream: TcpStream, number: u64, version: u64) {
    let ended = match shake(shared, stream) {
        Ok(socket) => {
            let mut talk = Talk::new(shared, socket, number, version);
            let end = talk.run().err().unwrap_or(End::Broken(String::new()));
            talk.finish(end)
        }
        Err(e) => e,
    };
    let mut status = lock(&shared.status);
    status.ended = ended;
}

/// Only takes servers: browsers say where their page is from.
#[allow(clippy::result_large_err)]
fn no_pages(request: &Request, response: Response) -> std::result::Result<Response, ErrorResponse> {
    let wrong = if request.headers().contains_key("origin") {
        StatusCode::FORBIDDEN
    } else if request.uri().path() != PATH {
        StatusCode::NOT_FOUND
    } else {
        return Ok(response);
    };
    let mut refused = ErrorResponse::new(None);
    *refused.status_mut() = wrong;
    Err(refused)
}

fn shake(shared: &Shared, stream: TcpStream) -> std::result::Result<WebSocket<TcpStream>, String> {
    let set = stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_nodelay(true))
        .and_then(|()| stream.set_read_timeout(Some(TICK)))
        .and_then(|()| stream.set_write_timeout(Some(STUCK)));
    set.map_err(|e| e.to_string())?;
    let since = Instant::now();
    let config = WebSocketConfig::default().max_message_size(Some(LONGEST)).max_frame_size(Some(LONGEST));
    let mut shaking = tungstenite::accept_hdr_with_config(stream, no_pages, Some(config));
    loop {
        match shaking {
            Ok(socket) => return Ok(socket),
            Err(HandshakeError::Interrupted(more)) if since.elapsed() < PATIENCE && !shared.stop.load(SeqCst) => {
                shaking = more.handshake();
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Messages that measure the server's clock, one after the other
#[derive(Default)]
struct Burst {
    /// When the one that has no answer yet was sent, in microseconds
    sent: Option<(i64, Instant)>,
    done: u32,
    best: Option<Measured>,
    next: Option<Instant>,
}

struct Talk<'a> {
    shared: &'a Shared,
    socket: WebSocket<TcpStream>,
    number: u64,
    version: u64,
    /// Since the handshake
    channel: Option<Channel>,
    kind: Kind,
    /// The server's ID, and what it calls itself
    server: String,
    name: String,
    /// The server has said what it wants
    active: bool,
    playback: bool,
    /// Our role is one it uses
    role: bool,
    /// Pairings the server asked for since the last handshake
    pairings: u64,
    attempt: Option<(Instant, Key)>,
    /// Between a new handshake and what the server says next, nothing else may be sent
    quiet: bool,
    burst: Burst,
    heard: Instant,
    /// What the server was told last
    told: Option<Value>,
    streaming: bool,
    /// In bytes for each sample
    depth: usize,
    /// The timeouts of the socket
    tick: Duration,
}

/// A message's required field
fn text<'a>(payload: &'a Map<String, Value>, field: &str) -> Result<&'a str> {
    payload.get(field).and_then(Value::as_str).ok_or(End::Broken(format!("a message without {field}")))
}
fn whole(payload: &Map<String, Value>, field: &str) -> Result<i64> {
    let value = payload.get(field);
    // 48000.0 is one, too
    let float = || value.and_then(Value::as_f64).filter(|f| f.fract() == 0.0).map(|f| f as i64);
    value.and_then(Value::as_i64).or_else(float).ok_or(End::Broken(format!("a message without {field}")))
}
fn texts<'a>(payload: &'a Map<String, Value>, field: &str) -> Result<Option<Vec<&'a str>>> {
    let Some(value) = payload.get(field) else { return Ok(None) };
    let all = value.as_array().and_then(|all| all.iter().map(Value::as_str).collect());
    all.map(Some).ok_or(End::Broken(format!("a message with a wrong {field}")))
}
fn object<'a>(payload: &'a Map<String, Value>, field: &str) -> Result<Option<&'a Map<String, Value>>> {
    let Some(value) = payload.get(field) else { return Ok(None) };
    value.as_object().map(Some).ok_or(End::Broken(format!("a message with a wrong {field}")))
}

fn parse(text: &[u8]) -> Result<(String, Map<String, Value>)> {
    let message = serde_json::from_slice::<Value>(text).ok();
    let parts = message.and_then(|mut m| {
        let kind = m.get("type")?.as_str()?.to_owned();
        let Value::Object(payload) = m.get_mut("payload")?.take() else { return None };
        Some((kind, payload))
    });
    parts.ok_or("a message that isn't one".into())
}

/// Nothing came in time
fn is_late(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

fn now_us() -> i64 {
    (now_ns() / 1000) as i64
}

impl<'a> Talk<'a> {
    fn new(shared: &'a Shared, socket: WebSocket<TcpStream>, number: u64, version: u64) -> Self {
        Self {
            shared,
            socket,
            number,
            version,
            channel: None,
            kind: Kind::None,
            server: String::new(),
            name: String::new(),
            active: false,
            playback: false,
            role: false,
            pairings: 0,
            attempt: None,
            quiet: false,
            burst: Burst::default(),
            heard: Instant::now(),
            told: None,
            streaming: false,
            depth: 2,
            tick: TICK,
        }
    }

    // sending and receiving

    /// The next message, unless none comes for a moment.
    fn read(&mut self) -> Result<Option<Message>> {
        let message = match self.socket.read() {
            Ok(message) => message,
            Err(e) if is_late(&e) => return Ok(None),
            Err(e) => return Err(End::Broken(e.to_string())),
        };
        self.heard = Instant::now();
        match message {
            Message::Close(_) => Err("the server closed the connection".into()),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Ok(None),
            message => Ok(Some(message)),
        }
    }
    /// The next one before the connection is encrypted
    fn expect(&mut self, wanted: &str) -> Result<(String, Map<String, Value>)> {
        let since = Instant::now();
        while since.elapsed() < PATIENCE {
            self.leave()?;
            match self.read()? {
                Some(Message::Text(text)) => {
                    let (kind, payload) = parse(text.as_bytes())?;
                    if kind != wanted {
                        return Err(End::Broken(format!("{kind} instead of {wanted}")));
                    }
                    return Ok((text.as_str().to_owned(), payload));
                }
                Some(_) => return Err("a message that isn't text".into()),
                None => {}
            }
        }
        Err("the server took too long".into())
    }
    fn write(&mut self, message: Message) -> Result<()> {
        self.socket.send(message).map_err(|e| End::Broken(e.to_string()))
    }
    fn send_bytes(&mut self, message: &[u8]) -> Result<()> {
        let Some(channel) = &mut self.channel else { return Err("the connection isn't encrypted".into()) };
        let sealed = channel.seal(message)?;
        self.write(Message::binary(sealed))
    }
    fn send(&mut self, kind: &str, payload: Value) -> Result<()> {
        let text = json!({ "type": kind, "payload": payload }).to_string();
        self.send_bytes(&[&[JSON], text.as_bytes()].concat())
    }

    /// Ends the connection if this side wants that.
    fn leave(&self) -> Result<()> {
        if self.shared.stop.load(SeqCst) {
            return Err(End::Goodbye("shutdown"));
        }
        if self.shared.version.load(SeqCst) != self.version {
            return Err(End::Goodbye("restart"));
        }
        Ok(())
    }

    /// Also says why it ended.
    fn finish(mut self, end: End) -> String {
        let why = match end {
            End::Broken(why) => why,
            End::Goodbye(reason) => {
                if self.channel.is_some() {
                    let _ = self.send("client/goodbye", json!({ "reason": reason }));
                }
                reason.into()
            }
        };
        self.end_stream();
        let _ = self.socket.close(None);
        // what's still unread would keep the server from getting that
        let since = Instant::now();
        while since.elapsed() < CLOSING && self.socket.read().map_or_else(|e| is_late(&e), |_| true) {}
        let mut admitted = lock(&self.shared.admitted);
        if admitted.as_ref().is_some_and(|a| a.connection == self.number) {
            *admitted = None;
            lock(&self.shared.status).server = None;
        }
        why
    }

    // connecting

    /// The key a server means, if we have it
    fn find(&self, says: &[u8]) -> Result<Option<(Kind, Key)>> {
        let says = serde_json::from_slice::<Value>(says).ok();
        let field = |name| says.as_ref().and_then(|s| s[name].as_str());
        let (Some(id), Some(category)) = (field("psk_id"), field("psk_category")) else {
            return Err("a handshake without a key".into());
        };
        let secrets = lock(&self.shared.secrets);
        match category {
            "lt" => match secrets.paired.iter().find(|p| name_of(&p.key) == id) {
                Some(paired) if paired.server != self.server => Err("a server with another one's key".into()),
                paired => Ok(paired.map(|p| (Kind::Paired, p.key))),
            },
            "pr" => Ok(Some((Kind::Pairing, secrets.pairing)).filter(|k| name_of(&k.1) == id)),
            "sn" => Ok(Some((Kind::None, noise::no_key())).filter(|k| name_of(&k.1) == id)),
            _ => Err("a handshake with an unknown kind of key".into()),
        }
    }

    fn shake(&self, payload: &Map<String, Value>, before: &[u8]) -> Result<(Handshake, Option<(Kind, Key)>)> {
        let message = from_base64(text(payload, "data")?).ok_or("a handshake that isn't one")?;
        let server = key(&self.server).ok_or("a server without a key")?;
        let private = lock(&self.shared.secrets).private;
        let (handshake, says) = Handshake::read(&private, &server, before, &message)?;
        let found = self.find(&says)?;
        Ok((handshake, found))
    }

    fn connect(&mut self) -> Result<()> {
        let id = lock(&self.shared.secrets).id();
        let init = json!({
            "type": "client/init",
            "payload": { "client_id": id, "version": 1, "suite": "25519_ChaChaPoly_SHA256" },
        });
        let ours = init.to_string();
        self.write(Message::text(ours.clone()))?;
        let (theirs, payload) = self.expect("server/init")?;
        if whole(&payload, "version")? != 1 {
            return Err("the server has another version of Sendspin".into());
        }
        self.server = text(&payload, "server_id")?.into();
        let (_, payload) = self.expect("noise/handshake")?;
        let (handshake, found) = self.shake(&payload, &[ours, theirs].concat().into_bytes())?;
        // a server that means a key we don't have learns that from this
        let (kind, key) = found.unwrap_or((Kind::None, noise::no_key()));
        let (answer, channel) = handshake.answer(&key)?;
        let answer = json!({ "type": "noise/handshake", "payload": { "data": base64(&answer) } });
        self.write(Message::text(answer.to_string()))?;
        (self.channel, self.kind) = (Some(channel), kind);
        Ok(())
    }

    /// The server changes the key.
    fn shake_again(&mut self, payload: &Map<String, Value>) -> Result<()> {
        let before = self.channel.as_ref().map(|c| c.hash.clone()).unwrap_or_default();
        let (handshake, found) = self.shake(payload, &before)?;
        let (kind, key) = found.ok_or("a key we don't have")?;
        let (answer, channel) = handshake.answer(&key)?;
        self.send("noise/handshake", json!({ "data": base64(&answer) }))?;
        (self.channel, self.kind) = (Some(channel), kind);
        (self.pairings, self.attempt, self.quiet, self.burst.sent) = (0, None, true, None);
        Ok(())
    }

    fn hello(&mut self) -> Result<()> {
        let (role, name) = (self.shared.role, lock(&self.shared.name).clone());
        let mut hello = json!({
            "name": name,
            "device_info": { "product_name": "Busmix", "software_version": env!("CARGO_PKG_VERSION") },
            "supported_roles": [self.role_name()],
            "supported_pair_methods": { "pairing_psk": { "locations": ["device"] } },
            "unpaired_access": { "enabled": false },
        });
        if role == Role::Player {
            let format = |depth| json!({ "codec": "pcm", "channels": 2, "sample_rate": RATE, "bit_depth": depth });
            hello["player@v1_support"] =
                json!({ "supported_formats": [format(24), format(16)], "buffer_capacity": CAPACITY });
        }
        self.send("client/hello", hello)
    }
    fn role_name(&self) -> &'static str {
        if self.shared.role == Role::Player { "player@v1" } else { "source@v1" }
    }

    fn run(&mut self) -> Result<()> {
        self.connect()?;
        let since = Instant::now();
        let mut ping = Instant::now() + PING;
        let mut greeted = false;
        loop {
            self.leave()?;
            if let Some(message) = self.read()? {
                // as close to when it came as possible
                let now = now_us();
                let Message::Binary(sealed) = message else { return Err("a message that isn't encrypted".into()) };
                let opened = self.channel.as_mut().map_or(Ok(None), |c| c.open(&sealed))?;
                match opened.as_deref() {
                    Some([JSON, message @ ..]) => {
                        let (kind, payload) = parse(message)?;
                        match (&*kind, greeted, self.active) {
                            ("server/hello", false, _) => {
                                self.name = short(text(&payload, "name")?);
                                self.hello()?;
                                greeted = true;
                            }
                            ("server/activate", true, _) => self.activate(&payload)?,
                            ("noise/handshake", true, _) => self.shake_again(&payload)?,
                            (_, true, true) if !self.quiet => self.obey(&kind, &payload, now)?,
                            _ => return Err(End::Broken(format!("{kind} at the wrong time"))),
                        }
                    }
                    Some([SOUND, sound @ ..]) => self.take(sound)?,
                    _ => {}
                }
            }
            if !self.active {
                if since.elapsed() > PATIENCE {
                    return Err("the server didn't say what it wants".into());
                }
                continue;
            }
            if !self.shared.is_admitted(self.number) {
                return Err(End::Goodbye("another_server"));
            }
            if self.kind == Kind::Paired && !lock(&self.shared.secrets).paired.iter().any(|p| p.server == self.server) {
                return Err(End::Goodbye("user_request"));
            }
            if !self.quiet {
                self.measure()?;
                self.tell()?;
                self.stream()?;
                if self.attempt.as_ref().is_some_and(|(since, _)| since.elapsed() > ATTEMPT) {
                    self.attempt = None;
                    self.abort("attempt_timeout")?;
                    self.admit(Rank::Nothing);
                }
            }
            if Instant::now() >= ping {
                ping = Instant::now() + PING;
                self.write(Message::Ping(Default::default()))?;
            }
            if self.heard.elapsed() > GONE {
                return Err("the server is gone".into());
            }
        }
    }

    // what the server wants

    fn admit(&self, rank: Rank) -> bool {
        let (connection, server) = (self.number, self.server.clone());
        self.shared.admit(Admitted { connection, server, rank, attempt: self.attempt.is_some() })
    }
    fn abort(&mut self, reason: &str) -> Result<()> {
        self.send("pair/abort", json!({ "pairing_index": self.pairings, "reason": reason }))
    }

    fn activate(&mut self, payload: &Map<String, Value>) -> Result<()> {
        let activities = texts(payload, "activities")?.ok_or("nothing about activities")?;
        if activities.iter().any(|a| !["playback", "pairing"].contains(a)) {
            return Err("an unknown activity".into());
        }
        let [playback, pairing] = ["playback", "pairing"].map(|a| activities.contains(&a));
        let roles = texts(payload, "active_roles")?;
        let method = if pairing {
            let pairing = object(payload, "pairing")?.ok_or("a pairing without a method")?;
            Some(text(pairing, "method")?)
        } else {
            None
        };
        self.pairings += pairing as u64;
        // what another activation began is over in any case
        self.attempt = None;
        let known = roles.iter().flatten().all(|r| *r == self.role_name());
        let uses = roles.as_ref().map(|r| !r.is_empty());
        let method_fits = method.is_none_or(|m| m == "pairing_psk" && self.kind == Kind::Pairing);
        if self.kind == Kind::Paired {
            if pairing || !known {
                return Err(End::Goodbye("unauthorized"));
            }
        } else if playback || uses == Some(true) {
            return Err(End::Goodbye(if known && method_fits { "pairing_required" } else { "unauthorized" }));
        }
        if !method_fits {
            (self.active, self.quiet) = (true, false);
            // it stays as it was, for which it has to be admitted
            if !self.shared.is_admitted(self.number) && !self.admit(Rank::Nothing) {
                return Err(End::Goodbye("concurrent_attempt"));
            }
            return self.abort("method_not_supported");
        }
        let rank = match (playback, pairing) {
            (true, _) => Rank::Playback,
            (_, true) => Rank::Pairing,
            _ => Rank::Nothing,
        };
        if pairing {
            self.attempt = Some((Instant::now(), noise::random()));
        }
        if !self.admit(rank) {
            if pairing {
                self.abort("concurrent_attempt")?;
                return Err("another server is being paired".into());
            }
            return Err(End::Goodbye("concurrent_attempt"));
        }
        if !self.active {
            // everything so far was on the clock of another server
            lock(&self.shared.timeline).restart(self.number);
        }
        let role = self.kind == Kind::Paired && uses.unwrap_or(self.role);
        if role != self.role {
            self.told = None;
        }
        if !role || !playback {
            self.end_stream_at_server()?;
        }
        (self.active, self.quiet, self.role, self.playback) = (true, false, role, playback);
        if playback {
            self.shared.change(|s| s.last = self.server.clone());
        }
        lock(&self.shared.status).server = (self.kind == Kind::Paired).then(|| self.name.clone());
        if let Some((_, key)) = &self.attempt {
            let key = base64(key);
            self.send("client/pair-init", json!({ "pairing_index": self.pairings }))?;
            self.send("client/pair-finalize", json!({ "long_term_psk": key }))?;
        }
        Ok(())
    }

    fn obey(&mut self, kind: &str, payload: &Map<String, Value>, now: i64) -> Result<()> {
        let player = self.shared.role == Role::Player && self.role;
        match kind {
            "server/time" => {
                let sent = whole(payload, "client_transmitted")?;
                let times = [sent, whole(payload, "server_received")?, whole(payload, "server_transmitted")?, now];
                if self.burst.sent.is_some_and(|(t, _)| t == sent) {
                    self.burst.sent = None;
                    self.burst.done += 1;
                    let new = Measured::new(times);
                    if new.error > 0 && self.burst.best.is_none_or(|best| new.error < best.error) {
                        self.burst.best = Some(new);
                    }
                }
            }
            "server/pair-finalize" => {
                if let Some((_, key)) = self.attempt.take() {
                    let paired = Paired { server: self.server.clone(), name: self.name.clone(), key };
                    self.shared.change(|s| s.pair(paired));
                    self.admit(Rank::Pairing);
                }
            }
            "pair/abort" => {
                self.attempt = None;
                self.admit(Rank::Nothing);
            }
            "server/unpair" if self.kind == Kind::Paired => {
                self.shared.change(|s| s.paired.retain(|p| p.server != self.server));
                return Err(End::Goodbye("unpaired"));
            }
            "server/command" => {
                if let Some(command) = object(payload, "player")?.filter(|_| player) {
                    self.command(command)?;
                }
                if let Some(command) = object(payload, "source")?.filter(|_| self.role && !player) {
                    match text(command, "command")? {
                        "start" if self.playback && !self.streaming => self.start_source()?,
                        "stop" => {
                            // it takes our format, so there's no other to try
                            self.end_stream_at_server()?;
                        }
                        _ => {}
                    }
                }
            }
            "stream/start" if player && self.playback => {
                if let Some(format) = object(payload, "player")? {
                    let codec = text(format, "codec")?;
                    let fields = ["sample_rate", "channels", "bit_depth"];
                    let [rate, channels, bits] = fields.map(|f| whole(format, f));
                    let (rate, channels, bits) = (rate?, channels?, bits?);
                    if codec != "pcm" || rate != RATE as i64 || channels != 2 || ![16, 24].contains(&bits) {
                        return Err("sound in a format we don't have".into());
                    }
                    (self.streaming, self.depth) = (true, bits as usize / 8);
                    let mut status = lock(&self.shared.status);
                    (status.streaming, status.format) = (true, [RATE, bits as u32, 2]);
                }
            }
            "stream/clear" if self.streaming && player => {
                let from = payload.contains_key("from_timestamp").then(|| whole(payload, "from_timestamp"));
                if texts(payload, "roles")?.is_none_or(|r| r.contains(&"player")) {
                    let from = from.transpose()?;
                    self.timeline().into_iter().for_each(|mut t| t.clear(from));
                }
            }
            "stream/end" if player && texts(payload, "roles")?.is_none_or(|r| r.contains(&"player")) => {
                self.end_stream();
            }
            _ => {}
        }
        Ok(())
    }

    fn command(&mut self, command: &Map<String, Value>) -> Result<()> {
        let up_to = |field, most| {
            let value = whole(command, field)?;
            u32::try_from(value).ok().filter(|v| *v <= most).ok_or(End::Broken(format!("a wrong {field}")))
        };
        match text(command, "command")? {
            "volume" => self.shared.host.set_volume(up_to("volume", 100)?),
            "mute" => {
                let mute = command.get("mute").and_then(Value::as_bool).ok_or("mute without a value")?;
                self.shared.host.set_muted(mute);
            }
            "set_output_delay" => {
                let delay = up_to("output_delay_ms", 5000)?;
                self.shared.change(|s| s.delay = delay);
                lock(&self.shared.timeline).delay = delay;
            }
            _ => {}
        }
        Ok(())
    }

    /// Takes a player's sound.
    fn take(&mut self, sound: &[u8]) -> Result<()> {
        let Some((head, sound)) = sound.split_first_chunk::<12>() else { return Err("sound without a time".into()) };
        if !self.streaming || self.shared.role != Role::Player {
            return Ok(());
        }
        let at = i64::from_be_bytes(*head.first_chunk().expect("12 bytes have 8"));
        if !sound.len().is_multiple_of(2 * self.depth) {
            return Err("sound with half a frame".into());
        }
        let frames = frames(sound, self.depth);
        if let Some(mut timeline) = self.timeline() {
            timeline.add(at, frames);
        }
        Ok(())
    }
    /// Unless another connection has it now
    fn timeline(&self) -> Option<MutexGuard<'_, Timeline>> {
        Some(lock(&self.shared.timeline)).filter(|t| t.connection == self.number)
    }

    // what we do by ourselves

    fn measure(&mut self) -> Result<()> {
        let now = Instant::now();
        let burst = &mut self.burst;
        if let Some((_, since)) = burst.sent {
            if since.elapsed() > ANSWER {
                *burst = Burst { next: Some(now + SOON), ..Burst::default() };
            }
            return Ok(());
        }
        if burst.done == BURST {
            let best = burst.best;
            let count = self.timeline().map_or(0, |mut timeline| {
                best.into_iter().for_each(|best| timeline.clock.learn(best));
                timeline.clock.count
            });
            let wait = if count < WELL { SOON } else { LATER };
            self.burst = Burst { next: Some(now + wait), ..Burst::default() };
        }
        let burst = &mut self.burst;
        if burst.done > 0 || burst.next.is_none_or(|next| now >= next) {
            let sent = now_us();
            burst.sent = Some((sent, now));
            self.send("client/time", json!({ "client_transmitted": sent }))?;
        }
        Ok(())
    }

    /// Tells the server how we are, if that has changed.
    fn tell(&mut self) -> Result<()> {
        if !self.role || lock(&self.shared.timeline).clock.count == 0 {
            return Ok(());
        }
        let state = match self.shared.role {
            Role::Player => {
                let Volume { percent, muted } = self.shared.host.volume();
                let delay = lock(&self.shared.secrets).delay;
                json!({ "available": true, "player": {
                    "volume": percent,
                    "muted": muted,
                    "output_delay_ms": delay,
                    "required_lead_time_ms": LEAD,
                    "min_buffer_ms": LEAD,
                    "supported_commands": ["volume", "mute", "set_output_delay"],
                }})
            }
            Role::Source => {
                let signal = if lock(&self.shared.outgoing).has_sound() { "present" } else { "absent" };
                json!({ "available": true, "source": { "signal": signal } })
            }
        };
        if self.told.as_ref() != Some(&state) {
            self.send("client/state", state.clone())?;
            self.told = Some(state);
        }
        Ok(())
    }

    fn start_source(&mut self) -> Result<()> {
        let format = json!({ "codec": "pcm", "channels": 2, "sample_rate": RATE, "bit_depth": 24 });
        self.send("client-stream/start", json!({ "source": format }))?;
        self.streaming = true;
        lock(&self.shared.outgoing).set_wanted(true);
        let mut status = lock(&self.shared.status);
        (status.streaming, status.format) = (true, [RATE, 24, 2]);
        Ok(())
    }

    /// Sends what a source has.
    fn stream(&mut self) -> Result<()> {
        let sends = self.streaming && self.shared.role == Role::Source;
        let tick = if sends { SOUND_TICK } else { TICK };
        if tick != std::mem::replace(&mut self.tick, tick) {
            self.socket.get_ref().set_read_timeout(Some(tick)).map_err(|e| End::Broken(e.to_string()))?;
        }
        if !sends {
            return Ok(());
        }
        let blocks = lock(&self.shared.outgoing).take();
        for (at_ns, frames) in blocks {
            let at = lock(&self.shared.timeline).clock.there(at_ns as f64 / 1e3).round() as i64;
            let mut message = Vec::with_capacity(9 + frames.len() * 6);
            message.push(CAPTURED);
            message.extend(at.to_be_bytes());
            message.extend(frames.iter().flatten().flat_map(|s| bytes(*s)));
            self.send_bytes(&message)?;
        }
        Ok(())
    }

    /// Nothing comes or goes any more.
    fn end_stream(&mut self) {
        if !std::mem::take(&mut self.streaming) {
            return;
        }
        match self.shared.role {
            Role::Player => self.timeline().into_iter().for_each(|mut t| t.clear(None)),
            Role::Source => lock(&self.shared.outgoing).set_wanted(false),
        }
        lock(&self.shared.status).streaming = false;
    }
    /// The same if the server has to know
    fn end_stream_at_server(&mut self) -> Result<()> {
        let tell = self.streaming && self.shared.role == Role::Source;
        self.end_stream();
        if tell { self.send("client-stream/end", json!({ "roles": ["source"] })) } else { Ok(()) }
    }
}

/// Stereo from whole numbers with so many bytes
fn frames(sound: &[u8], depth: usize) -> Vec<Frame> {
    let sample = |b: &[u8]| {
        // at the top, so that the sign is in place
        let mut all = [0; 4];
        all[4 - depth..].copy_from_slice(b);
        (i32::from_le_bytes(all) as f64 / (1u32 << 31) as f64) as f32
    };
    sound.chunks_exact(2 * depth).map(|f| [sample(&f[..depth]), sample(&f[depth..])]).collect()
}

/// A sample in 24 bits
fn bytes(sample: f32) -> [u8; 3] {
    let most = (1 << 23) as f32;
    let whole = (sample * most).round().clamp(-most, most - 1.0) as i32;
    let [a, b, c, _] = whole.to_le_bytes();
    [a, b, c]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_stay_the_same() {
        for sample in [0.0, 0.5, -1.0, 0.25, -0.125, 1.0 - 1.0 / (1 << 22) as f32] {
            let there = [bytes(sample), bytes(-sample / 2.0)].concat();
            assert_eq!(frames(&there, 3), [[sample, -sample / 2.0]]);
        }
        assert_eq!(frames(&[0, 0x80, 0xff, 0x7f], 2), [[-1.0, 32767.0 / 32768.0]]);
        assert_eq!(bytes(2.0), bytes(1.0));
    }
}

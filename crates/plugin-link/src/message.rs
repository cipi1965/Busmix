use crate::Result;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    AudioUnit,
    Vst3,
    /// Built in, to test with: `gain`, `crash`, `hang`, `slow`, `crash-loading`
    Test,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::AudioUnit => "Audio Unit",
            Kind::Vst3 => "VST3",
            Kind::Test => "Test",
        }
    }
}

/// A plugin that can be used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plugin {
    pub kind: Kind,
    /// Its maker's ID for it, the same on every computer
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub maker: String,
    /// The file it's in. Audio Units are known to the system instead.
    #[serde(default)]
    pub path: String,
    /// To notice that it has changed, where there's no file
    #[serde(default)]
    pub version: String,
}

/// Plugins in use have a `key`, which is never used again for another one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToHelper {
    /// Comes first, once
    Start {
        memory: String,
        rate: u32,
        buffer: u32,
    },
    Load {
        key: u64,
        plugin: Plugin,
        title: String,
        #[serde(default)]
        state: Option<String>,
    },
    Unload {
        key: u64,
    },
    /// What a lane's sound goes through, with whether each is on. `signal` is there the first time.
    Chain {
        lane: usize,
        signal: Option<String>,
        plugins: Vec<(u64, bool)>,
    },
    /// Shows its window
    Open {
        key: u64,
    },
    Title {
        key: u64,
        title: String,
    },
    /// Asks for all settings that haven't been sent, and then `Saved`
    Save,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FromHelper {
    Ready,
    /// With the delay it adds, in frames. Comes again when that changes.
    Loaded {
        key: u64,
        delay: u32,
    },
    Failed {
        key: u64,
        problem: String,
    },
    /// Its settings have changed
    State {
        key: u64,
        state: String,
    },
    /// It was to be opened, but there is nothing to show
    NoWindow {
        key: u64,
    },
    Saved,
}

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    message: T,
}

const MOST: usize = 256 << 20;

pub fn send<T: Serialize>(to: &mut impl Write, message: &T) -> Result<()> {
    let text = toml::to_string(&Envelope { message }).map_err(|e| e.to_string())?;
    let mut data = (text.len() as u32).to_le_bytes().to_vec();
    data.extend(text.as_bytes());
    to.write_all(&data).and_then(|()| to.flush()).map_err(|e| e.to_string())
}

/// The next message, or `None` when the other side is gone.
pub fn receive<T: DeserializeOwned>(from: &mut impl Read) -> Option<T> {
    let mut size = [0; 4];
    from.read_exact(&mut size).ok()?;
    let size = Some(u32::from_le_bytes(size) as usize).filter(|s| *s <= MOST)?;
    let mut data = vec![0; size];
    from.read_exact(&mut data).ok()?;
    let envelope: Envelope<T> = toml::from_str(std::str::from_utf8(&data).ok()?).ok()?;
    Some(envelope.message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_arrive_as_they_were() {
        let plugin = Plugin {
            kind: Kind::Vst3,
            id: "56534C".into(),
            name: "Caffè \"8\"\n".into(),
            maker: String::new(),
            path: "/a b".into(),
            version: String::new(),
        };
        let messages = [
            ToHelper::Start { memory: "/m".into(), rate: 48_000, buffer: 480 },
            ToHelper::Load { key: 7, plugin, title: "T - M".into(), state: Some("TQ==".into()) },
            ToHelper::Chain { lane: 3, signal: None, plugins: vec![(7, true), (8, false)] },
            ToHelper::Chain { lane: 3, signal: Some("s".into()), plugins: vec![] },
            ToHelper::Save,
        ];
        let mut data = vec![];
        messages.iter().for_each(|m| send(&mut data, m).unwrap());
        let mut from = data.as_slice();
        for m in messages {
            assert_eq!(receive::<ToHelper>(&mut from), Some(m));
        }
        assert_eq!(receive::<ToHelper>(&mut from), None);
        assert_eq!(receive::<ToHelper>(&mut [255u8; 9].as_slice()), None);
    }
}

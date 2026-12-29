//! Who a device is, whom it's paired with, and the code to pair it.

use crate::noise;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub type Key = [u8; 32];

/// How many servers a device can be paired with. The one that wasn't used for the longest time makes way for another.
const MOST: usize = 16;

fn digits(bytes: &[u8], bits: u32, alphabet: &[u8]) -> String {
    let (mut text, mut held, mut have) = (String::new(), 0u32, 0);
    for byte in bytes {
        held = held << 8 | *byte as u32;
        have += 8;
        while have >= bits {
            have -= bits;
            text.push(alphabet[(held >> have) as usize & ((1 << bits) - 1)] as char);
        }
        held &= (1 << have) - 1;
    }
    if have > 0 {
        text.push(alphabet[(held << (bits - have)) as usize] as char);
    }
    text
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
/// RFC 4648's, but with a 9 for the 2
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ934567";

/// For addresses, without padding
pub fn base64(bytes: &[u8]) -> String {
    digits(bytes, 6, BASE64)
}

/// `None` unless it's exactly what [`base64`] makes
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    let (mut bytes, mut held, mut have) = (vec![], 0u32, 0);
    for c in text.bytes() {
        held = held << 6 | BASE64.iter().position(|b| *b == c)? as u32;
        have += 6;
        if have >= 8 {
            have -= 8;
            bytes.push((held >> have) as u8);
            held &= (1 << have) - 1;
        }
    }
    (have < 6 && held == 0).then_some(bytes)
}

pub fn key(text: &str) -> Option<Key> {
    from_base64(text)?.try_into().ok()
}

/// Keys in a file, as text
mod text {
    use super::{Key, base64, key};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &Key, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&base64(value))
    }
    pub fn deserialize<'a, D: Deserializer<'a>>(from: D) -> Result<Key, D::Error> {
        key(&String::deserialize(from)?).ok_or(D::Error::custom("this isn't a key"))
    }
}

/// How a server refers to a key without saying it
pub fn name_of(psk: &Key) -> String {
    base64(&Sha256::new().chain_update(b"sendspin-psk-id-v1").chain_update(psk).finalize())
}

/// A server it's paired with
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paired {
    /// The server's ID
    pub server: String,
    /// What the server calls itself
    pub name: String,
    #[serde(with = "text")]
    pub(crate) key: Key,
}

/// What a device keeps between runs. Nobody else may read it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Secrets {
    #[serde(with = "text")]
    pub(crate) private: Key,
    #[serde(with = "text")]
    pub(crate) public: Key,
    /// Whoever has it can pair with the device
    #[serde(with = "text")]
    pub(crate) pairing: Key,
    /// How much later the sound leaves the speakers than the mixer thinks, in milliseconds
    #[serde(default)]
    pub delay: u32,
    /// The server that played last
    #[serde(default)]
    pub(crate) last: String,
    /// The one used last comes last
    #[serde(default)]
    pub paired: Vec<Paired>,
}

impl Secrets {
    /// Those of a new device
    pub fn new() -> Self {
        let (private, public) = noise::pair();
        Self { private, public, pairing: noise::random(), delay: 0, last: String::new(), paired: vec![] }
    }
    pub fn id(&self) -> String {
        base64(&self.public)
    }
    /// What to paste into a server
    pub fn code(&self) -> String {
        format!("SP:0{}", digits(&[self.public, self.pairing].concat(), 5, BASE32))
    }
    /// The last code can't be used any more.
    pub fn new_code(&mut self) {
        self.pairing = noise::random();
    }
    pub(crate) fn pair(&mut self, with: Paired) {
        self.paired.retain(|p| p.server != with.server);
        self.paired.push(with);
        let over = self.paired.len().saturating_sub(MOST);
        self.paired.drain(..over);
    }
}

impl Default for Secrets {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_as_in_the_specification() {
        let mut secrets = Secrets::new();
        secrets.public = std::array::from_fn(|i| i as u8);
        secrets.pairing = std::array::from_fn(|i| 0xe0 + i as u8);
        let code = "SP:0AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQTCQKRMFYYDENBWHA5DYP6BYPC4PSOLZXH5DU6V97M5XXO74HR6LZ7J5PW674PT6X37T6757Y";
        assert_eq!(secrets.code(), code);
        secrets.new_code();
        assert_ne!(secrets.code(), code);
    }

    #[test]
    fn text_becomes_the_same_bytes() {
        for length in 0..70 {
            let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + length) as u8).collect();
            assert_eq!(from_base64(&base64(&bytes)), Some(bytes));
        }
        assert_eq!(base64(&[0xfb, 0xff]), "-_8");
        // unknown characters, bits left over, and a character that says nothing
        for wrong in ["a+b", "-_9", "abcde"] {
            assert_eq!(from_base64(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn it_forgets_who_was_paired_first() {
        let mut secrets = Secrets::new();
        let paired = |n: usize| Paired { server: n.to_string(), name: String::new(), key: [n as u8; 32] };
        (0..=MOST).for_each(|n| secrets.pair(paired(n)));
        secrets.pair(paired(3));
        assert_eq!(secrets.paired.len(), MOST);
        assert_eq!((&*secrets.paired[0].server, &*secrets.paired[MOST - 1].server), ("1", "3"));
        let kept: Secrets = serde_json::from_str(&serde_json::to_string(&secrets).unwrap()).unwrap();
        assert_eq!(kept, secrets);
    }
}

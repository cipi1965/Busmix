//! Who may connect. It belongs to the computer, not to a setup.

use busmix_io::{Result, files};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};

const FILE: &str = "remote.toml";
const PORT: u16 = 8426;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub on: bool,
    /// Whether other computers can connect too, with the password
    pub network: bool,
    pub port: u16,
    pub password: String,
    /// How often controllers that want meters get them, in times per second
    pub meters: u32,
}

impl Default for Settings {
    /// With a new password
    fn default() -> Self {
        Self { on: false, network: false, port: PORT, password: new_password(), meters: 10 }
    }
}

impl Settings {
    pub const SHORTEST_PASSWORD: usize = 8;
    pub const MOST_METERS: u32 = 50;

    pub fn check(&self) -> Result<()> {
        Self::check_port(self.port)?;
        if !(1..=Self::MOST_METERS).contains(&self.meters) {
            return Err(format!("The meters can be 1 to {} per second", Self::MOST_METERS));
        }
        Self::check_password(&self.password)
    }
    pub fn check_port(port: u16) -> Result<()> {
        if port < 1024 { Err("The port can be 1024 to 65535".into()) } else { Ok(()) }
    }
    pub fn check_password(password: &str) -> Result<()> {
        let length = password.chars().count();
        if !(Self::SHORTEST_PASSWORD..=128).contains(&length) || password.chars().any(char::is_control) {
            return Err(format!("The password needs {} characters or more", Self::SHORTEST_PASSWORD));
        }
        Ok(())
    }
    /// The usual place
    pub fn file() -> Result<PathBuf> {
        Ok(files::folder()?.join(FILE))
    }
    /// The one that goes with a setup
    pub fn beside(setup: &Path) -> PathBuf {
        setup.with_file_name(FILE)
    }
    /// Those of the last time
    pub fn load(file: &Path) -> Result<Self> {
        let explain = |e: String| format!("{}: {e}", file.display());
        match std::fs::read_to_string(file) {
            Ok(text) => {
                let settings: Self = toml::from_str(&text).map_err(|e| explain(e.to_string()))?;
                settings.check().map_err(explain)?;
                Ok(settings)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(explain(e.to_string())),
        }
    }
    pub fn save(&self, file: &Path) -> Result<()> {
        self.check()?;
        files::write_private(file, &toml::to_string(self).map_err(|e| e.to_string())?)
    }
}

/// Bytes nobody can guess: hashes with keys that the standard library gets from the system.
pub(crate) fn random() -> [u8; 32] {
    let mut hash = Sha256::new();
    (0..8).for_each(|n| hash.update(RandomState::new().hash_one(n).to_le_bytes()));
    hash.finalize().into()
}

/// Three groups of four, without characters that look alike
pub fn new_password() -> String {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let letters: Vec<u8> = random().iter().take(12).map(|b| LETTERS[*b as usize % LETTERS.len()]).collect();
    letters.chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// What a controller answers to a challenge: HMAC-SHA-256 with the password as the key, in hexadecimal.
pub(crate) fn proof(password: &str, challenge: &str) -> String {
    let mut key = [0u8; 64];
    if password.len() > key.len() {
        key[..32].copy_from_slice(&Sha256::digest(password));
    } else {
        key[..password.len()].copy_from_slice(password.as_bytes());
    }
    let hash = |pad: u8, text: &[u8]| Sha256::new().chain_update(key.map(|k| k ^ pad)).chain_update(text).finalize();
    hex(&hash(0x5c, &hash(0x36, challenge.as_bytes())))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Takes the same time wherever they differ
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proofs_are_hmac_sha_256() {
        // RFC 4231, test cases 2 and (shortened to text) one with a key longer than a block, from Python's hmac
        let expected = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
        assert_eq!(proof("Jefe", "what do ya want for nothing?"), expected);
        let expected = "3ee6ec804d0448475d28540bf7080db7ab05133eaf6f58613a2617f149f4fa34";
        assert_eq!(proof(&"k".repeat(100), "challenge"), expected);
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }

    #[test]
    fn passwords_are_new_and_fit() {
        let all: std::collections::HashSet<_> = (0..1000).map(|_| new_password()).collect();
        assert_eq!(all.len(), 1000);
        for password in all {
            assert_eq!(password.len(), 14);
            assert_eq!(Settings { password, ..Settings::default() }.check(), Ok(()));
        }
        for password in ["short", "with\nline"] {
            assert!(Settings { password: password.into(), ..Settings::default() }.check().is_err());
        }
        assert!(Settings { port: 80, ..Settings::default() }.check().is_err());
    }
}

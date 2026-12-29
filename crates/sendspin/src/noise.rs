//! The encryption of a connection: the Noise pattern KKpsk2, in which both sides know each other's key before.

use crate::keys::Key;
use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};

const PATTERN: &str = "Noise_KKpsk2_25519_ChaChaPoly_SHA256";
/// The longest message, and what encryption adds to each
const LONGEST: usize = 65535;
const TAG: usize = 16;
/// The longest that's put together from pieces. No message for a player comes near.
const MOST: usize = 1 << 20;

const PIECE: u8 = 1;

pub(crate) fn builder() -> Builder<'static> {
    Builder::new(PATTERN.parse().expect("the pattern exists"))
}

/// A new private key and its public one
pub(crate) fn pair() -> (Key, Key) {
    let pair = builder().generate_keypair().expect("the system has random numbers");
    [pair.private, pair.public].map(|k| k.try_into().expect("keys have 32 bytes")).into()
}

/// Bytes nobody can guess
pub(crate) fn random() -> Key {
    Sha256::digest(pair().0).into()
}

/// The key that's used where there's no other. Everyone knows it.
pub(crate) fn no_key() -> Key {
    Sha256::digest(b"sendspin-sentinel-psk-v1").into()
}

pub(crate) type Result<T> = std::result::Result<T, String>;

fn explain(e: snow::Error) -> String {
    format!("encryption: {e}")
}

/// The device's side of the first two messages. The server's comes first and says which key it means.
pub(crate) struct Handshake(HandshakeState);

impl Handshake {
    /// `before` is what both sides have seen until then.
    pub fn read(private: &Key, server: &Key, before: &[u8], message: &[u8]) -> Result<(Self, Vec<u8>)> {
        let state = builder().local_private_key(private).and_then(|b| b.remote_public_key(server));
        let mut state = state.and_then(|b| b.prologue(before)?.build_responder()).map_err(explain)?;
        let mut payload = vec![0; LONGEST];
        let length = state.read_message(message, &mut payload).map_err(explain)?;
        payload.truncate(length);
        Ok((Self(state), payload))
    }
    /// Answers with the key the server meant.
    pub fn answer(mut self, key: &Key) -> Result<(Vec<u8>, Channel)> {
        let mut message = vec![0; LONGEST];
        self.0.set_psk(2, key).map_err(explain)?;
        let length = self.0.write_message(b"{}", &mut message).map_err(explain)?;
        message.truncate(length);
        Ok((message, Channel::new(self.0)?))
    }
}

/// An encrypted connection
pub(crate) struct Channel {
    state: TransportState,
    /// What another handshake begins with
    pub hash: Vec<u8>,
    /// What there is of a message in pieces, with its kind first
    pieces: Option<Vec<u8>>,
}

impl Channel {
    pub fn new(state: HandshakeState) -> Result<Self> {
        let hash = state.get_handshake_hash().to_vec();
        Ok(Self { state: state.into_transport_mode().map_err(explain)?, hash, pieces: None })
    }

    /// Encrypts a message, which begins with its kind.
    pub fn seal(&mut self, message: &[u8]) -> Result<Vec<u8>> {
        let mut sealed = vec![0; message.len() + TAG];
        let length = self.state.write_message(message, &mut sealed).map_err(explain)?;
        sealed.truncate(length);
        Ok(sealed)
    }

    /// The message something is or completes, beginning with its kind.
    pub fn open(&mut self, sealed: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut message = vec![0; sealed.len()];
        let length = self.state.read_message(sealed, &mut message).map_err(explain)?;
        message.truncate(length);
        match (&*message, &mut self.pieces) {
            ([], _) => Err("an empty message".into()),
            ([PIECE, flags @ 2..4, kind, rest @ ..], pieces @ None) if *kind != PIECE => {
                let first = [&[*kind], rest].concat();
                Ok(if flags & 1 != 0 { Some(first) } else { pieces.replace(first).and(None) })
            }
            ([PIECE, flags @ 0..2, rest @ ..], Some(pieces)) => {
                if pieces.len() + rest.len() > MOST {
                    return Err("a message that's too long".into());
                }
                pieces.extend_from_slice(rest);
                Ok(if flags & 1 != 0 { self.pieces.take() } else { None })
            }
            ([PIECE, ..], _) | (_, Some(_)) => Err("a message in pieces that don't fit".into()),
            _ => Ok(Some(message)),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::keys::{base64, name_of};

    /// What a server does: the first message, and the channel once the answer is there.
    pub fn first(private: &Key, device: &Key, before: &[u8], key: &Key, says: &str) -> (HandshakeState, Vec<u8>) {
        let state = builder().local_private_key(private).unwrap().remote_public_key(device).unwrap();
        let mut state = state.prologue(before).unwrap().psk(2, key).unwrap().build_initiator().unwrap();
        let mut message = vec![0; LONGEST];
        let length = state.write_message(says.as_bytes(), &mut message).unwrap();
        message.truncate(length);
        (state, message)
    }
    pub fn finish(mut state: HandshakeState, answer: &[u8]) -> Result<Channel> {
        let mut payload = vec![0; LONGEST];
        let length = state.read_message(answer, &mut payload).map_err(explain)?;
        assert_eq!(&payload[..length], b"{}");
        Channel::new(state)
    }

    fn channels() -> [Channel; 2] {
        let ([server, server_id], [device, device_id]) = ([(); 2].map(|_| <[Key; 2]>::from(pair()))).into();
        let (state, message) = first(&server, &device_id, b"before", &[7; 32], "hello");
        let (handshake, says) = Handshake::read(&device, &server_id, b"before", &message).unwrap();
        assert_eq!(says, b"hello");
        let (answer, channel) = handshake.answer(&[7; 32]).unwrap();
        [finish(state, &answer).unwrap(), channel]
    }

    #[test]
    fn the_key_everyone_knows_is_the_specifications() {
        let hex: String = no_key().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "1b5e24dbc1aed95fc2a5a338a90c05df44bd10f5ec1f4cd66cbf86272767b9d3");
        assert_eq!(name_of(&no_key()), "GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo");
        assert_eq!(base64(&random()).len(), 43);
    }

    #[test]
    fn another_key_or_beginning_fails() {
        let ((server, server_id), (device, device_id)) = (pair(), pair());
        let (state, message) = first(&server, &device_id, b"before", &[7; 32], "");
        assert!(Handshake::read(&device, &server_id, b"changed", &message).is_err());
        let (handshake, _) = Handshake::read(&device, &server_id, b"before", &message).unwrap();
        assert!(finish(state, &handshake.answer(&[8; 32]).unwrap().0).is_err());
    }

    #[test]
    fn messages_can_come_in_pieces() {
        let [mut server, mut device] = channels();
        assert_eq!(server.hash, device.hash);
        let mut take = |message: &[u8]| device.open(&server.seal(message).unwrap());
        assert_eq!(take(&[0, 5]), Ok(Some(vec![0, 5])));
        assert_eq!(take(&[1, 2, 4, 10, 11]), Ok(None));
        assert_eq!(take(&[1, 0, 12]), Ok(None));
        assert_eq!(take(&[1, 1, 13]), Ok(Some(vec![4, 10, 11, 12, 13])));
        assert_eq!(take(&[1, 3, 4, 9]), Ok(Some(vec![4, 9])));
        for wrong in [&[][..], &[1], &[1, 2], &[1, 0, 5], &[1, 2, 1, 5], &[1, 6, 4, 5]] {
            assert!(take(wrong).is_err(), "{wrong:?}");
        }
        take(&[1, 2, 4]).unwrap();
        assert!(take(&[0, 5]).is_err());
    }
}

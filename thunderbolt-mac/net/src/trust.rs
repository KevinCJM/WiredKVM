use crate::channel::{noise_error, read_record, write_record};
use crate::{denied, invalid, Channel};
use security_framework::os::macos::keychain::SecKeychain;
use sha2::{Digest, Sha256};
use snow::Builder;
use std::io;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const SERVICE: &str = "org.wiredkvm.thunderbolt.v1";
const NOISE: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const HANDSHAKE_TIME: Duration = Duration::from_secs(8);
const CONFIRM_TIME: Duration = Duration::from_secs(120);
const NOT_FOUND: i32 = -25300;
const DUPLICATE: i32 = -25299;
const READY: &[u8] = b"TBKVM/1 pinned";
const ACCEPT: &[u8] = b"TBKVM/1 confirmed";

trait Items: Send + Sync {
    fn get(&self, account: &str) -> io::Result<Option<[u8; 32]>>;
    /// Atomic insert. Return false when another caller already inserted this item.
    fn add(&self, account: &str, bytes: &[u8; 32]) -> io::Result<bool>;
}
struct Keychain;
impl Items for Keychain {
    fn get(&self, account: &str) -> io::Result<Option<[u8; 32]>> {
        let keychain = SecKeychain::default().map_err(io::Error::other)?;
        match keychain.find_generic_password(SERVICE, account) {
            Ok((item, _)) => Ok(Some(
                item.as_ref()
                    .try_into()
                    .map_err(|_| invalid("invalid Keychain item length"))?,
            )),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(io::Error::other(error)),
        }
    }
    fn add(&self, account: &str, bytes: &[u8; 32]) -> io::Result<bool> {
        let keychain = SecKeychain::default().map_err(io::Error::other)?;
        match keychain.add_generic_password(SERVICE, account, bytes) {
            Ok(()) => Ok(true),
            Err(error) if error.code() == DUPLICATE => Ok(false),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

#[derive(Clone)]
pub struct Trust {
    secret: Arc<Zeroizing<[u8; 32]>>,
    peer_account: String,
    items: Arc<dyn Items>,
}

fn random32() -> io::Result<[u8; 32]> {
    let mut value = [0; 32];
    getrandom::getrandom(&mut value)
        .map_err(|_| io::Error::other("OS random source unavailable"))?;
    Ok(value)
}

impl Trust {
    pub fn keychain(role: &str) -> io::Result<Self> {
        Self::load(role, Arc::new(Keychain))
    }
    fn load(role: &str, items: Arc<dyn Items>) -> io::Result<Self> {
        if role.is_empty()
            || role.len() > 32
            || !role.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(invalid("invalid local role"));
        }
        let local = format!("{role}.identity");
        let secret = match items.get(&local)? {
            Some(key) => Zeroizing::new(key),
            None => {
                let key = Zeroizing::new(random32()?);
                if items.add(&local, &key)? {
                    key
                } else {
                    Zeroizing::new(
                        items
                            .get(&local)?
                            .ok_or_else(|| invalid("identity disappeared"))?,
                    )
                }
            }
        };
        Ok(Self {
            secret: Arc::new(secret),
            peer_account: format!("{role}.peer"),
            items,
        })
    }

    pub fn is_paired(&self) -> io::Result<bool> {
        Ok(self.items.get(&self.peer_account)?.is_some())
    }

    pub fn client(&self, stream: TcpStream) -> io::Result<Channel> {
        self.open(stream, true, None::<fn(&str) -> bool>)
    }
    pub fn server(&self, stream: TcpStream) -> io::Result<Channel> {
        self.open(stream, false, None::<fn(&str) -> bool>)
    }
    pub fn pair_client(
        &self,
        stream: TcpStream,
        confirm: impl FnOnce(&str) -> bool,
    ) -> io::Result<Channel> {
        self.open(stream, true, Some(confirm))
    }
    pub fn pair_server(
        &self,
        stream: TcpStream,
        confirm: impl FnOnce(&str) -> bool,
    ) -> io::Result<Channel> {
        self.open(stream, false, Some(confirm))
    }

    fn open<F: FnOnce(&str) -> bool>(
        &self,
        mut stream: TcpStream,
        client: bool,
        confirm: Option<F>,
    ) -> io::Result<Channel> {
        let expected = self.items.get(&self.peer_account)?;
        if confirm.is_none() && expected.is_none() {
            return Err(denied("peer is not paired"));
        }
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(HANDSHAKE_TIME))?;
        let deadline = Instant::now() + HANDSHAKE_TIME;
        let prologue: &[u8] = if confirm.is_some() {
            b"TBKVM/1 pair mini-to-book"
        } else {
            b"TBKVM/1 pinned mini-to-book"
        };
        let builder = Builder::new(NOISE.parse().map_err(noise_error)?)
            .prologue(prologue)
            .local_private_key(&self.secret[..]);
        let mut handshake = if client {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(noise_error)?;
        let mut wire = Vec::new();
        let mut scratch = [0; 256];
        for step in 0..3 {
            if (step != 1) == client {
                let len = handshake
                    .write_message(&[], &mut scratch)
                    .map_err(noise_error)?;
                write_record(&mut stream, &scratch[..len])?;
            } else {
                read_record(&mut stream, 256, Some(deadline), &mut wire)?;
                if handshake
                    .read_message(&wire, &mut scratch)
                    .map_err(noise_error)?
                    != 0
                {
                    return Err(invalid("unexpected handshake payload"));
                }
            }
        }
        let remote: [u8; 32] = handshake
            .get_remote_static()
            .ok_or_else(|| invalid("missing peer identity"))?
            .try_into()
            .map_err(|_| invalid("invalid peer identity"))?;
        if expected.is_some_and(|p| p != remote) {
            return Err(denied("peer identity differs from Keychain pin"));
        }
        let binding = handshake.get_handshake_hash().to_vec();
        let mut channel = Channel::new(
            stream,
            handshake.into_transport_mode().map_err(noise_error)?,
        )?;
        if let Some(confirm) = confirm {
            let code = pair_code(&mut channel, &binding, client, deadline)?;
            let confirm_deadline = Instant::now() + CONFIRM_TIME;
            if !confirm(&code) || Instant::now() >= confirm_deadline {
                return Err(denied("pairing declined or expired"));
            }
            channel.send(ACCEPT)?;
            if channel
                .reader
                .recv_with_limit(ACCEPT.len(), Some(confirm_deadline))?
                != ACCEPT
            {
                return Err(denied("peer did not confirm"));
            }
            if !self.items.add(&self.peer_account, &remote)?
                && self.items.get(&self.peer_account)? != Some(remote)
            {
                return Err(denied("another peer is already paired"));
            }
        }
        // Both sides must verify their pin before any application data is accepted.
        channel.send(READY)?;
        if channel
            .reader
            .recv_with_limit(READY.len(), Some(Instant::now() + HANDSHAKE_TIME))?
            != READY
        {
            return Err(denied("peer pin acknowledgment failed"));
        }
        channel.finish_handshake()?;
        Ok(channel)
    }
}

fn hash_parts(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

fn pair_code(
    channel: &mut Channel,
    binding: &[u8],
    client: bool,
    deadline: Instant,
) -> io::Result<String> {
    // Commit to both random contributions before either is opened. Bind the
    // commitments to direction and transcript, including both static identities.
    let nonce = random32()?;
    let commit = |direction: bool, n: &[u8]| {
        hash_parts(&[b"TBKVM/1 commitment", binding, &[u8::from(direction)], n])
    };
    channel.send(&commit(client, &nonce))?;
    let peer_commit = channel.reader.recv_with_limit(32, Some(deadline))?;
    if peer_commit.len() != 32 {
        return Err(invalid("invalid pairing commitment"));
    }
    channel.send(&nonce)?;
    let other = channel.reader.recv_with_limit(32, Some(deadline))?;
    if other.len() != 32 || commit(!client, &other).as_slice() != peer_commit {
        return Err(denied("pairing commitment mismatch"));
    }
    let (a, b) = if client {
        (nonce.as_slice(), other.as_slice())
    } else {
        (other.as_slice(), nonce.as_slice())
    };
    let sas = hash_parts(&[b"TBKVM/1 confirmation", binding, a, b]);
    let value = u64::from_be_bytes(sas[..8].try_into().unwrap()) % 1_000_000;
    Ok(format!("{value:06}"))
}

#[cfg(any(test, feature = "test-support"))]
mod test_support {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, [u8; 32]>>);
    impl Items for Memory {
        fn get(&self, key: &str) -> io::Result<Option<[u8; 32]>> {
            Ok(self.0.lock().unwrap().get(key).copied())
        }
        fn add(&self, key: &str, value: &[u8; 32]) -> io::Result<bool> {
            let mut store = self.0.lock().unwrap();
            if store.contains_key(key) {
                return Ok(false);
            }
            store.insert(key.to_owned(), *value);
            Ok(true)
        }
    }

    impl Trust {
        /// Private in-memory identity and peer pins for integration fixtures.
        /// Clones share the same pins across pairing, parallel channels and reconnects.
        pub fn ephemeral(role: &str) -> io::Result<Self> {
            Self::load(role, Arc::new(Memory::default()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;
    fn pair_sockets() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let b = listener.accept().unwrap().0;
        (a, b)
    }
    fn store() -> Trust {
        Trust::ephemeral("test").unwrap()
    }

    #[test]
    fn approved_pair_then_reconnect_duplex_fragmentation_and_wrong_peer() {
        let a = store();
        let b = store();
        let (sa, sb) = pair_sockets();
        thread::scope(|scope| {
            let left = scope.spawn(|| {
                let mut code = String::new();
                let mut channel = a
                    .pair_client(sa, |c| {
                        code = c.to_string();
                        true
                    })
                    .unwrap();
                channel.send(b"encrypted ping").unwrap();
                assert_eq!(channel.recv().unwrap(), b"encrypted pong");
                code
            });
            let mut code = String::new();
            let mut channel = b
                .pair_server(sb, |c| {
                    code = c.to_string();
                    true
                })
                .unwrap();
            assert_eq!(channel.recv().unwrap(), b"encrypted ping");
            channel.send(b"encrypted pong").unwrap();
            assert_eq!(code.len(), 6);
            assert_eq!(left.join().unwrap(), code);
        });
        assert!(a.is_paired().unwrap() && b.is_paired().unwrap());
        let (sa, sb) = pair_sockets();
        let wire = sa.try_clone().unwrap();
        thread::scope(|scope| {
            let left = scope.spawn(|| a.client(sa).unwrap());
            let (mut br, mut bw) = b.server(sb).unwrap().split();
            let (mut ar, mut aw) = left.join().unwrap().split();
            let msg = vec![0x39; 600_017];
            let expected = msg.clone();
            let receiver = scope.spawn(move || {
                assert_eq!(br.recv().unwrap(), expected);
                bw.send(b"ok").unwrap();
                assert!(br.recv().is_err()); // corrupt record must close the stream
            });
            aw.send(&msg).unwrap();
            assert_eq!(ar.recv().unwrap(), b"ok");
            let mut wire = wire;
            write_record(&mut wire, &[0; 32]).unwrap();
            receiver.join().unwrap();
        });
        // Another identity cannot replace an established pin, even if the
        // caller opened a manual pairing window.
        let outsider = store();
        let (sa, sb) = pair_sockets();
        thread::scope(|scope| {
            let left = scope.spawn(|| outsider.pair_client(sa, |_| true).is_err());
            assert!(b
                .pair_server(sb, |_| panic!("must reject before asking"))
                .is_err());
            assert!(left.join().unwrap());
        });
        assert!(!outsider.is_paired().unwrap());
    }

    #[test]
    fn negative_confirmation_never_pins_either_peer() {
        let a = store();
        let b = store();
        let (sa, sb) = pair_sockets();
        thread::scope(|scope| {
            let left = scope.spawn(|| a.pair_client(sa, |_| false).is_err());
            assert!(b.pair_server(sb, |_| true).is_err());
            assert!(left.join().unwrap());
        });
        assert!(!a.is_paired().unwrap() && !b.is_paired().unwrap());
        let (sa, _) = pair_sockets();
        assert!(a.client(sa).is_err());
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "paired_benchmark.rs"]
mod paired_benchmark;

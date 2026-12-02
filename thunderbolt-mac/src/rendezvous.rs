// Both families stay armed until one control socket is selected. Authentication
// starts after selection; discovery never races two pairing dialogs.
use crate::{err, BULK_PORT, CONTROL_PORT, SECOND};
use std::{
    io,
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::fd::{AsRawFd, RawFd},
    time::{Duration, Instant},
};
use tb_net::{discover_direct, Link, V6Link};

const FAST: Duration = Duration::from_millis(250);
const RAPID_WINDOW: Duration = Duration::from_secs(8);

pub struct Retry {
    started: Instant,
}
impl Retry {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
    pub fn next_delay(&self) -> Duration {
        if self.started.elapsed() < RAPID_WINDOW {
            FAST
        } else {
            SECOND
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Cable {
    V6(V6Link),
    V4(Link),
}

pub fn discover() -> io::Result<Vec<Cable>> {
    let (v6, v4) = discover_direct()?;
    let cables = v6
        .map(Cable::V6)
        .into_iter()
        .chain(v4.map(Cable::V4))
        .collect::<Vec<_>>();
    if cables.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "等待有线接口取得地址",
        ));
    }
    Ok(cables)
}

impl Cable {
    pub fn validate(&self) -> io::Result<()> {
        match self {
            Self::V6(l) => l.validate(),
            Self::V4(l) => l.validate(),
        }
    }

    fn listen(&self, port: u16) -> io::Result<TcpListener> {
        let listener = match self {
            Self::V6(l) => l.listen(port)?,
            Self::V4(l) => l.listen(port)?,
        };
        listener.set_nonblocking(true)?;
        Ok(listener)
    }

    fn accept(&self, listener: &TcpListener) -> io::Result<TcpStream> {
        let stream = match self {
            Self::V6(l) => l.accept(listener)?,
            Self::V4(l) => l.accept(listener)?,
        };
        stream.set_nonblocking(false)?;
        Ok(stream)
    }

    fn advertise(&self) -> io::Result<()> {
        match self {
            Self::V6(l) => l.advertise(CONTROL_PORT),
            Self::V4(l) => l.advertise(CONTROL_PORT),
        }
    }

    fn connect(&self, peer: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
        match (self, peer) {
            (Self::V6(l), SocketAddr::V6(a)) => l.connect(a, timeout),
            (Self::V4(l), SocketAddr::V4(a)) => l.connect(a, timeout),
            _ => Err(err("discovery family changed")),
        }
    }

    pub fn bulk(&self, peer: SocketAddr, listener: Option<TcpListener>) -> io::Result<TcpStream> {
        let Some(listener) = listener else {
            return self.connect(peer, Duration::from_secs(4));
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if wait_readable([listener.as_raw_fd()], remaining.min(SECOND))?[0] {
                match self.accept(&listener) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                    result => return result,
                }
            }
            self.validate()?;
        }
    }
}

enum Waiting {
    Book {
        control: TcpListener,
        bulk: TcpListener,
    },
    Mini(UdpSocket),
}
impl Waiting {
    fn open(link: &Cable, book: bool) -> io::Result<Self> {
        if book {
            let listeners = Self::Book {
                control: link.listen(CONTROL_PORT)?,
                bulk: link.listen(BULK_PORT)?,
            };
            link.advertise()?; // Announce a late-added family immediately.
            return Ok(listeners);
        }
        let s = match link {
            Cable::V6(l) => l.discovery_socket()?,
            Cable::V4(l) => l.discovery_socket()?,
        };
        s.set_nonblocking(true)?;
        Ok(Self::Mini(s))
    }
    fn fd(&self) -> RawFd {
        match self {
            Self::Book { control, .. } => control.as_raw_fd(),
            Self::Mini(s) => s.as_raw_fd(),
        }
    }
    fn control(&self, link: &Cable) -> io::Result<Option<TcpStream>> {
        match self {
            Self::Book { control, .. } => link.accept(control).map(Some),
            Self::Mini(socket) => {
                let peer = match link {
                    Cable::V6(l) => l.recv_advert(socket)?.map(SocketAddr::V6),
                    Cable::V4(l) => l.recv_advert(socket)?.map(SocketAddr::V4),
                };
                peer.map(|addr| link.connect(addr, Duration::from_millis(650)))
                    .transpose()
            }
        }
    }
}

fn wait_readable(fds: impl IntoIterator<Item = RawFd>, timeout: Duration) -> io::Result<Vec<bool>> {
    let mut interests: Vec<_> = fds
        .into_iter()
        .map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let ms = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
    // All descriptors are owned by this thread for the duration of poll.
    let n = unsafe { libc::poll(interests.as_mut_ptr(), interests.len() as _, ms) };
    if n < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
        return Ok(vec![false; interests.len()]);
    }
    Ok(interests.into_iter().map(|p| p.revents != 0).collect())
}

// Keep existing memberships/listeners through inventory refreshes. In
// particular, discovering IPv4 later must not close a working IPv6 socket.
fn refresh_slots<K: PartialEq, W>(
    slots: &mut Vec<(K, W)>,
    links: Vec<K>,
    mut open: impl FnMut(&K) -> io::Result<W>,
) -> io::Result<()> {
    slots.retain(|(link, _)| links.contains(link));
    let mut last_error = None;
    for link in links {
        if !slots.iter().any(|(active, _)| *active == link) {
            match open(&link) {
                Ok(w) => slots.push((link, w)),
                Err(e) => last_error = Some(e),
            }
        }
    }
    if slots.is_empty() {
        return Err(last_error.unwrap_or_else(|| err("有线接口已断开")));
    }
    Ok(())
}

pub fn wait_for_control(
    book: bool,
    initial: Vec<Cable>,
) -> io::Result<(Cable, TcpStream, Option<TcpListener>)> {
    let cadence = Retry::new();
    let mut slots = Vec::with_capacity(2);
    let open = |link: &Cable| Waiting::open(link, book);
    refresh_slots(&mut slots, initial, open)?;
    let mut announce = Instant::now() + cadence.next_delay();
    let mut rescan = Instant::now() + SECOND;
    loop {
        if Instant::now() >= rescan {
            refresh_slots(&mut slots, discover()?, open)?;
            rescan = Instant::now() + SECOND;
        }
        if book && Instant::now() >= announce {
            let mut error = None;
            slots.retain(|(l, _)| match l.advertise() {
                Ok(()) => true,
                Err(e) => {
                    error = Some(e);
                    false
                }
            });
            if slots.is_empty() {
                return Err(error.unwrap_or_else(|| err("有线接口已断开")));
            }
            announce = Instant::now() + cadence.next_delay();
        }
        let deadline = if book { announce.min(rescan) } else { rescan };
        let ready = wait_readable(
            slots.iter().map(|(_, w)| w.fd()),
            deadline.saturating_duration_since(Instant::now()),
        )?;
        let mut failed = Vec::new();
        for (i, ((link, w), readable)) in slots.iter().zip(ready).enumerate() {
            if !readable {
                continue;
            }
            match w.control(link) {
                Ok(Some(control)) => {
                    let (link, w) = slots.swap_remove(i);
                    let bulk = match w {
                        Waiting::Book { bulk, .. } => Some(bulk),
                        Waiting::Mini(_) => None,
                    };
                    return Ok((link, control, bulk));
                }
                Ok(None) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => failed.push((i, e)),
            }
        }
        // One family losing carrier or a stale advertisement cannot starve
        // the other family. Its replacement is opened on the next inventory.
        for (i, e) in failed.into_iter().rev() {
            slots.remove(i);
            if slots.is_empty() {
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_family_stays_listening_as_legacy_family_appears_and_readdresses() {
        let mut n = 0usize;
        let mut open = |_: &&str| {
            n += 1;
            Ok(n)
        };
        let mut slots = Vec::new();
        refresh_slots(&mut slots, vec!["v6"], &mut open).unwrap();
        refresh_slots(&mut slots, vec!["v6", "old-v4"], &mut open).unwrap();
        assert_eq!(slots, [("v6", 1), ("old-v4", 2)]);
        refresh_slots(&mut slots, vec!["v6", "new-v4"], &mut open).unwrap();
        assert_eq!(slots, [("v6", 1), ("new-v4", 3)]);
        refresh_slots(&mut slots, vec!["new-v4"], &mut open).unwrap();
        assert_eq!(slots, [("new-v4", 3)]);
        assert!(refresh_slots(&mut slots, vec![], open).is_err());
    }

    #[test]
    fn one_family_error_does_not_remove_other_family_and_retry_can_succeed() {
        let mut slots = vec![(4, ())];
        refresh_slots(&mut slots, vec![6, 4], |_| Err(err("temporarily unusable"))).unwrap();
        assert_eq!(slots, [(4, ())]);
        refresh_slots(&mut slots, vec![6, 4], |_| Ok(())).unwrap();
        assert_eq!(slots, [(4, ()), (6, ())]);
    }

    #[test]
    fn wait_reports_ready_family_even_when_another_has_no_traffic() {
        use std::{io::Write, os::unix::net::UnixStream};
        let (a, mut send_a) = UnixStream::pair().unwrap();
        let (b, mut send_b) = UnixStream::pair().unwrap();
        let sockets = [a.as_raw_fd(), b.as_raw_fd()];
        send_b.write_all(b"x").unwrap();
        assert_eq!(wait_readable(sockets, SECOND).unwrap(), [false, true]);
        send_a.write_all(b"x").unwrap();
        assert_eq!(wait_readable(sockets, SECOND).unwrap(), [true, true]);
    }
}

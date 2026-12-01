use crate::{denied, invalid};
use std::collections::HashSet;
use std::ffi::CString;
use std::io;
use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::Command;
use std::time::{Duration, Instant};

// Administratively scoped multicast; no DNS, routing or default-interface fallback.
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 84, 66);
const DISCOVERY_PORT: u16 = 48167;
const ADVERT: &[u8] = b"TBKVM/1 book ";

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Link {
    pub name: String,
    pub index: u32,
    pub ip: Ipv4Addr,
    mask: Ipv4Addr,
}

fn system_output(path: &str, args: &[&str]) -> io::Result<String> {
    let output = Command::new(path).args(args).env("LC_ALL", "C").output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{path} failed: {}",
            output.status
        )));
    }
    String::from_utf8(output.stdout).map_err(|_| invalid("invalid network inventory"))
}

fn physical_ports(registry: &str) -> HashSet<&str> {
    registry
        .lines()
        .filter_map(|line| {
            line.trim_start_matches([' ', '\t', '|'])
                .strip_prefix("\"BSD Name\" = \"")?
                .strip_suffix('"')
        })
        .collect()
}

fn eligible_links(registry: &str, interfaces: &str) -> Vec<(String, Ipv4Addr, Ipv4Addr)> {
    let ports = physical_ports(registry);
    let mut links = Vec::new();
    for block in interfaces
        .split_inclusive('\n')
        .fold(Vec::<String>::new(), |mut blocks, line| {
            if !line.starts_with(char::is_whitespace) {
                blocks.push(String::new());
            }
            if let Some(block) = blocks.last_mut() {
                block.push_str(line);
            }
            blocks
        })
    {
        let Some((name, _)) = block.split_once(':') else {
            continue;
        };
        let members: Vec<_> = block
            .lines()
            .filter_map(|l| l.trim().strip_prefix("member: ")?.split_whitespace().next())
            .collect();
        let thunderbolt = ports.contains(name)
            || (name.starts_with("bridge")
                && !members.is_empty()
                && members.iter().all(|m| ports.contains(m)));
        if !thunderbolt || !block.lines().any(|l| l.trim() == "status: active") {
            continue;
        }
        for line in block.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() < 4 || fields[0] != "inet" || fields[2] != "netmask" {
                continue;
            }
            if let (Ok(ip), Ok(mask)) = (
                fields[1].parse::<Ipv4Addr>(),
                u32::from_str_radix(fields[3].trim_start_matches("0x"), 16),
            ) {
                if mask != 0 && !ip.is_unspecified() && !ip.is_loopback() {
                    links.push((name.to_owned(), ip, Ipv4Addr::from(mask)));
                }
            }
        }
    }
    links
}

fn sockaddr(addr: SocketAddrV4) -> libc::sockaddr_in {
    libc::sockaddr_in {
        sin_len: size_of::<libc::sockaddr_in>() as u8,
        sin_family: libc::AF_INET as u8,
        sin_port: addr.port().to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(addr.ip().octets()),
        },
        sin_zero: [0; 8],
    }
}

fn check(value: libc::c_int) -> io::Result<libc::c_int> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}
fn option<T>(fd: RawFd, level: i32, key: i32, value: &T) -> io::Result<()> {
    check(unsafe {
        libc::setsockopt(
            fd,
            level,
            key,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as _,
        )
    })
    .map(|_| ())
}

impl Link {
    pub fn discover(requested: Option<&str>) -> io::Result<Self> {
        let registry = system_output(
            "/usr/sbin/ioreg",
            &[
                "-r",
                "-c",
                "AppleThunderboltIPPort",
                "-d",
                "2",
                "-l",
                "-w",
                "0",
            ],
        )?;
        let interfaces = system_output("/sbin/ifconfig", &["-a"])?;
        let mut candidates = eligible_links(&registry, &interfaces);
        candidates.retain(|(name, _, _)| requested.is_none_or(|x| x == name));
        candidates.sort_by_key(|(name, ip, _)| {
            (
                !name.starts_with("bridge"),
                ip.is_link_local(),
                name.clone(),
                *ip,
            )
        });
        let (name, ip, mask) = candidates.into_iter().next().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "no active Thunderbolt IP interface with an IPv4 address",
            )
        })?;
        let cname = CString::new(name.as_str()).map_err(|_| invalid("invalid interface name"))?;
        let index = unsafe { libc::if_nametoindex(cname.as_ptr()) };
        if index == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            name,
            ip,
            index,
            mask,
        })
    }

    /// Recheck interface identity, address and all bridge members on link changes.
    pub fn validate(&self) -> io::Result<()> {
        let current = Self::discover(Some(&self.name))?;
        if current.index != self.index || current.ip != self.ip || current.mask != self.mask {
            return Err(denied("Thunderbolt link changed"));
        }
        Ok(())
    }

    fn peer_allowed(&self, ip: Ipv4Addr) -> bool {
        let mask = u32::from(self.mask);
        let local = u32::from(self.ip);
        let peer = u32::from(ip);
        peer & mask == local & mask
            && ip != self.ip
            && !ip.is_multicast()
            && !ip.is_loopback()
            && !ip.is_unspecified()
            && (mask.count_ones() >= 31 || (peer & !mask != 0 && peer & !mask != !mask))
    }

    fn socket(&self, kind: i32, local: SocketAddrV4, reuse: bool) -> io::Result<OwnedFd> {
        let fd = unsafe { OwnedFd::from_raw_fd(check(libc::socket(libc::AF_INET, kind, 0))?) };
        let raw = fd.as_raw_fd();
        check(unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) })?;
        option(raw, libc::IPPROTO_IP, libc::IP_BOUND_IF, &self.index)?;
        if reuse {
            option(raw, libc::SOL_SOCKET, libc::SO_REUSEADDR, &1i32)?;
        }
        let address = sockaddr(local);
        check(unsafe {
            libc::bind(
                raw,
                std::ptr::from_ref(&address).cast(),
                address.sin_len as _,
            )
        })?;
        Ok(fd)
    }

    pub fn listen(&self, port: u16) -> io::Result<TcpListener> {
        self.validate()?;
        let fd = self.socket(libc::SOCK_STREAM, SocketAddrV4::new(self.ip, port), true)?;
        check(unsafe { libc::listen(fd.as_raw_fd(), 8) })?;
        Ok(TcpListener::from(fd))
    }

    pub fn accept(&self, listener: &TcpListener) -> io::Result<TcpStream> {
        let (stream, peer) = listener.accept()?;
        if stream.local_addr()?.ip() != self.ip
            || !matches!(peer, SocketAddr::V4(p) if self.peer_allowed(*p.ip()))
        {
            return Err(denied("peer is outside the Thunderbolt subnet"));
        }
        self.validate()?;
        option(
            stream.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_BOUND_IF,
            &self.index,
        )?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    pub fn connect(&self, peer: SocketAddrV4, timeout: Duration) -> io::Result<TcpStream> {
        if timeout.is_zero() || !self.peer_allowed(*peer.ip()) || peer.port() == 0 {
            return Err(denied("invalid Thunderbolt peer"));
        }
        self.validate()?;
        let fd = self.socket(libc::SOCK_STREAM, SocketAddrV4::new(self.ip, 0), false)?;
        let stream = TcpStream::from(fd);
        stream.set_nonblocking(true)?;
        let address = sockaddr(peer);
        let raw = stream.as_raw_fd();
        if let Err(e) = check(unsafe {
            libc::connect(
                raw,
                std::ptr::from_ref(&address).cast(),
                address.sin_len as _,
            )
        }) {
            if e.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(e);
            }
            let mut pollfd = libc::pollfd {
                fd: raw,
                events: libc::POLLOUT,
                revents: 0,
            };
            let start = Instant::now();
            loop {
                let left = timeout.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
                match check(unsafe { libc::poll(&mut pollfd, 1, ms) }) {
                    Ok(0) => continue,
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            if let Some(e) = stream.take_error()? {
                return Err(e);
            }
        }
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    pub fn advertise(&self, port: u16) -> io::Result<()> {
        if port == 0 {
            return Err(invalid("invalid advertised port"));
        }
        self.validate()?;
        let fd = self.socket(libc::SOCK_DGRAM, SocketAddrV4::new(self.ip, 0), false)?;
        option(
            fd.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &sockaddr(SocketAddrV4::new(self.ip, 0)).sin_addr,
        )?;
        let socket = UdpSocket::from(fd);
        socket.set_multicast_ttl_v4(1)?;
        socket.set_multicast_loop_v4(false)?;
        let mut bytes = ADVERT.to_vec();
        bytes.extend_from_slice(&port.to_be_bytes());
        socket.send_to(&bytes, SocketAddrV4::new(GROUP, DISCOVERY_PORT))?;
        Ok(())
    }

    pub fn discover_peer(&self, timeout: Duration) -> io::Result<SocketAddrV4> {
        self.validate()?;
        let socket = UdpSocket::from(self.socket(
            libc::SOCK_DGRAM,
            SocketAddrV4::new(GROUP, DISCOVERY_PORT),
            true,
        )?);
        socket.join_multicast_v4(&GROUP, &self.ip)?;
        let start = Instant::now();
        let mut bytes = [0; 64];
        loop {
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            socket.set_read_timeout(Some(left))?;
            let (count, source) = socket.recv_from(&mut bytes)?;
            let SocketAddr::V4(source) = source else {
                continue;
            };
            if count == ADVERT.len() + 2
                && bytes.starts_with(ADVERT)
                && self.peer_allowed(*source.ip())
            {
                let port = u16::from_be_bytes(bytes[ADVERT.len()..count].try_into().unwrap());
                if port != 0 {
                    return Ok(SocketAddrV4::new(*source.ip(), port));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_multicast_stays_on_loopback() {
        let link = Link {
            name: "lo0".into(),
            ip: Ipv4Addr::LOCALHOST,
            index: unsafe { libc::if_nametoindex(c"lo0".as_ptr()) },
            mask: Ipv4Addr::new(255, 0, 0, 0),
        };
        let receiver = UdpSocket::from(
            link.socket(libc::SOCK_DGRAM, SocketAddrV4::new(GROUP, 0), false)
                .unwrap(),
        );
        receiver.join_multicast_v4(&GROUP, &link.ip).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let sender = UdpSocket::from(
            link.socket(libc::SOCK_DGRAM, SocketAddrV4::new(link.ip, 0), false)
                .unwrap(),
        );
        option(
            sender.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &sockaddr(SocketAddrV4::new(link.ip, 0)).sin_addr,
        )
        .unwrap();
        sender.set_multicast_ttl_v4(0).unwrap();
        sender.set_multicast_loop_v4(true).unwrap();
        sender
            .send_to(ADVERT, receiver.local_addr().unwrap())
            .unwrap();
        let mut packet = [0; 64];
        let (n, source) = receiver.recv_from(&mut packet).unwrap();
        assert_eq!(&packet[..n], ADVERT);
        assert_eq!(source.ip(), link.ip);
    }

    #[test]
    fn bridge_only_with_pure_thunderbolt_members() {
        let ports = "\"BSD Name\" = \"en2\"\n\"BSD Name\" = \"en3\"";
        let bridge="bridge0: flags=\n\tstatus: active\n\tmember: en2 flags=\n\tmember: en3 flags=\n\tinet 169.254.8.9 netmask 0xffff0000\n";
        assert_eq!(eligible_links(ports, bridge).len(), 1);
        assert!(eligible_links(ports, &bridge.replace("member: en3", "member: en0")).is_empty());
        assert!(
            eligible_links(ports, &bridge.replace("status: active", "status: inactive")).is_empty()
        );
        assert!(eligible_links(
            ports,
            "en0: flags=\n\tstatus: active\n\tinet 192.168.0.23 netmask 0xffffff00\n"
        )
        .is_empty());
    }
}

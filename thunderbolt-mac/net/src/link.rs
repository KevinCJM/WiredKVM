use crate::{denied, invalid};
use std::collections::HashSet;
use std::ffi::CString;
use std::io;
use std::mem::size_of;
use std::net::{
    Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream, UdpSocket,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::Command;
use std::time::{Duration, Instant};

// Administratively scoped multicast; no DNS, routing or default-interface fallback.
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 84, 66);
// Transient group with link-local scope and one-hop multicast.
const GROUP6: Ipv6Addr = Ipv6Addr::new(0xff12, 0, 0, 0, 0, 0, 0x574b, 0x564d);
const DISCOVERY_PORT: u16 = 48167;
const ADVERT: &[u8] = b"TBKVM/1 book ";

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Link {
    pub name: String,
    pub index: u32,
    pub ip: Ipv4Addr,
    mask: Ipv4Addr,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct V6Link {
    pub name: String,
    pub index: u32,
    pub ip: Ipv6Addr,
}

#[derive(Default)]
struct Candidates {
    v4: Vec<(String, Ipv4Addr, Ipv4Addr)>,
    v6: Vec<(String, Ipv6Addr, u32)>,
}

// Darwin can embed a 16-bit zone in link-local addresses. Accept only the
// expected interface and normalize the address before comparison or reuse.
fn scoped_unicast(ip: Ipv6Addr, zone: u32, index: u32) -> Option<Ipv6Addr> {
    if index == 0 || (zone != 0 && zone != index) || !ip.is_unicast_link_local() {
        return None;
    }
    let mut bytes = ip.octets();
    let embedded = u32::from(u16::from_be_bytes([bytes[2], bytes[3]]));
    if (embedded == 0 && zone == 0) || (embedded != 0 && embedded != index) {
        return None;
    }
    bytes[2..4].fill(0);
    Some(Ipv6Addr::from(bytes))
}

fn ipv6_candidate(name: &str, fields: &[&str]) -> Option<(Ipv6Addr, u32)> {
    if fields.iter().any(|f| {
        matches!(
            *f,
            "tentative" | "duplicated" | "detached" | "deprecated" | "optimistic"
        )
    }) {
        return None;
    }
    let (ip, zone) = fields.get(1)?.split_once('%')?;
    if zone != name {
        return None;
    }
    let scope = fields.windows(2).find(|w| w[0] == "scopeid")?[1].strip_prefix("0x")?;
    let index = u32::from_str_radix(scope, 16).ok()?;
    Some((scoped_unicast(ip.parse().ok()?, index, index)?, index))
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

#[derive(Default)]
struct DirectPorts<'a> {
    thunderbolt: HashSet<&'a str>,
    usb: HashSet<&'a str>,
}

struct Service<'a> {
    indent: usize,
    name: &'a str,
    class: &'a str,
    apple_vendor: bool,
    mac_product: bool,
}

fn physical_ports(registry: &str) -> DirectPorts<'_> {
    let mut ports = DirectPorts::default();
    let mut path: Vec<Service> = Vec::new();
    for line in registry.lines() {
        let content = line.trim_start_matches([' ', '|', '\t']);
        let Some(header) = content.strip_prefix("+-o ") else {
            if let Some(node) = path.last_mut() {
                if content == "\"idVendor\" = 1452" {
                    node.apple_vendor = true;
                } else if let Some(value) = content.strip_prefix("\"USB Product Name\" = ") {
                    node.mac_product = matches!(
                        value,
                        "\"MacBook Pro\""
                            | "\"MacBook Air\""
                            | "\"MacBook\""
                            | "\"Mac mini\""
                            | "\"Mac Studio\""
                            | "\"Mac Pro\""
                            | "\"iMac\""
                            | "\"iMac Pro\""
                    );
                }
            }
            continue;
        };
        let indent = line.len() - content.len();
        while path.last().is_some_and(|p| p.indent >= indent) {
            path.pop();
        }
        let Some((name, detail)) = header.split_once("  <class ") else {
            continue;
        };
        let class = detail.split(',').next().unwrap_or_default();
        if class == "IOEthernetInterface"
            && name
                .strip_prefix("en")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            match path.as_slice() {
                [.., port] if port.class == "AppleThunderboltIPPort" => {
                    ports.thunderbolt.insert(name);
                }
                [.., interface, port]
                    if interface.class == "IOUSBDeviceInterface"
                        && interface.name.split('@').next() == Some("AppleUSBNCMData")
                        && port.class == "AppleUSBDeviceNCMData" =>
                {
                    ports.usb.insert(name);
                }
                _ if mac_usb_host_interface(&path) => {
                    ports.usb.insert(name);
                }
                _ => {}
            }
        }
        path.push(Service {
            indent,
            name,
            class,
            apple_vendor: false,
            mac_product: false,
        });
    }
    ports
}

fn mac_usb_host_interface(path: &[Service<'_>]) -> bool {
    // A generic NCM driver also matches docks, modems and Ethernet adapters.
    // Require the actual USB device owning the public function on this Mac-to-Mac cable.
    let Some(index) = path
        .iter()
        .rposition(|node| node.class == "IOUSBHostInterface")
    else {
        return false;
    };
    let [.., device] = &path[..index] else {
        return false;
    };
    let [interface, driver, ..] = &path[index..] else {
        return false;
    };
    device.apple_vendor
        && device.mac_product
        && matches!(interface.name.rsplit_once('@'), Some((_, "0" | "1")))
        && matches!(driver.class, "AppleUSBNCMControl" | "AppleUSBNCMData")
}

fn eligible_links(registry: &str, interfaces: &str) -> Candidates {
    let ports = physical_ports(registry);
    let mut links = Candidates::default();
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
        let direct = ports.usb.contains(name)
            || ports.thunderbolt.contains(name)
            || (name.starts_with("bridge")
                && !members.is_empty()
                && members.iter().all(|m| ports.thunderbolt.contains(m)));
        if !direct || !block.lines().any(|l| l.trim() == "status: active") {
            continue;
        }
        for line in block.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.first() == Some(&"inet6") {
                if let Some((ip, index)) = ipv6_candidate(name, &fields) {
                    links.v6.push((name.to_owned(), ip, index));
                }
                continue;
            }
            if fields.len() < 4 || fields[0] != "inet" || fields[2] != "netmask" {
                continue;
            }
            if let (Ok(ip), Ok(mask)) = (
                fields[1].parse::<Ipv4Addr>(),
                u32::from_str_radix(fields[3].trim_start_matches("0x"), 16),
            ) {
                if mask != 0 && !ip.is_unspecified() && !ip.is_loopback() {
                    links.v4.push((name.to_owned(), ip, Ipv4Addr::from(mask)));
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

fn inventory() -> io::Result<Candidates> {
    let registry = system_output(
        "/usr/sbin/ioreg",
        &["-p", "IOService", "-w", "0", "-c", "IOUSBHostDevice"],
    )?;
    let interfaces = system_output("/sbin/ifconfig", &["-a"])?;
    Ok(eligible_links(&registry, &interfaces))
}

fn interface_index(name: &str) -> io::Result<u32> {
    let cname = CString::new(name).map_err(|_| invalid("invalid interface name"))?;
    let index = unsafe { libc::if_nametoindex(cname.as_ptr()) };
    if index == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(index)
}

impl Candidates {
    fn ipv4(&mut self, requested: Option<&str>) -> io::Result<Option<Link>> {
        self.v4
            .retain(|(name, _, _)| requested.is_none_or(|x| x == name));
        self.v4.sort_by_key(|(name, ip, _)| {
            (
                !name.starts_with("bridge"),
                ip.is_link_local(),
                name.clone(),
                *ip,
            )
        });
        let Some((name, ip, mask)) = self.v4.drain(..).next() else {
            return Ok(None);
        };
        Ok(Some(Link {
            index: interface_index(&name)?,
            name,
            ip,
            mask,
        }))
    }
    fn ipv6(&mut self, requested: Option<&str>) -> io::Result<Option<V6Link>> {
        self.v6
            .retain(|(name, _, _)| requested.is_none_or(|x| x == name));
        self.v6
            .sort_by_key(|(name, ip, _)| (!name.starts_with("bridge"), name.clone(), *ip));
        for (name, ip, index) in self.v6.drain(..) {
            if interface_index(&name)? == index {
                return Ok(Some(V6Link { name, ip, index }));
            }
        }
        Ok(None)
    }
}

/// Inspect both address families in the same physical/interface inventory.
pub fn discover_direct() -> io::Result<(Option<V6Link>, Option<Link>)> {
    let mut candidates = inventory()?;
    Ok((candidates.ipv6(None)?, candidates.ipv4(None)?))
}

impl Link {
    pub fn discover(requested: Option<&str>) -> io::Result<Self> {
        inventory()?.ipv4(requested)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "no active Thunderbolt or Mac-to-Mac USB network interface with an IPv4 address",
            )
        })
    }

    /// Recheck interface identity, address and all bridge members on link changes.
    pub fn validate(&self) -> io::Result<()> {
        let current = Self::discover(Some(&self.name))?;
        if current.index != self.index || current.ip != self.ip || current.mask != self.mask {
            return Err(denied("direct cable link changed"));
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
        bound_socket(kind, local.into(), self.index, reuse)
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
            return Err(denied("peer is outside the direct cable subnet"));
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
            return Err(denied("invalid direct cable peer"));
        }
        self.validate()?;
        let fd = self.socket(libc::SOCK_STREAM, SocketAddrV4::new(self.ip, 0), false)?;
        connect_bound(fd, peer.into(), timeout)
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

    pub fn discovery_socket(&self) -> io::Result<UdpSocket> {
        self.validate()?;
        let socket = UdpSocket::from(self.socket(
            libc::SOCK_DGRAM,
            SocketAddrV4::new(GROUP, DISCOVERY_PORT),
            true,
        )?);
        socket.join_multicast_v4(&GROUP, &self.ip)?;
        Ok(socket)
    }

    pub fn recv_advert(&self, socket: &UdpSocket) -> io::Result<Option<SocketAddrV4>> {
        let mut bytes = [0; 64];
        let (count, source) = socket.recv_from(&mut bytes)?;
        let SocketAddr::V4(source) = source else {
            return Ok(None);
        };
        Ok(advertised_port(&bytes[..count])
            .filter(|_| self.peer_allowed(*source.ip()))
            .map(|port| SocketAddrV4::new(*source.ip(), port)))
    }

    pub fn discover_peer(&self, timeout: Duration) -> io::Result<SocketAddrV4> {
        await_advert(self.discovery_socket()?, timeout, |s| self.recv_advert(s))
    }
}

// Create sockaddr values at the point of the system call so their backing
// storage cannot go out of scope while the kernel is using it.
fn with_address<T>(
    addr: SocketAddr,
    f: impl FnOnce(*const libc::sockaddr, libc::socklen_t) -> T,
) -> T {
    match addr {
        SocketAddr::V4(a) => {
            let raw = sockaddr(a);
            f(std::ptr::from_ref(&raw).cast(), raw.sin_len.into())
        }
        SocketAddr::V6(a) => {
            let raw = libc::sockaddr_in6 {
                sin6_len: size_of::<libc::sockaddr_in6>() as u8,
                sin6_family: libc::AF_INET6 as u8,
                sin6_port: a.port().to_be(),
                sin6_flowinfo: 0,
                sin6_addr: libc::in6_addr {
                    s6_addr: a.ip().octets(),
                },
                sin6_scope_id: a.scope_id(),
            };
            f(std::ptr::from_ref(&raw).cast(), raw.sin6_len.into())
        }
    }
}

fn bound_socket(kind: i32, local: SocketAddr, index: u32, reuse: bool) -> io::Result<OwnedFd> {
    let family = if local.is_ipv6() {
        libc::AF_INET6
    } else {
        libc::AF_INET
    };
    let fd = unsafe { OwnedFd::from_raw_fd(check(libc::socket(family, kind, 0))?) };
    let raw = fd.as_raw_fd();
    check(unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) })?;
    if local.is_ipv6() {
        option(raw, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, &1i32)?;
        option(raw, libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF, &index)?;
    } else {
        option(raw, libc::IPPROTO_IP, libc::IP_BOUND_IF, &index)?;
    }
    if reuse {
        option(raw, libc::SOL_SOCKET, libc::SO_REUSEADDR, &1i32)?;
    }
    check(with_address(local, |addr, len| unsafe {
        libc::bind(raw, addr, len)
    }))?;
    Ok(fd)
}

fn connect_bound(fd: OwnedFd, peer: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    let stream = TcpStream::from(fd);
    stream.set_nonblocking(true)?;
    let raw = stream.as_raw_fd();
    if let Err(e) = check(with_address(peer, |addr, len| unsafe {
        libc::connect(raw, addr, len)
    })) {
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

impl V6Link {
    pub fn address(&self, port: u16) -> SocketAddrV6 {
        SocketAddrV6::new(self.ip, port, 0, self.index)
    }

    pub fn validate(&self) -> io::Result<()> {
        let available = inventory()?
            .v6
            .into_iter()
            .any(|(name, ip, index)| name == self.name && index == self.index && ip == self.ip);
        if !available || interface_index(&self.name)? != self.index {
            return Err(denied("direct IPv6 cable link changed"));
        }
        Ok(())
    }

    fn scoped_peer(&self, peer: SocketAddrV6) -> Option<SocketAddrV6> {
        let ip = scoped_unicast(*peer.ip(), peer.scope_id(), self.index)?;
        if ip == self.ip || peer.port() == 0 {
            return None;
        }
        Some(SocketAddrV6::new(ip, peer.port(), 0, self.index))
    }

    fn check_stream(&self, stream: &TcpStream) -> io::Result<SocketAddrV6> {
        let (SocketAddr::V6(local), SocketAddr::V6(remote)) =
            (stream.local_addr()?, stream.peer_addr()?)
        else {
            return Err(denied("unexpected socket family on IPv6 cable"));
        };
        if scoped_unicast(*local.ip(), local.scope_id(), self.index) != Some(self.ip) {
            return Err(denied("IPv6 socket is outside the direct cable interface"));
        }
        self.scoped_peer(remote)
            .ok_or_else(|| denied("IPv6 peer is outside the direct cable interface"))
    }

    pub fn listen(&self, port: u16) -> io::Result<TcpListener> {
        self.validate()?;
        let fd = bound_socket(
            libc::SOCK_STREAM,
            self.address(port).into(),
            self.index,
            true,
        )?;
        check(unsafe { libc::listen(fd.as_raw_fd(), 8) })?;
        Ok(TcpListener::from(fd))
    }

    pub fn accept(&self, listener: &TcpListener) -> io::Result<TcpStream> {
        let (stream, _) = listener.accept()?;
        self.check_stream(&stream)?;
        self.validate()?;
        option(
            stream.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_BOUND_IF,
            &self.index,
        )?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    pub fn connect(&self, peer: SocketAddrV6, timeout: Duration) -> io::Result<TcpStream> {
        let peer = self
            .scoped_peer(peer)
            .filter(|_| !timeout.is_zero())
            .ok_or_else(|| denied("invalid direct IPv6 peer"))?;
        self.validate()?;
        let fd = bound_socket(libc::SOCK_STREAM, self.address(0).into(), self.index, false)?;
        let stream = connect_bound(fd, peer.into(), timeout)?;
        if self.check_stream(&stream)? != peer {
            return Err(denied("IPv6 peer changed during connect"));
        }
        Ok(stream)
    }

    fn group(&self, port: u16) -> SocketAddrV6 {
        SocketAddrV6::new(GROUP6, port, 0, self.index)
    }

    pub fn advertise(&self, port: u16) -> io::Result<()> {
        if port == 0 {
            return Err(invalid("invalid advertised port"));
        }
        self.validate()?;
        let socket = UdpSocket::from(bound_socket(
            libc::SOCK_DGRAM,
            self.address(0).into(),
            self.index,
            false,
        )?);
        option(
            socket.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_MULTICAST_IF,
            &self.index,
        )?;
        option(
            socket.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_MULTICAST_HOPS,
            &1i32,
        )?;
        socket.set_multicast_loop_v6(false)?;
        let mut bytes = ADVERT.to_vec();
        bytes.extend_from_slice(&port.to_be_bytes());
        socket.send_to(&bytes, self.group(DISCOVERY_PORT))?;
        Ok(())
    }

    pub fn discovery_socket(&self) -> io::Result<UdpSocket> {
        self.validate()?;
        let fd = bound_socket(
            libc::SOCK_DGRAM,
            self.group(DISCOVERY_PORT).into(),
            self.index,
            true,
        )?;
        let socket = UdpSocket::from(fd);
        socket.join_multicast_v6(&GROUP6, self.index)?;
        Ok(socket)
    }

    pub fn recv_advert(&self, socket: &UdpSocket) -> io::Result<Option<SocketAddrV6>> {
        let mut bytes = [0; 64];
        let (count, source) = socket.recv_from(&mut bytes)?;
        let SocketAddr::V6(source) = source else {
            return Ok(None);
        };
        let (Some(port), Some(mut peer)) =
            (advertised_port(&bytes[..count]), self.scoped_peer(source))
        else {
            return Ok(None);
        };
        peer.set_port(port);
        Ok(Some(peer))
    }

    pub fn discover_peer(&self, timeout: Duration) -> io::Result<SocketAddrV6> {
        await_advert(self.discovery_socket()?, timeout, |s| self.recv_advert(s))
    }
}

fn advertised_port(bytes: &[u8]) -> Option<u16> {
    let port = u16::from_be_bytes(bytes.strip_prefix(ADVERT)?.try_into().ok()?);
    (port != 0).then_some(port)
}

fn await_advert<T>(
    socket: UdpSocket,
    timeout: Duration,
    recv: impl Fn(&UdpSocket) -> io::Result<Option<T>>,
) -> io::Result<T> {
    let start = Instant::now();
    loop {
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        socket.set_read_timeout(Some(left))?;
        if let Some(address) = recv(&socket)? {
            return Ok(address);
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
    fn ipv6_inventory_needs_a_usable_address_on_a_verified_active_link() {
        let ports = "+-o port  <class AppleThunderboltIPPort, ...>\n  +-o en2  <class IOEthernetInterface, ...>\n";
        let iface = "bridge0: flags=\n\tstatus: active\n\tmember: en2 flags=\n\tinet6 fe80::8%bridge0 prefixlen 64 secured scopeid 0x9\n";
        let candidates = eligible_links(ports, iface);
        assert!(candidates.v4.is_empty());
        assert_eq!(
            candidates.v6,
            vec![("bridge0".into(), "fe80::8".parse().unwrap(), 9)]
        );
        for bad in [
            iface.replace("status: active", "status: inactive"),
            iface.replace("bridge0", "en0"),
            iface.replace("member: en2", "member: en0"),
            iface.replace("%bridge0", "%en0"),
            iface.replace("%bridge0", ""),
            iface.replace("0x9", "0x0"),
            iface.replace("fe80::8", "2001:db8::1"),
            iface.replace("fe80::8", "ff12::1"),
            iface.replace("secured", "tentative"),
            iface.replace("secured", "duplicated"),
            iface.replace("secured", "detached"),
            iface.replace("secured", "deprecated"),
        ] {
            assert!(eligible_links(ports, &bad).v6.is_empty(), "{bad}");
        }
    }

    #[test]
    fn ipv6_peer_requires_a_matching_zone_and_different_unicast_address() {
        let link = V6Link {
            name: "en2".into(),
            index: 7,
            ip: "fe80::1".parse().unwrap(),
        };
        let peer = SocketAddrV6::new("fe80::2".parse().unwrap(), 123, 0, 7);
        assert_eq!(link.scoped_peer(peer), Some(peer));
        for zone in [0, 7] {
            assert_eq!(
                link.scoped_peer(SocketAddrV6::new(
                    "fe80:7::2".parse().unwrap(),
                    123,
                    0,
                    zone
                )),
                Some(peer)
            );
        }
        for addr in [
            "[fe80::2]:123",
            "[fe80:7::2%4]:123",
            "[fe80::2%4]:123",
            "[fe80:5::2%7]:123",
            "[fe80::1%7]:123",
            "[fe80::2%7]:0",
            "[2001:db8::2%7]:123",
            "[ff02::1%7]:123",
            "[::ffff:192.0.2.1%7]:123",
        ] {
            assert!(link.scoped_peer(addr.parse().unwrap()).is_none(), "{addr}");
        }
        for invalid in [
            ADVERT,
            &[ADVERT, &[0, 0]].concat(),
            &[ADVERT, &[0, 1, 9]].concat(),
        ] {
            assert!(advertised_port(invalid).is_none());
        }
    }

    #[test]
    fn ipv6_multicast_and_tcp_keep_the_loopback_scope() {
        let index = interface_index("lo0").unwrap();
        let link = V6Link {
            name: "lo0".into(),
            ip: "fe80::1".parse().unwrap(),
            index,
        };
        let receiver = UdpSocket::from(
            bound_socket(libc::SOCK_DGRAM, link.group(0).into(), index, true).unwrap(),
        );
        receiver.join_multicast_v6(&GROUP6, index).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let sender = UdpSocket::from(
            bound_socket(libc::SOCK_DGRAM, link.address(0).into(), index, false).unwrap(),
        );
        option(
            sender.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_MULTICAST_IF,
            &index,
        )
        .unwrap();
        option(
            sender.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_MULTICAST_HOPS,
            &0i32,
        )
        .unwrap();
        sender.set_multicast_loop_v6(true).unwrap();
        sender
            .send_to(ADVERT, link.group(receiver.local_addr().unwrap().port()))
            .unwrap();
        let mut data = [0; 64];
        let (n, addr) = receiver.recv_from(&mut data).unwrap();
        assert_eq!(&data[..n], ADVERT);
        let SocketAddr::V6(from) = addr else {
            panic!("expected IPv6")
        };
        assert_eq!(
            scoped_unicast(*from.ip(), from.scope_id(), index),
            Some(link.ip)
        );

        let fd = bound_socket(libc::SOCK_STREAM, link.address(0).into(), index, true).unwrap();
        check(unsafe { libc::listen(fd.as_raw_fd(), 1) }).unwrap();
        let listener = TcpListener::from(fd);
        let fd = bound_socket(libc::SOCK_STREAM, link.address(0).into(), index, false).unwrap();
        let client =
            connect_bound(fd, listener.local_addr().unwrap(), Duration::from_secs(1)).unwrap();
        let (server, _) = listener.accept().unwrap();
        for socket in [client, server] {
            for addr in [socket.local_addr().unwrap(), socket.peer_addr().unwrap()] {
                let SocketAddr::V6(v6) = addr else {
                    panic!("unexpected socket family")
                };
                assert_eq!(
                    scoped_unicast(*v6.ip(), v6.scope_id(), index),
                    Some(link.ip)
                );
            }
        }
    }

    #[test]
    fn bridge_only_with_pure_thunderbolt_members() {
        let ports = "+-o AppleThunderboltIPPort  <class AppleThunderboltIPPort, ...>\n  +-o en2  <class IOEthernetInterface, ...>\n+-o AppleThunderboltIPPort  <class AppleThunderboltIPPort, ...>\n  +-o en3  <class IOEthernetInterface, ...>\n";
        let bridge="bridge0: flags=\n\tstatus: active\n\tmember: en2 flags=\n\tmember: en3 flags=\n\tinet 169.254.8.9 netmask 0xffff0000\n";
        assert_eq!(eligible_links(ports, bridge).v4.len(), 1);
        assert!(
            eligible_links(ports, &bridge.replace("member: en3", "member: en0"))
                .v4
                .is_empty()
        );
        assert!(
            eligible_links(ports, &bridge.replace("status: active", "status: inactive"))
                .v4
                .is_empty()
        );
        assert!(eligible_links(
            ports,
            "en0: flags=\n\tstatus: active\n\tinet 192.168.0.23 netmask 0xffffff00\n"
        )
        .v4
        .is_empty());
    }

    #[test]
    fn usb_device_side_requires_the_public_ncm_function() {
        let registry = "\
+-o AppleT8103USBXDCI@0  <class AppleT8103USBXDCI, ...>
  +-o AppleUSBNCMData@1  <class IOUSBDeviceInterface, ...>
  | +-o AppleUSBDeviceNCMData  <class AppleUSBDeviceNCMData, ...>
  |   +-o en4  <class IOEthernetInterface, ...>
  +-o AppleUSBNCMDataAux@3  <class IOUSBDeviceInterface, ...>
    +-o AppleUSBDeviceNCMData  <class AppleUSBDeviceNCMData, ...>
      +-o anpi0  <class AppleUSBDeviceNCMPrivateEthernetInterface, ...>
      +-o en5  <class IOEthernetInterface, ...>";
        let ports = physical_ports(registry);
        assert_eq!(ports.usb, HashSet::from(["en4"]));
        let iface = "en4: flags=\n\tstatus: active\n\tinet 169.254.3.4 netmask 0xffff0000\n";
        assert_eq!(eligible_links(registry, iface).v4.len(), 1);
        assert!(eligible_links(
            registry,
            &iface.replace("status: active", "status: inactive")
        )
        .v4
        .is_empty());
        assert!(eligible_links(
            registry,
            &iface.replace("en4:", "bridge0:\n\tmember: en4 flags=")
        )
        .v4
        .is_empty());
    }

    #[test]
    fn usb_host_side_requires_a_mac_and_its_public_ncm_interface() {
        let registry = "\
+-o MacBook Pro@01200000  <class IOUSBHostDevice, ...>
  | {
  |   \"idVendor\" = 1452
  |   \"USB Product Name\" = \"MacBook Pro\"
  | }
  +-o CDC Control@0  <class IOUSBHostInterface, ...>
    +-o AppleUSBNCMControl  <class AppleUSBNCMControl, ...>
      +-o en7  <class IOEthernetInterface, ...>";
        assert_eq!(physical_ports(registry).usb, HashSet::from(["en7"]));
        for reject in [
            registry.replace("= 1452", "= 1"),
            registry.replace("MacBook Pro", "iPhone"),
            registry.replace("Control@0", "Control@2"),
            registry.replace("class AppleUSBNCMControl", "class USBEthernetAdapter"),
            registry.replace(
                "  +-o CDC Control",
                "  +-o sibling hub  <class IOUSBHostDevice, ...>\n    +-o CDC Control",
            ),
        ] {
            assert!(physical_ports(&reject).usb.is_empty());
        }
    }
}

//! An explicitly launched, one-peer memory benchmark on the paired Thunderbolt link.
use std::{
    env, io,
    net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpStream},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tb_net::{Channel, Link, Trust};

const PORT: u16 = 47385;
const GIB: usize = 1 << 30;
const CHUNK: usize = 96 * 1024;
const HELLO: &[u8] = b"ThunderboltKVM/memory-benchmark/1/1GiB";
const USAGE: &str =
    "tb-bench book [--interface NAME]\ntb-bench mini BOOK_THUNDERBOLT_IPV4 [--interface NAME]";
fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn accept_peer(link: &Link) -> io::Result<TcpStream> {
    let listener = link.listen(PORT)?;
    listener.set_nonblocking(true)?;
    eprintln!(
        "Book ready on {} {}. Enter this IPv4 address on mini (90 s).",
        link.name, link.ip
    );
    let start = Instant::now();
    let mut last = start;
    loop {
        match link.accept(&listener) {
            Ok(stream) => {
                stream.set_nonblocking(false)?;
                return Ok(stream);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        if start.elapsed() >= Duration::from_secs(90) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if last.elapsed() >= Duration::from_secs(2) {
            link.validate()?;
            last = Instant::now();
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn expect(channel: &mut Channel, value: &[u8]) -> io::Result<()> {
    if channel.recv()? != value {
        return Err(invalid("unexpected measurement message"));
    }
    Ok(())
}

fn transfer(
    channel: &mut Channel,
    sending: bool,
    size: usize,
    pattern: u8,
) -> io::Result<Duration> {
    // The receiver pulls the exact payload and acknowledges it. The timer excludes
    // pairing, discovery, and result printing. No source or destination disk I/O.
    let mut block = vec![pattern; CHUNK];
    if sending {
        expect(channel, b"ready")?;
        let start = Instant::now();
        for offset in (0..size).step_by(CHUNK) {
            block[..8].copy_from_slice(&(offset as u64).to_be_bytes());
            channel.send(&block[..CHUNK.min(size - offset)])?;
        }
        expect(channel, b"received")?;
        let elapsed = start.elapsed();
        channel.send(&(elapsed.as_nanos() as u64).to_be_bytes())?;
        Ok(elapsed)
    } else {
        channel.send(b"ready")?;
        for offset in (0..size).step_by(CHUNK) {
            let len = CHUNK.min(size - offset);
            block[..8].copy_from_slice(&(offset as u64).to_be_bytes());
            if channel.recv()? != block[..len] {
                return Err(invalid("measurement payload differs"));
            }
        }
        channel.send(b"received")?;
        let nanos = u64::from_be_bytes(
            channel
                .recv()?
                .try_into()
                .map_err(|_| invalid("invalid elapsed time"))?,
        );
        if nanos == 0 {
            return Err(invalid("zero elapsed time"));
        }
        Ok(Duration::from_nanos(nanos))
    }
}

fn benchmark(channel: &mut Channel, book: bool, size: usize) -> io::Result<[Duration; 2]> {
    channel.send(HELLO)?;
    expect(channel, HELLO)?;
    // Measure directions separately. Each terminal receives the sender's timer.
    Ok([
        transfer(channel, book, size, 0x93)?,
        transfer(channel, !book, size, 0x51)?,
    ])
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let (pos, interface) = match args.as_slice() {
        [rest @ .., opt, name] if opt == "--interface" => (rest, Some(name.as_str())),
        args => (args, None),
    };
    let (role, peer) = match pos {
        [role] if role == "book" => ("book", None),
        [role, ip] if role == "mini" => (
            "mini",
            Some(ip.parse::<Ipv4Addr>().map_err(|_| invalid(USAGE))?),
        ),
        _ => return Err(invalid(USAGE)),
    };
    let link = Link::discover(interface)?;
    let trust = Trust::paired_keychain(role)?;
    let socket = if let Some(ip) = peer {
        link.connect(SocketAddrV4::new(ip, PORT), Duration::from_secs(10))?
    } else {
        accept_peer(&link)?
    };
    let guard = socket.try_clone()?;
    let pinned = &link;
    let interrupt = &guard;
    let result = thread::scope(|scope| -> io::Result<_> {
        let (stop, end) = mpsc::channel::<()>();
        let monitor = scope.spawn(move || -> io::Result<()> {
            loop {
                match end.recv_timeout(Duration::from_secs(2)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Err(e) = pinned.validate() {
                            let _ = interrupt.shutdown(Shutdown::Both);
                            return Err(e);
                        }
                    }
                    _ => return Ok(()),
                }
            }
        });
        let session = (|| {
            let mut channel = if role == "book" {
                trust.server(socket)?
            } else {
                trust.client(socket)?
            };
            guard.set_read_timeout(Some(Duration::from_secs(15)))?;
            guard.set_write_timeout(Some(Duration::from_secs(15)))?;
            benchmark(&mut channel, role == "book", GIB)
        })();
        drop(stop);
        monitor
            .join()
            .map_err(|_| io::Error::other("link monitor failed"))??;
        link.validate()?;
        session
    })?;
    for (direction, elapsed) in ["book-to-mini", "mini-to-book"].into_iter().zip(result) {
        let seconds = elapsed.as_secs_f64();
        println!(
            "{}",
            serde_json::json!({
                "test":"paired_noise_memory", "direction":direction, "interface":link.name,
                "bytes":GIB, "seconds":seconds, "MiB_per_second":1024.0/seconds,
                "Gbit_per_second":GIB as f64 * 8.0 / seconds / 1e9
            })
        );
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn noise_memory_roundtrip_both_directions_and_partial_tail() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mini = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let book = listener.accept().unwrap().0;
        let server = thread::spawn(move || {
            let mut channel = Trust::ephemeral("book")
                .unwrap()
                .pair_server(book, |_| true)
                .unwrap();
            benchmark(&mut channel, true, CHUNK * 5 + 3).unwrap()
        });
        let mut channel = Trust::ephemeral("mini")
            .unwrap()
            .pair_client(mini, |_| true)
            .unwrap();
        let result = benchmark(&mut channel, false, CHUNK * 5 + 3).unwrap();
        assert_eq!(result, server.join().unwrap());
        assert!(result.iter().all(|t| !t.is_zero()));
    }
}

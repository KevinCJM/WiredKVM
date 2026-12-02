use crate::{invalid, Link};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Safely exposes the single explicitly selected package on an interface-pinned
/// listener. GET and HEAD use the same stable URL. Check stop between chunks.
pub fn serve_installer(
    link: &Link,
    listener: &TcpListener,
    file: &Path,
    stop: &AtomicBool,
    repeat_downloads: bool,
) -> io::Result<()> {
    if listener.local_addr()?.ip() != link.ip {
        return Err(invalid("installer listener is on a different interface"));
    }
    listener.set_nonblocking(true)?;
    serve_requests(|| link.accept(listener), file, stop, repeat_downloads)
}

fn serve_requests(
    accept: impl Fn() -> io::Result<TcpStream>,
    file: &Path,
    stop: &AtomicBool,
    repeat_downloads: bool,
) -> io::Result<()> {
    let mut artifact = File::open(file)?;
    let meta = artifact.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(invalid("invalid installer artifact"));
    }
    while !stop.load(Ordering::Acquire) {
        match accept() {
            Ok(mut stream) => {
                stream.set_nonblocking(false)?;
                artifact.seek(SeekFrom::Start(0))?;
                // A broken client must not terminate the server.
                if respond(&mut stream, &mut artifact, meta.len(), stop).unwrap_or(false)
                    && !repeat_downloads
                {
                    return Ok(());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn respond(
    stream: &mut TcpStream,
    file: &mut File,
    size: u64,
    stop: &AtomicBool,
) -> io::Result<bool> {
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut headers = Vec::new();
    let mut receive = [0; 1024];
    while !headers.windows(4).any(|h| h == b"\r\n\r\n") {
        if headers.len() >= 8192 || stop.load(Ordering::Acquire) {
            return Err(invalid("request stopped or headers too large"));
        }
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|v| !v.is_zero())
            .ok_or(io::ErrorKind::TimedOut)?;
        stream.set_read_timeout(Some(left))?;
        let n = stream.read(&mut receive)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        headers.extend_from_slice(&receive[..n]);
    }
    let request = headers.split(|&b| b == b'\r').next().unwrap_or_default();
    let pieces: Vec<&[u8]> = request.split(|&b| b == b' ').collect();
    if pieces.len() != 3
        || !matches!(pieces[2], b"HTTP/1.0" | b"HTTP/1.1")
        || !matches!(pieces[0], b"GET" | b"HEAD")
        || !matches!(pieces[1], b"/" | b"/installer.pkg")
    {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(false);
    }
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"WiredKVM-Thunderbolt-mini.pkg\"\r\nContent-Length: {size}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")?;
    if pieces[0] == b"HEAD" {
        return Ok(false);
    }
    let mut left = size;
    let mut buffer = [0u8; 64 * 1024];
    while left != 0 && !stop.load(Ordering::Acquire) {
        let want = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..want])?;
        stream.write_all(&buffer[..want])?;
        left -= want as u64;
    }
    Ok(left == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_pairing_serves_head_and_repeated_gets_on_one_listener() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let data = std::fs::read(&fixture).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            let server = scope
                .spawn(|| serve_requests(|| listener.accept().map(|p| p.0), &fixture, &stop, true));
            // Always stop the worker if an assertion fails, so a regression cannot hang this test.
            struct StopOnDrop<'a>(&'a AtomicBool);
            impl Drop for StopOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let shutdown = StopOnDrop(&stop);
            for method in ["HEAD", "GET", "GET"] {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                write!(
                    stream,
                    "{method} /installer.pkg HTTP/1.1\r\nHost: localhost\r\n\r\n"
                )
                .unwrap();
                let mut response = Vec::new();
                stream.read_to_end(&mut response).unwrap();
                assert!(response.starts_with(b"HTTP/1.1 200"));
                let off = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                assert_eq!(
                    &response[off..],
                    if method == "HEAD" { &[][..] } else { &data[..] }
                );
            }
            drop(shutdown);
            server.join().unwrap().unwrap();
        });
    }

    #[test]
    fn server_only_delivers_selected_artifact() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let data = std::fs::read(&fixture).unwrap();
        let stop = AtomicBool::new(false);
        for (request, ok, body) in [
            ("GET /installer.pkg", true, true),
            ("HEAD /", true, false),
            ("GET /../Cargo.toml", false, false),
            ("POST /", false, false),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let mut stream = listener.accept().unwrap().0;
                    let delivered = respond(
                        &mut stream,
                        &mut File::open(&fixture).unwrap(),
                        data.len() as u64,
                        &stop,
                    )
                    .unwrap();
                    assert_eq!(delivered, body);
                });
                let mut stream = TcpStream::connect(addr).unwrap();
                write!(stream, "{request} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
                let mut response = Vec::new();
                stream.read_to_end(&mut response).unwrap();
                assert_eq!(response.starts_with(b"HTTP/1.1 200"), ok);
                let offset = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                assert_eq!(&response[offset..], if body { &data[..] } else { &[] });
                server.join().unwrap();
            });
        }
    }
}

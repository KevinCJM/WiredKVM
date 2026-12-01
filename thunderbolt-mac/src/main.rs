mod run;
mod ui;
use serde_json::json;
use std::{
    env,
    io::{self, Read, Write},
    net::{SocketAddrV4, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tb_net::{Channel, Link, Trust};
const CONTROL_PORT: u16 = 47382;
const BULK_PORT: u16 = 47383;
const BOOTSTRAP_PORT: u16 = 47384;
const SECOND: Duration = Duration::from_secs(1);
fn err(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn session_id() -> io::Result<String> {
    let mut data = [0u8; 32];
    getrandom::getrandom(&mut data).map_err(|_| err("random unavailable"))?;
    Ok(data.iter().map(|b| format!("{b:02x}")).collect())
}
fn accept(
    link: &Link,
    listener: &TcpListener,
    advertise: bool,
    timeout: Option<Duration>,
) -> io::Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    let mut last = None;
    loop {
        if timeout.is_some_and(|limit| start.elapsed() >= limit) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if last.is_none_or(|t: Instant| t.elapsed() >= SECOND) {
            if advertise {
                link.advertise(CONTROL_PORT)?
            } else {
                link.validate()?
            }
            last = Some(Instant::now());
        }
        match link.accept(listener) {
            Ok(stream) => {
                stream.set_nonblocking(false)?;
                return Ok(stream);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(40))
            }
            Err(e) => return Err(e),
        }
    }
}
fn authenticate(
    mut socket: TcpStream,
    book: bool,
    trust: &Trust,
    ui: &ui::Ui,
) -> io::Result<Channel> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let known = trust.is_paired()?;
    socket.write_all(&[b'T', b'K', 1, u8::from(known)])?;
    let mut header = [0; 4];
    socket.read_exact(&mut header)?;
    if header[..3] != [b'T', b'K', 1] || header[3] > 1 {
        return Err(err("incompatible Thunderbolt KVM version"));
    }
    match (book, known && header[3] == 1) {
        (true, true) => trust.server(socket),
        (false, true) => trust.client(socket),
        (true, false) => trust.pair_server(socket, |code| ui.confirm(code)),
        (false, false) => trust.pair_client(socket, |code| ui.confirm(code)),
    }
}
struct Lanes {
    ctl: Channel,
    bulk: Channel,
    sockets: [TcpStream; 2],
}
fn connect(book: bool, link: &Link, trust: &Trust, ui: &ui::Ui) -> io::Result<Lanes> {
    let (ctl, bulk_listener) = if book {
        let control = link.listen(CONTROL_PORT)?;
        let data = link.listen(BULK_PORT)?;
        (accept(link, &control, true, None)?, Some(data))
    } else {
        let peer = link.discover_peer(Duration::from_secs(3))?;
        (link.connect(peer, Duration::from_secs(3))?, None)
    };
    let peer = match ctl.peer_addr()? {
        std::net::SocketAddr::V4(s) => *s.ip(),
        _ => return Err(err("expected IPv4")),
    };
    let s1 = ctl.try_clone()?;
    let mut ctl = authenticate(ctl, book, trust, ui)?;
    s1.set_read_timeout(Some(Duration::from_secs(10)))?;
    let id = if book {
        let id = session_id()?;
        ctl.send(id.as_bytes())?;
        id
    } else {
        let bytes = ctl.recv()?;
        let id = String::from_utf8(bytes).map_err(|_| err("bad session ID"))?;
        if id.len() != 64 || !id.bytes().all(|v| v.is_ascii_hexdigit()) {
            return Err(err("bad session ID"));
        }
        id
    };
    let raw = if let Some(listener) = bulk_listener {
        accept(link, &listener, false, Some(Duration::from_secs(10)))?
    } else {
        link.connect(SocketAddrV4::new(peer, BULK_PORT), Duration::from_secs(4))?
    };
    if raw.peer_addr()?.ip() != peer {
        return Err(err("bulk peer address mismatch"));
    }
    let s2 = raw.try_clone()?;
    let mut bulk = if book {
        trust.server(raw)?
    } else {
        trust.client(raw)?
    };
    s2.set_read_timeout(Some(Duration::from_secs(5)))?;
    if book {
        if bulk.recv()? != id.as_bytes() {
            return Err(err("bulk session mismatch"));
        }
        ctl.send(b"lanes-ready/1")?;
    } else {
        bulk.send(id.as_bytes())?;
        if ctl.recv()? != b"lanes-ready/1" {
            return Err(err("bulk not acknowledged"));
        }
    }
    s1.set_read_timeout(None)?;
    s2.set_read_timeout(None)?;
    Ok(Lanes {
        ctl,
        bulk,
        sockets: [s1, s2],
    })
}
fn installer(ui: Arc<ui::Ui>, file: PathBuf) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(300));
        if !ui.installer.swap(false, Ordering::AcqRel) {
            continue;
        }
        let result = (|| -> io::Result<()> {
            if !file.is_file() {
                return Err(err("mini 安装包缺失"));
            }
            let link = Link::discover(None)?;
            let listener = link.listen(BOOTSTRAP_PORT)?;
            let stop = AtomicBool::new(false);
            let url = format!("http://{}:{BOOTSTRAP_PORT}/installer.pkg", link.ip);
            ui::emit(json!({"event":"installer","url":url}));
            thread::scope(|scope| {
                let worker =
                    scope.spawn(|| tb_net::serve_installer(&link, &listener, &file, &stop));
                let start = Instant::now();
                while !worker.is_finished() && start.elapsed() < Duration::from_secs(600) {
                    thread::sleep(SECOND);
                    if ui.installer.swap(false, Ordering::AcqRel) {
                        ui::emit(json!({"event":"installer","url":url}));
                    }
                    if link.validate().is_err() {
                        break;
                    }
                }
                stop.store(true, Ordering::Release);
                worker.join().map_err(|_| err("安装分发服务退出"))?
            })
        })();
        if let Err(e) = result {
            ui::status(format!("安装分发：{e}"));
        }
    });
}
fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.len() != 3 || !matches!(args[0].as_str(), "book" | "mini") || args[1] != "--resources" {
        return Err(err("usage: tb-engine book|mini --resources DIRECTORY"));
    }
    let role = &args[0];
    let book = role == "book";
    let bin = env::current_exe()?
        .parent()
        .ok_or_else(|| err("missing helper directory"))?
        .to_owned();
    let ui = ui::Ui::start();
    if book {
        installer(ui.clone(), Path::new(&args[2]).join("mini.pkg"));
    }
    let mut last = String::new();
    let mut offered = false;
    loop {
        let result = (|| -> io::Result<()> {
            let link = Link::discover(None)?;
            let trust = Trust::keychain(role)?;
            if book && !offered && !trust.is_paired()? {
                ui.installer.store(true, Ordering::Release);
                offered = true;
            }
            let waiting = format!(
                "雷电接口 {} 已就绪，等待{}",
                link.name,
                if book { " mini" } else { " Book" }
            );
            if last != waiting {
                ui::status(&waiting);
                last = waiting
            }
            let lanes = connect(book, &link, &trust, &ui)?;
            ui::status("已认证，正在连接键鼠与剪贴板");
            run::session(role, &bin, link, lanes)
        })();
        if let Err(e) = result {
            let message = format!("等待雷电重连 · {e}");
            if last != message {
                ui::status(&message);
                last = message;
            }
        }
        thread::sleep(SECOND);
    }
}

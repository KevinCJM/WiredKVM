mod rendezvous;
mod run;
mod ui;
use serde_json::json;
use std::{
    env,
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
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
    let channel = match (book, known && header[3] == 1) {
        (true, true) => trust.server(socket),
        (false, true) => trust.client(socket),
        (true, false) => trust.pair_server(socket, |code| ui.confirm(code)),
        (false, false) => trust.pair_client(socket, |code| ui.confirm(code)),
    }?;
    if book {
        ui.awaiting_first_peer.store(false, Ordering::Release);
    }
    Ok(channel)
}
struct Lanes {
    ctl: Channel,
    bulk: Channel,
    sockets: [TcpStream; 2],
}
fn bulk_target(mut peer: SocketAddr) -> SocketAddr {
    // IPv6 flow labels describe individual flows. Both sockets must match
    // address and interface scope; their TCP flow metadata may differ.
    if let SocketAddr::V6(addr) = &mut peer {
        addr.set_flowinfo(0);
    }
    peer.set_port(BULK_PORT);
    peer
}

fn establish(
    book: bool,
    ctl: TcpStream,
    open_bulk: impl FnOnce(SocketAddr) -> io::Result<TcpStream>,
    trust: &Trust,
    ui: &ui::Ui,
) -> io::Result<Lanes> {
    let peer = bulk_target(ctl.peer_addr()?);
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
    let raw = open_bulk(peer)?;
    if bulk_target(raw.peer_addr()?) != peer {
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
const MANUAL_INSTALL_WINDOW: Duration = Duration::from_secs(600);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum InstallerWindow {
    FirstPairing,
    Manual(Instant),
}

impl InstallerWindow {
    fn open(awaiting_first_peer: bool, requested: bool, now: Instant) -> Option<Self> {
        if awaiting_first_peer {
            Some(Self::FirstPairing)
        } else if requested {
            Some(Self::Manual(now + MANUAL_INSTALL_WINDOW))
        } else {
            None
        }
    }

    fn active(&mut self, awaiting_first_peer: bool, requested: bool, now: Instant) -> bool {
        match self {
            Self::FirstPairing => awaiting_first_peer,
            Self::Manual(deadline) => {
                if requested {
                    *deadline = now + MANUAL_INSTALL_WINDOW;
                }
                now < *deadline
            }
        }
    }
}

fn installer(ui: Arc<ui::Ui>, file: PathBuf) {
    thread::spawn(move || {
        let mut last_error = None;
        loop {
            thread::sleep(SECOND);
            let Some(mut window) = InstallerWindow::open(
                ui.awaiting_first_peer.load(Ordering::Acquire),
                ui.installer.swap(false, Ordering::AcqRel),
                Instant::now(),
            ) else {
                continue;
            };
            let result = (|| -> io::Result<()> {
                if !file.is_file() {
                    return Err(err("mini 安装包缺失"));
                }
                let link = Link::discover(None)?;
                let listener = link.listen(BOOTSTRAP_PORT)?;
                let stop = AtomicBool::new(false);
                let url = format!("http://{}:{BOOTSTRAP_PORT}/installer.pkg", link.ip);
                let first_pairing = window == InstallerWindow::FirstPairing;
                ui::emit(json!({"event":"installer","url":url}));
                last_error = None;
                let result = thread::scope(|scope| {
                    let worker = scope.spawn(|| {
                        tb_net::serve_installer(&link, &listener, &file, &stop, first_pairing)
                    });
                    while !worker.is_finished() {
                        thread::sleep(SECOND);
                        let requested = ui.installer.swap(false, Ordering::AcqRel);
                        if !window.active(
                            ui.awaiting_first_peer.load(Ordering::Acquire),
                            requested,
                            Instant::now(),
                        ) {
                            // A click right as the first peer pairs starts a fresh manual window.
                            if requested {
                                ui.installer.store(true, Ordering::Release);
                            }
                            break;
                        }
                        if link.validate().is_err() {
                            break;
                        }
                        if requested {
                            ui::emit(json!({"event":"installer","url":url}));
                        }
                    }
                    stop.store(true, Ordering::Release);
                    worker.join().map_err(|_| err("安装分发服务退出"))?
                });
                ui::emit(json!({"event":"installerClosed"}));
                result
            })();
            if let Err(e) = result {
                let message = format!("安装分发：{e}");
                if last_error.as_ref() != Some(&message) {
                    ui::status(&message);
                    last_error = Some(message);
                }
            }
        }
    });
}
fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.len() == 2
        && args[0] == "--verify-input-parent"
        && matches!(args[1].as_str(), "book" | "mini")
    {
        let mut child = Command::new(env::current_exe()?.with_file_name("tb-input"))
            .arg("--verify-input-parent")
            .arg(&args[1])
            .stdin(Stdio::piped())
            .spawn()?;
        drop(child.stdin.take());
        let status = child.wait()?;
        let code = status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or_default());
        process::exit(code);
    }
    if args.len() != 3 || !matches!(args[0].as_str(), "book" | "mini") || args[1] != "--resources" {
        return Err(err("usage: tb-engine book|mini --resources DIRECTORY | tb-engine --verify-input-parent book|mini"));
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
    let mut retry = rendezvous::Retry::new();
    loop {
        let result = (|| -> io::Result<()> {
            let candidates = rendezvous::discover()?;
            let trust = Trust::keychain(role)?;
            if book {
                ui.awaiting_first_peer
                    .store(!trust.is_paired()?, Ordering::Release);
            }
            let waiting = if book {
                "有线接口已就绪，等待 mini"
            } else {
                "有线接口已就绪，等待 Book"
            };
            if last != waiting {
                ui::status(waiting);
                last = waiting.to_owned();
            }
            let (link, ctl, listener) = rendezvous::wait_for_control(book, candidates)?;
            let lanes = establish(book, ctl, |peer| link.bulk(peer, listener), &trust, &ui)?;
            let phase = match link {
                rendezvous::Cable::V6(_) => "authenticated-v6",
                rendezvous::Cable::V4(_) => "authenticated-v4",
            };
            ui::emit(json!({"event":"connectionPhase","phase":phase}));
            ui::status("已认证，正在连接键鼠与剪贴板");
            let result = run::session(role, &bin, || link.validate(), lanes);
            retry = rendezvous::Retry::new();
            result
        })();
        if let Err(e) = result {
            let message = format!("等待有线重连 · {e}");
            if last != message {
                ui::status(&message);
                last = message;
            }
        }
        thread::sleep(retry.next_delay());
    }
}

#[cfg(test)]
mod connect_tests;

#[cfg(test)]
mod installer_tests {
    use super::*;

    #[test]
    fn first_install_lasts_until_pairing_including_reconnects() {
        let start = Instant::now();
        let later = start + MANUAL_INSTALL_WINDOW * 3;
        let mut first = InstallerWindow::open(true, false, start).unwrap();
        assert!(first.active(true, false, later));
        assert_eq!(InstallerWindow::open(true, false, later), Some(first));
        assert!(!first.active(false, false, later));
        assert_eq!(InstallerWindow::open(false, false, later), None);
    }

    #[test]
    fn manual_window_expires_and_an_explicit_request_renews_it() {
        let start = Instant::now();
        let mut manual = InstallerWindow::open(false, true, start).unwrap();
        let reopen = start + MANUAL_INSTALL_WINDOW - SECOND;
        assert!(manual.active(false, true, reopen));
        assert!(manual.active(false, false, start + MANUAL_INSTALL_WINDOW));
        assert!(!manual.active(false, false, reopen + MANUAL_INSTALL_WINDOW));
    }
}

//! Two application sessions connected by real encrypted control and bulk sockets.
//! Only the native input, pasteboard and hardware link validation are substituted.
use super::*;
use std::{
    fs::{File, OpenOptions},
    net::{TcpListener, TcpStream},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};
use tb_net::Trust;

const DEADLINE: Duration = Duration::from_secs(10);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = env::temp_dir().join(format!("tb-drive-{}", crate::session_id().unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }

    fn endpoint(&self, role: &'static str) -> Endpoint {
        let dir = self.0.join(role);
        fs::create_dir(&dir).unwrap();
        let ep = Endpoint { dir, role };
        for (name, code) in [
            (
                "tb-input",
                include_bytes!("fixtures/mock_input.py").as_slice(),
            ),
            (
                "tb-pasteboard",
                include_bytes!("../clipboard/tests/mock_pasteboard.py").as_slice(),
            ),
        ] {
            let path = ep.dir.join(name);
            fs::write(&path, code).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        ep.reset_input();
        ep.board(1, false);
        ep
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct Endpoint {
    dir: PathBuf,
    role: &'static str,
}
impl Endpoint {
    fn reset_input(&self) {
        for name in ["events", "commands"] {
            File::create(self.dir.join(name)).unwrap();
        }
    }
    fn board(&self, revision: i64, usable: bool) {
        let tmp = self.dir.join("next-board");
        let state =
            json!({"revision":revision,"target":"fixture-window","usable":usable,"owned":false});
        fs::write(&tmp, state.to_string()).unwrap();
        fs::rename(tmp, self.dir.join("info.json")).unwrap();
    }
    fn emit(&self, event: Value) {
        let mut events = OpenOptions::new()
            .append(true)
            .open(self.dir.join("events"))
            .unwrap();
        events.write_all(format!("{event}\n").as_bytes()).unwrap();
    }
    fn commands(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("commands"))
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }
    fn await_command(&self, since: usize, expected: &Value) {
        let start = Instant::now();
        loop {
            let log = self.commands();
            if log.iter().skip(since).any(|v| v == expected) {
                return;
            }
            assert!(
                start.elapsed() < DEADLINE,
                "{} missing {expected}: {log:?}",
                self.role
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn file_to(&self, dest: &Endpoint, revision: i64, token: u64) {
        let offset = dest.commands().len();
        let file = self.dir.join(format!("{}-{revision}.bin", self.role));
        // Cross both clipboard chunks and Noise records. Distinct non-ASCII/binary
        // patterns in the two directions prevent stale files satisfying the test.
        let bytes = (0..300_013)
            .map(|n| ((n as u64 * 17 + token) % 251) as u8)
            .collect::<Vec<_>>();
        fs::write(&file, &bytes).unwrap();
        fs::write(
            self.dir.join("source.json"),
            json!({"items":[{"file":file,"types":[]}]}).to_string(),
        )
        .unwrap();
        self.board(revision, true);
        self.emit(json!({"kind":"select","op":"copy","side":self.role,"baseline":revision-1}));
        dest.await_command(offset, &json!({"kind":"route","source":self.role}));
        dest.emit(json!({"kind":"paste","side":dest.role,"token":token}));
        let replay = json!({"kind":"replay","side":dest.role,"token":token});
        dest.await_command(offset, &replay);
        let result: Value =
            serde_json::from_slice(&fs::read(dest.dir.join("received.json")).unwrap()).unwrap();
        let files = result["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        let received = Path::new(files[0].as_str().unwrap());
        assert_eq!(received.file_name(), file.file_name());
        assert!(received.starts_with(dest.dir.join("spool")));
        assert_eq!(fs::read(received).unwrap(), bytes);
        assert_eq!(dest.commands().iter().filter(|v| *v == &replay).count(), 1);
    }
}

// Keep the same in-memory pins for both lanes and the next connection. Initial
// pairing exercises the comparison callback without starting the production UI.
fn lanes(book: &Trust, mini: &Trust) -> (Lanes, Lanes) {
    let pair = |control: bool| {
        let initial = control && !book.is_paired().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let m = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let b = listener.accept().unwrap().0;
        let bs = b.try_clone().unwrap();
        let ms = m.try_clone().unwrap();
        let ((b_channel, b_code), (m_channel, m_code)) = thread::scope(|scope| {
            let server = scope.spawn(|| {
                let mut code = None;
                let channel = if initial {
                    book.pair_server(b, |s| {
                        code = Some(s.to_owned());
                        true
                    })
                } else if control {
                    crate::authenticate(b, true, book, &ui::Ui::default())
                } else {
                    book.server(b)
                }
                .unwrap();
                (channel, code)
            });
            let mut code = None;
            let channel = if initial {
                mini.pair_client(m, |s| {
                    code = Some(s.to_owned());
                    true
                })
            } else if control {
                crate::authenticate(m, false, mini, &ui::Ui::default())
            } else {
                mini.client(m)
            }
            .unwrap();
            (server.join().unwrap(), (channel, code))
        });
        assert_eq!(b_code, m_code);
        if initial {
            assert!(b_code.is_some());
        }
        ((b_channel, bs), (m_channel, ms))
    };
    let ((bc, bs1), (mc, ms1)) = pair(true);
    let ((bb, bs2), (mb, ms2)) = pair(false);
    (
        Lanes {
            ctl: bc,
            bulk: bb,
            sockets: [bs1, bs2],
        },
        Lanes {
            ctl: mc,
            bulk: mb,
            sockets: [ms1, ms2],
        },
    )
}

struct Sessions {
    sockets: [TcpStream; 2],
    done: mpsc::Receiver<&'static str>,
    threads: Vec<thread::JoinHandle<()>>,
}
impl Sessions {
    fn start(book: &Endpoint, mini: &Endpoint, pins: &(Trust, Trust)) -> Self {
        let (b, m) = lanes(&pins.0, &pins.1);
        let sockets = [
            b.sockets[0].try_clone().unwrap(),
            b.sockets[1].try_clone().unwrap(),
        ];
        let (tx, done) = mpsc::channel();
        let mut threads = Vec::new();
        for (endpoint, lanes) in [(book.clone(), b), (mini.clone(), m)] {
            let tx = tx.clone();
            threads.push(thread::spawn(move || {
                let spool = endpoint.dir.join("spool");
                drive(endpoint.role, &endpoint.dir, &spool, lanes, || Ok(())).unwrap_err();
                let _ = tx.send(endpoint.role);
            }));
        }
        Self {
            sockets,
            done,
            threads,
        }
    }
    fn break_lane(mut self, lane: usize) {
        self.sockets[lane].shutdown(Shutdown::Both).unwrap();
        let mut roles = vec![
            self.done.recv_timeout(DEADLINE).unwrap(),
            self.done.recv_timeout(DEADLINE).unwrap(),
        ];
        roles.sort_unstable();
        assert_eq!(roles, ["book", "mini"]);
        for handle in self.threads.drain(..) {
            handle.join().unwrap();
        }
    }
}
impl Drop for Sessions {
    fn drop(&mut self) {
        for socket in &self.sockets {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

#[test]
fn paired_drives_route_input_and_files_then_release_and_reconnect() {
    let f = Fixture::new();
    let (book, mini) = (f.endpoint("book"), f.endpoint("mini"));
    let pins = (
        Trust::ephemeral("book").unwrap(),
        Trust::ephemeral("mini").unwrap(),
    );
    let sessions = Sessions::start(&book, &mini, &pins);
    let ready = json!({"kind":"ready","ready":true,"gesture":"fixture"});
    let online = json!({"kind":"online","value":true});
    let offline = json!({"kind":"online","value":false});
    book.emit(ready.clone());
    mini.await_command(0, &offline);
    assert!(!book.commands().contains(&online));
    mini.emit(ready.clone());
    for endpoint in [&book, &mini] {
        endpoint.await_command(0, &online);
    }

    let focus = json!({"kind":"focus","remote":true,"y":0.34});
    book.emit(focus.clone());
    mini.await_command(0, &focus);
    let key = json!({"kind":"input","event":{"type":"key","code":8,"t":10,"flags":0}});
    book.emit(key.clone());
    mini.await_command(0, &key);
    let give_back = json!({"kind":"return","y":0.72});
    mini.emit(give_back.clone());
    book.await_command(0, &give_back);
    book.file_to(&mini, 2, 101);
    mini.file_to(&book, 5, 202);

    // Losing the bulk socket alone must release both adapters including a held
    // key. Verify the application's offline signal and actual child-stdin EOF.
    book.emit(focus.clone());
    let seen = mini.commands().len();
    book.emit(key.clone());
    mini.await_command(seen, &key);
    let offsets = [book.commands().len(), mini.commands().len()];
    sessions.break_lane(1);
    for (endpoint, offset) in [(&book, offsets[0]), (&mini, offsets[1])] {
        endpoint.await_command(offset, &offline);
        endpoint.await_command(offset, &json!({"kind":"fixture-eof"}));
        endpoint.reset_input();
    }

    let sessions = Sessions::start(&book, &mini, &pins);
    book.emit(ready.clone());
    mini.emit(ready);
    for endpoint in [&book, &mini] {
        endpoint.await_command(0, &online);
    }
    assert!(
        !mini.commands().contains(&key),
        "previous input leaked into new session"
    );
    book.file_to(&mini, 9, 303);
    sessions.break_lane(0);
    for endpoint in [&book, &mini] {
        endpoint.await_command(0, &json!({"kind":"fixture-eof"}));
    }
}

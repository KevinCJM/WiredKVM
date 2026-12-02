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
        let ep = Endpoint {
            dir,
            role,
            desktop_menu: Arc::default(),
        };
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
    desktop_menu: Arc<std::sync::Mutex<Option<String>>>,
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
                drive(
                    endpoint.role,
                    &endpoint.dir,
                    &spool,
                    lanes,
                    || Ok(()),
                    |text| {
                        *endpoint.desktop_menu.lock().unwrap() = text.map(str::to_owned);
                    },
                )
                .unwrap_err();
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
    let offsets = [book.commands().len(), mini.commands().len()];
    let new_focus = json!({"kind":"focus","remote":true,"y":0.8});
    let movement = json!({"kind":"input","event":{"type":"move","dx":12,"dy":4}});
    book.emit(new_focus.clone());
    mini.await_command(offsets[1], &new_focus);
    book.emit(movement.clone());
    mini.await_command(offsets[1], &movement);
    for t in [10, 11] {
        let fresh_key = json!({"kind":"input","event":{"type":"key","code":0,"t":t,"flags":0}});
        book.emit(fresh_key.clone());
        mini.await_command(offsets[1], &fresh_key);
    }
    mini.emit(give_back.clone());
    book.await_command(offsets[0], &give_back);
    book.file_to(&mini, 9, 303);
    sessions.break_lane(0);
    for endpoint in [&book, &mini] {
        endpoint.await_command(0, &json!({"kind":"fixture-eof"}));
    }
}

#[test]
fn readiness_keeps_each_role_and_only_shares_known_blockers() {
    let book = json!({"ready":false,"reason":"secure-input"});
    let mini = json!({"ready":false,"reason":"accessibility-permission"});
    let mut state = Readiness::default();
    assert_eq!(
        state.update("mini", &mini),
        Some("accessibility-permission")
    );
    assert!(state
        .summary(PointerFeedback::Available)
        .contains("Book 等待状态 · mini 等待辅助功能授权"));
    assert_eq!(state.update("book", &book), Some("secure-input"));
    let mut reversed = Readiness::default();
    reversed.update("book", &book);
    reversed.update("mini", &mini);
    assert_eq!(
        reversed.summary(PointerFeedback::Available),
        state.summary(PointerFeedback::Available)
    );
    assert!(state
        .summary(PointerFeedback::Available)
        .contains("Book 安全输入已启用 · mini 等待辅助功能授权"));

    for unknown in [
        json!({"ready":false}),
        json!({"ready":false,"reason":"untrusted text"}),
    ] {
        assert_eq!(state.update("mini", &unknown), None);
        assert!(state
            .summary(PointerFeedback::Available)
            .contains("Book 安全输入已启用 · mini 未就绪，原因待确认"));
    }
    assert_eq!(
        state.update(
            "book",
            &json!({"ready":true,"reason":"secure-input",
                                             "gesture":"contact-frames"})
        ),
        None
    );
    state.update("mini", &json!({"ready":true,"gesture":"shortcut-disabled"}));
    let status = state.summary(PointerFeedback::Available);
    assert!(status.contains("键鼠与有线剪贴板就绪") && status.contains("Book 已收到触点"));
    assert!(status.contains("mini 的对应系统快捷键已关闭"));
    state.update("mini", &json!({"ready":true,"gesture":"untrusted text"}));
    assert!(
        !state.summary(PointerFeedback::Available).contains("快捷键")
            && !state
                .summary(PointerFeedback::Available)
                .contains("untrusted")
    );
}

#[test]
fn ordinary_lock_is_a_status_and_never_an_input_capability() {
    let mut state = Readiness::default();
    state.update("book", &json!({"ready":true}));
    state.update(
        "mini",
        &json!({"ready":false,"reason":"session-inactive","consoleLocked":true}),
    );
    assert!(state
        .summary(PointerFeedback::Available)
        .contains("mini 已锁屏"));
    assert!(!state.can_move_locked_pointer() && !state.online());
    state.update("book", &json!({"ready":true,"consoleLocked":false}));
    assert!(state.mini_console_locked);
    for changed in [
        json!({"ready":false,"reason":"session-inactive"}),
        json!({"ready":true,"consoleLocked":true}),
        json!({"ready":false,"reason":"secure-input","consoleLocked":"true"}),
        json!({"reason":"session-inactive","consoleLocked":true}),
        json!({"ready":false,"reason":"accessibility-permission","consoleLocked":true}),
    ] {
        state.update("mini", &changed);
        assert!(!state.mini_console_locked);
    }
}

#[test]
fn display_wake_requires_fresh_mini_capability_and_ready_book() {
    let mut state = Readiness::default();
    let t = Instant::now();
    state.update("book", &json!({"ready":true, "wakeDisplay":true}));
    state.update("mini", &json!({"ready":true})); // older mini
    assert!(state.online());
    assert!(!state.request_wake(t));
    state.update("mini", &json!({"ready":false, "wakeDisplay":true}));
    assert!(!state.online());
    assert!(state.request_wake(t));
    assert!(!state.request_wake(t + WAKE_INTERVAL / 2));
    assert!(state.request_wake(t + WAKE_INTERVAL));
    state.update("book", &json!({"ready":false}));
    assert!(!state.request_wake(t + WAKE_INTERVAL * 2));
    state.update("book", &json!({"ready":true}));
    state.update("mini", &json!({"ready":false})); // explicit capability withdrawn
    assert!(!state.request_wake(t + WAKE_INTERVAL * 3));
    assert!(!Readiness::default().request_wake(t + WAKE_INTERVAL * 4));
}

#[test]
fn paired_display_wake_leaves_locked_mini_input_and_clipboard_gated() {
    let f = Fixture::new();
    let (book, mini) = (f.endpoint("book"), f.endpoint("mini"));
    let pins = (
        Trust::ephemeral("book").unwrap(),
        Trust::ephemeral("mini").unwrap(),
    );
    let sessions = Sessions::start(&book, &mini, &pins);
    let ready = json!({"kind":"ready","ready":true});
    let offline = json!({"kind":"online","value":false});
    let online = json!({"kind":"online","value":true});
    let wake = json!({"kind":"wakeDisplay"});
    let capable = json!({"kind":"wakeCapability","value":true});
    let focus = json!({"kind":"focus","remote":true,"y":0.5});
    let key = json!({"kind":"input","event":{"type":"key","code":9,"t":10,"flags":0}});
    book.emit(ready.clone());
    mini.emit(json!({"kind":"ready","ready":false,"wakeDisplay":true}));
    book.await_command(0, &capable);
    mini.await_command(0, &offline);
    book.emit(focus.clone());
    // A real edge just before the lock report arrived must still light the display.
    // Wait before sending any explicit wake, so only focus can satisfy this check.
    mini.await_command(0, &wake);
    book.emit(key.clone());
    book.emit(json!({"kind":"paste","side":"book","token":7}));
    mini.emit(wake.clone()); // wrong direction
    for _ in 0..4 {
        book.emit(wake.clone());
    }
    mini.await_command(0, &wake);
    // This benign release traverses the same FIFO after every wake request.
    let release = json!({"kind":"focus","remote":false,"y":0.75});
    book.emit(release.clone());
    mini.await_command(0, &release);
    let log = mini.commands();
    assert_eq!(log.iter().filter(|v| *v == &wake).count(), 1);
    assert!(!log.contains(&focus) && !log.contains(&key) && !log.contains(&online));
    assert!(!book
        .commands()
        .iter()
        .any(|v| v == &wake || v["kind"] == "replay"));
    assert!(!fs::exists(book.dir.join("received.json")).unwrap());
    mini.emit(json!({"kind":"ready","ready":true,"wakeDisplay":true}));
    book.await_command(0, &online);
    book.emit(focus.clone());
    mini.await_command(0, &focus);
    book.file_to(&mini, 2, 801);
    sessions.break_lane(0);

    // The previous session's mini capability must not survive a reconnect.
    for endpoint in [&book, &mini] {
        endpoint.reset_input();
    }
    let sessions = Sessions::start(&book, &mini, &pins);
    book.emit(ready.clone());
    mini.emit(ready);
    book.await_command(0, &online);
    book.emit(wake.clone());
    book.emit(focus.clone());
    mini.await_command(0, &focus);
    assert!(!mini.commands().contains(&wake) && !book.commands().contains(&capable));
    mini.file_to(&book, 3, 802);
    sessions.break_lane(1);
}

#[test]
fn locked_pointer_rejects_unscoped_or_malformed_events() {
    let mini_locked = json!({"ready":false,"reason":"session-inactive","lockPointer":true});
    let mut state = Readiness::default();
    state.update("mini", &mini_locked);
    assert!(!state.can_move_locked_pointer());
    state.update("book", &json!({"ready":true}));
    assert!(state.can_move_locked_pointer() && !state.online());
    for invalid in [
        json!({"ready":true,"reason":"session-inactive","lockPointer":true}),
        json!({"ready":false,"reason":"secure-input"}),
        json!({"reason":"session-inactive","lockPointer":true}),
        json!({"ready":false,"reason":"accessibility-permission","lockPointer":true}),
        json!({"ready":false,"reason":"session-inactive","lockPointer":"true"}),
    ] {
        state.update("mini", &invalid);
        assert!(!state.can_move_locked_pointer());
    }

    let mut lock = LockPointer::default();
    let enter = json!({"kind":"lockPointer","op":"enter","token":34,"y":0.22});
    let entered = json!({"kind":"lockPointer","op":"entered","token":34});
    let motion = json!({"kind":"lockPointer","op":"move","token":34,"dx":8,"dy":-6});
    for (field, value) in [
        ("token", json!(0)),
        ("token", json!(2147483648u64)),
        ("token", json!(true)),
        ("y", json!(-0.1)),
        ("y", json!("0.22")),
    ] {
        let mut invalid = enter.clone();
        invalid[field] = value;
        assert!(lock.route(true, true, &invalid).is_none());
    }
    assert!(lock.route(false, true, &enter).is_none());
    assert!(lock.route(true, false, &enter).is_none());
    assert_eq!(lock.route(true, true, &enter), Some(enter.clone()));
    assert!(lock.route(true, true, &motion).is_none());
    assert!(lock.route(true, true, &entered).is_none());
    assert_eq!(lock.route(false, true, &entered), Some(entered));
    for (field, value) in [
        ("op", json!("key")),
        ("op", json!("button")),
        ("op", json!("scroll")),
        ("op", json!("gesture")),
        ("dx", json!(32768)),
        ("dy", json!(-32769)),
        ("dx", json!(1.5)),
        ("dy", json!(null)),
        ("token", json!(35)),
    ] {
        let mut invalid = motion.clone();
        invalid[field] = value;
        assert!(lock.route(true, true, &invalid).is_none());
    }
    let mut extra = motion.clone();
    extra["event"] = json!({"type":"key","code":9});
    assert_eq!(lock.route(true, true, &extra), Some(motion.clone()));
    assert!(lock.route(false, true, &motion).is_none());
    assert!(lock.route(true, false, &motion).is_none());
    let offline = AtomicBool::new(false);
    assert!(can_deliver(&motion, &offline, &lock.token));
    let leave = json!({"kind":"lockPointer","op":"leave","token":34});
    assert_eq!(lock.route(true, false, &leave), Some(leave.clone()));
    assert!(!can_deliver(&motion, &offline, &lock.token));
    assert!(can_deliver(&leave, &offline, &lock.token));
}

#[test]
fn paired_lock_pointer_preserves_full_input_gate_and_releases_on_mode_change() {
    let f = Fixture::new();
    let (book, mini) = (f.endpoint("book"), f.endpoint("mini"));
    let pins = (
        Trust::ephemeral("book").unwrap(),
        Trust::ephemeral("mini").unwrap(),
    );
    let sessions = Sessions::start(&book, &mini, &pins);
    let ready = json!({"kind":"ready","ready":true});
    let locked =
        json!({"kind":"ready","ready":false,"reason":"session-inactive","lockPointer":true});
    let capability = json!({"kind":"lockPointerCapability","value":true});
    let online = json!({"kind":"online","value":true});
    book.emit(ready.clone());
    mini.emit(locked.clone());
    book.await_command(0, &capability);
    let key = json!({"kind":"input","event":{"type":"key","code":42}});
    book.emit(key.clone());
    let enter = json!({"kind":"lockPointer","op":"enter","token":7,"y":0.8});
    let entered = json!({"kind":"lockPointer","op":"entered","token":7});
    let motion = json!({"kind":"lockPointer","op":"move","token":7,"dx":-10,"dy":4});
    let give_back = json!({"kind":"lockPointer","op":"return","token":7,"y":0.4});
    book.emit(enter.clone());
    mini.await_command(0, &enter);
    mini.emit(entered.clone());
    book.await_command(0, &entered);
    book.emit(motion.clone());
    mini.await_command(0, &motion);
    mini.emit(give_back.clone());
    book.await_command(0, &give_back);
    assert!(!mini.commands().contains(&key) && !book.commands().contains(&online));

    let enter2 = json!({"kind":"lockPointer","op":"enter","token":8,"y":0});
    book.emit(enter2.clone());
    mini.await_command(0, &enter2);
    mini.emit(ready.clone());
    mini.await_command(0, &json!({"kind":"lockPointer","op":"leave","token":8}));
    book.await_command(0, &json!({"kind":"lockPointerCapability","value":false}));
    book.await_command(0, &online);
    let late = json!({"kind":"lockPointer","op":"entered","token":8});
    mini.emit(late.clone());
    let release = json!({"kind":"return","y":0.2});
    mini.emit(release.clone());
    book.await_command(0, &release);
    assert!(!book.commands().contains(&late));
    book.emit(key.clone());
    mini.await_command(0, &key);
    sessions.break_lane(0);
}

#[test]
fn locked_pointer_menu_requires_receipt_from_mini_and_forgets_old_attempts() {
    let mut state = Readiness::default();
    let mut lock = LockPointer::default();
    let ready = json!({"ready":true});
    state.update("book", &ready);
    state.update(
        "mini",
        &json!({"ready":false, "reason":"session-inactive", "lockPointer":true}),
    );
    let enter = json!({"op":"enter","token":5,"y":0.4});
    let reply = json!({"op":"return","token":5,"y":0.4});
    let available = "已连接 · mini 等待解锁或返回当前用户桌面 · 可向右推尝试移动指针 · 键盘不可用";
    let unconfirmed = "已连接 · mini 等待解锁或返回当前用户桌面 · 未确认指针移动 · 键盘不可用";
    let confirmed = "已连接 · mini 等待解锁或返回当前用户桌面 · 已确认指针移动 · 键盘不可用";
    assert_eq!(state.summary(lock.feedback), available);
    lock.route(true, true, &enter).unwrap();
    assert_eq!(state.summary(lock.feedback), available);
    lock.route(false, true, &reply).unwrap();
    assert_eq!(state.summary(lock.feedback), unconfirmed);

    lock.route(true, true, &json!({"op":"enter","token":6,"y":0.7}))
        .unwrap();
    assert_eq!(state.summary(lock.feedback), available);
    assert!(lock
        .route(false, true, &json!({"op":"entered","token":5}))
        .is_none());
    assert_eq!(state.summary(lock.feedback), available);
    lock.route(false, true, &json!({"op":"entered","token":6}))
        .unwrap();
    assert_eq!(state.summary(lock.feedback), confirmed);
    lock.route(false, true, &json!({"op":"return","token":6,"y":0.9}))
        .unwrap();
    assert_eq!(state.summary(lock.feedback), available);

    lock.route(true, true, &enter).unwrap();
    lock.route(false, true, &reply).unwrap();
    state.update("mini", &ready);
    lock.revoke();
    assert_eq!(
        state.summary(lock.feedback),
        "已连接 · 键鼠与有线剪贴板就绪"
    );
    state.update(
        "mini",
        &json!({"ready":false, "reason":"session-inactive", "lockPointer":true}),
    );
    assert_eq!(state.summary(lock.feedback), available);
    state.update(
        "mini",
        &json!({"ready":false, "reason":"secure-input", "lockPointer":true}),
    );
    assert_eq!(
        state.summary(lock.feedback),
        "已连接 · mini 安全输入已启用 · 可向右推尝试移动指针 · 键盘不可用"
    );
}

#[test]
fn desktop_gesture_reports_only_publish_direction_result_and_counts() {
    let valid = json!({"action":"spaceLeft","result":"shortcut-posted","left":1,"right":0});
    let mut extra = valid.clone();
    extra["unrelated"] = json!({"ignored":true});
    assert_eq!(desktop_receipt(&extra), Some(valid.clone()));
    for (field, value) in [
        ("action", json!("missionControl")),
        ("result", json!("unknown")),
        ("left", json!(-1)),
        ("right", json!(false)),
        ("left", json!(0)),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        assert!(desktop_receipt(&invalid).is_none());
    }
    let sends = DesktopGestureSends::default();
    for (kind, ty, action) in [
        ("input", "gesture", "missionControl"),
        ("input", "key", "spaceLeft"),
        ("clipboard", "gesture", "spaceLeft"),
        ("input", "gesture", "spaceRight"),
    ] {
        sends.written(&json!({"kind":kind, "event":{"type":ty,"action":action}}));
    }
    assert_eq!(sends.counts(), (0, 1));
}

#[test]
fn paired_desktop_gesture_diagnostics_track_delivery_without_resetting_input() {
    let f = Fixture::new();
    let (book, mini) = (f.endpoint("book"), f.endpoint("mini"));
    let pins = (
        Trust::ephemeral("book").unwrap(),
        Trust::ephemeral("mini").unwrap(),
    );
    let await_menu = |sent, receipt: Option<&Value>| {
        let expected = desktop_summary(sent, receipt);
        let started = Instant::now();
        loop {
            if book.desktop_menu.lock().unwrap().as_ref() == Some(&expected) {
                return;
            }
            assert!(started.elapsed() < DEADLINE, "missing menu: {expected}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    let sessions = Sessions::start(&book, &mini, &pins);
    let online = json!({"kind":"online","value":true});
    let ready = json!({"kind":"ready","ready":true});
    book.emit(ready.clone());
    mini.emit(ready.clone());
    book.await_command(0, &online);
    mini.await_command(0, &online);
    for action in ["spaceLeft", "spaceRight", "spaceLeft"] {
        book.emit(json!({"kind":"input","event":{"type":"gesture","action":action}}));
    }
    // A legacy mini can return a generic success, but no direction-specific receipt.
    mini.emit(json!({"kind":"ready","ready":true,"gesture":"shortcut-posted"}));
    await_menu((2, 1), None);
    for (action, result, left, right) in [
        ("spaceLeft", "shortcut-posted", 1, 0),
        ("spaceRight", "shortcut-disabled", 1, 1),
        ("spaceLeft", "shortcut-posted", 2, 1),
    ] {
        let receipt = json!({"action":action,"result":result,"left":left,"right":right});
        mini.emit(json!({"kind":"ready","ready":true,"desktopGesture":receipt}));
        await_menu((2, 1), Some(&receipt));
    }
    for ep in [&book, &mini] {
        assert_eq!(ep.commands().iter().filter(|v| *v == &online).count(), 1);
    }
    sessions.break_lane(0);
    assert!(book.desktop_menu.lock().unwrap().is_none());
    for ep in [&book, &mini] {
        ep.reset_input();
    }
    let sessions = Sessions::start(&book, &mini, &pins);
    await_menu((0, 0), None);
    sessions.break_lane(0);
}

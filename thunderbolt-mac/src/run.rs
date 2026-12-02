use super::{err, ui, Lanes};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tb_clipboard::Clipboard;

const PING: Duration = Duration::from_millis(250);
const LOST: Duration = Duration::from_secs(2);
const CONTROL_MAX: usize = 32 * 1024;
const WAKE_INTERVAL: Duration = Duration::from_secs(2);

// Only stable status codes cross the cable. Never forward helper error text.
const INPUT_BLOCKERS: &[(&str, &str)] = &[
    ("starting", "正在启动输入助手"),
    ("accessibility-permission", "等待辅助功能授权"),
    ("event-post-permission", "等待事件投递授权"),
    ("tap-user-disabled", "系统已暂停输入监听"),
    ("session-inactive", "等待解锁或返回当前用户桌面"),
    ("secure-input", "安全输入已启用"),
    ("event-tap-unavailable", "输入监听暂不可用"),
];

#[derive(Default)]
struct EndpointReadiness {
    reported: bool,
    ready: bool,
    blocker: Option<(&'static str, &'static str)>,
    gesture: Option<&'static str>,
}

impl EndpointReadiness {
    fn description(&self) -> &'static str {
        if self.ready {
            "就绪"
        } else if !self.reported {
            "等待状态"
        } else {
            self.blocker
                .map_or("未就绪，原因待确认", |(_, label)| label)
        }
    }
}

// Created anew for each authenticated pair of lanes. Legacy helpers/peers
// omit wakeDisplay, so they never receive the new control message.
#[derive(Default)]
struct Readiness {
    book: EndpointReadiness,
    mini: EndpointReadiness,
    mini_can_wake: bool,
    mini_console_locked: bool,
    mini_lock_pointer: bool,
    last_wake: Option<Instant>,
}
impl Readiness {
    fn update(&mut self, role: &str, report: &Value) -> Option<&'static str> {
        let (endpoint, gesture) = if role == "book" {
            (&mut self.book, book_gesture_status(&report["gesture"]))
        } else {
            self.mini_can_wake = report["wakeDisplay"] == true;
            let desktop_suspended = report["ready"] == false
                && matches!(
                    report["reason"].as_str(),
                    Some("session-inactive" | "secure-input")
                );
            // The session indication is informational; it grants no input capability.
            self.mini_console_locked = desktop_suspended && report["consoleLocked"] == true;
            self.mini_lock_pointer = desktop_suspended && report["lockPointer"] == true;
            (&mut self.mini, gesture_feedback(&report["gesture"]))
        };
        endpoint.reported = true;
        endpoint.ready = report["ready"] == true;
        endpoint.blocker = INPUT_BLOCKERS
            .iter()
            .copied()
            .find(|(code, _)| !endpoint.ready && Some(*code) == report["reason"].as_str());
        endpoint.gesture = gesture;
        endpoint.blocker.map(|(code, _)| code)
    }
    fn summary(&self, pointer: PointerFeedback) -> String {
        let mini = if self.mini_console_locked {
            "已锁屏"
        } else {
            self.mini.description()
        };
        if self.can_move_locked_pointer() {
            return format!("已连接 · mini {} · {} · 键盘不可用", mini, pointer.label());
        }
        if !self.online() {
            return format!("已连接 · Book {} · mini {}", self.book.description(), mini);
        }
        let mut text = String::from("已连接 · 键鼠与有线剪贴板就绪");
        for label in [self.book.gesture, self.mini.gesture].into_iter().flatten() {
            text.push_str(" · ");
            text.push_str(label);
        }
        text
    }
    fn online(&self) -> bool {
        self.book.ready && self.mini.ready
    }
    fn can_wake(&self) -> bool {
        self.book.ready && self.mini_can_wake
    }
    fn can_move_locked_pointer(&self) -> bool {
        self.book.ready && self.mini_lock_pointer
    }
    fn request_wake(&mut self, now: Instant) -> bool {
        if !self.can_wake()
            || self
                .last_wake
                .is_some_and(|t| now.duration_since(t) < WAKE_INTERVAL)
        {
            return false;
        }
        self.last_wake = Some(now);
        true
    }
}

fn needs_online(message: &Value) -> bool {
    matches!(
        message["kind"].as_str(),
        Some("input" | "clipboard" | "replay")
    ) || (message["kind"] == "focus" && message["remote"] != false)
}

// Only one edge entry may own the pointer. The token is shared with the two
// writers so revoking an entry also invalidates movements still in their queues.
#[derive(Default)]
struct LockPointer {
    token: Arc<AtomicU64>,
    feedback: PointerFeedback,
}

#[derive(Default, Copy, Clone, Eq, PartialEq)]
enum PointerFeedback {
    #[default]
    Available,
    Confirmed,
    Unconfirmed,
}

impl PointerFeedback {
    fn label(self) -> &'static str {
        match self {
            Self::Available => "可向右推尝试移动指针",
            Self::Confirmed => "已确认指针移动",
            Self::Unconfirmed => "未确认指针移动",
        }
    }
}

impl LockPointer {
    fn revoke(&mut self) -> u64 {
        self.feedback = PointerFeedback::Available;
        self.token.swap(0, Ordering::AcqRel)
    }

    fn route(&mut self, book: bool, permitted: bool, raw: &Value) -> Option<Value> {
        let token = raw["token"]
            .as_u64()
            .filter(|t| (1..=i32::MAX as u64).contains(t))?;
        let op = raw["op"].as_str()?;
        let current = self.token.load(Ordering::Acquire);
        let mut frame = json!({"kind":"lockPointer","op":op,"token":token});
        match (book, op) {
            (true, "enter") if permitted && current == 0 => {
                frame["y"] = unit_y(raw)?;
                self.feedback = PointerFeedback::Available;
                self.token.store(token, Ordering::Release);
            }
            (false, "entered")
                if permitted && current == token && self.feedback != PointerFeedback::Confirmed =>
            {
                self.feedback = PointerFeedback::Confirmed;
            }
            (true, "move")
                if permitted && current == token && self.feedback == PointerFeedback::Confirmed =>
            {
                for axis in ["dx", "dy"] {
                    frame[axis] = i16::try_from(raw[axis].as_i64()?).ok()?.into();
                }
            }
            (false, "return") if current == token => {
                frame["y"] = unit_y(raw)?;
                let confirmed = self.feedback == PointerFeedback::Confirmed;
                self.revoke();
                if !confirmed {
                    self.feedback = PointerFeedback::Unconfirmed;
                }
            }
            (true, "leave") if current == token => {
                self.revoke();
            }
            _ => return None,
        }
        Some(frame)
    }
}

fn unit_y(raw: &Value) -> Option<Value> {
    raw["y"].as_f64().filter(|v| (0.0..=1.0).contains(v))?;
    Some(raw["y"].clone())
}

fn can_deliver(frame: &Value, online: &AtomicBool, lock_token: &AtomicU64) -> bool {
    if frame["kind"] == "lockPointer" {
        return matches!(frame["op"].as_str(), Some("leave" | "return"))
            || frame["token"].as_u64() == Some(lock_token.load(Ordering::Acquire));
    }
    !needs_online(frame) || online.load(Ordering::Acquire)
}

fn book_gesture_status(raw: &Value) -> Option<&'static str> {
    match raw.as_str()? {
        "idle" => Some("Book 手势待用"),
        "awaiting-contacts" => Some("Book 等待触点"),
        "contact-frames" => Some("Book 已收到触点"),
        "four-finger-recognized" => Some("Book 已识别四指"),
        "unsupported-macos" | "unsupported-architecture" => Some("Book 系统暂不支持四指"),
        "unsupported-contact-layout" => Some("Book 触点格式暂不支持"),
        "no-built-in-trackpad" | "no-unique-built-in-trackpad" => Some("Book 无法选定内置触控板"),
        "device-busy" => Some("Book 触控板被占用"),
        "observer-unavailable"
        | "observer-start-failed"
        | "observer-stop-failed"
        | "gesture-tap-unavailable" => Some("Book 手势监听不可用"),
        _ => None,
    }
}

fn gesture_feedback(status: &Value) -> Option<&'static str> {
    match status.as_str()? {
        "shortcut-posted" => Some("mini 已发送手势快捷键"),
        "shortcut-disabled" => Some("mini 的对应系统快捷键已关闭"),
        "shortcut-unsupported" => Some("mini 的快捷键配置暂不支持"),
        "shortcut-busy" => Some("mini 正在按键或拖动，已跳过本次手势"),
        "shortcut-unavailable" => Some("mini 无法创建手势按键事件"),
        _ => None,
    }
}

fn desktop_direction(action: &Value) -> Option<&'static str> {
    match action.as_str()? {
        "spaceLeft" => Some("左"),
        "spaceRight" => Some("右"),
        _ => None,
    }
}

#[derive(Default)]
struct DesktopGestureSends {
    left: AtomicU64,
    right: AtomicU64,
}

impl DesktopGestureSends {
    fn written(&self, frame: &Value) {
        if frame["kind"] != "input" || frame["event"]["type"] != "gesture" {
            return;
        }
        match frame["event"]["action"].as_str() {
            Some("spaceLeft") => self.left.fetch_add(1, Ordering::Relaxed),
            Some("spaceRight") => self.right.fetch_add(1, Ordering::Relaxed),
            _ => return,
        };
    }

    fn counts(&self) -> (u64, u64) {
        (
            self.left.load(Ordering::Relaxed),
            self.right.load(Ordering::Relaxed),
        )
    }
}

// Allowlist this optional extension before it crosses the cable or reaches the menu.
fn desktop_receipt(raw: &Value) -> Option<Value> {
    let action = &raw["action"];
    desktop_direction(action)?;
    let result = &raw["result"];
    if gesture_feedback(result).is_none() && result != "input-blocked" {
        return None;
    }
    let (left, right) = (raw["left"].as_u64()?, raw["right"].as_u64()?);
    if (action == "spaceLeft" && left == 0) || (action == "spaceRight" && right == 0) {
        return None;
    }
    Some(json!({"action":action,"result":result,"left":left,"right":right}))
}

fn desktop_summary(sent: (u64, u64), receipt: Option<&Value>) -> String {
    let mut text = format!("切换桌面 · Book 已发送 左 {} 右 {}", sent.0, sent.1);
    if let Some(r) = receipt {
        let direction = desktop_direction(&r["action"]).unwrap();
        let feedback = gesture_feedback(&r["result"]).unwrap_or("mini 当前未接受输入");
        text.push_str(&format!(
            " · mini 已处理 左 {} 右 {} · 上次向{direction}，{feedback}",
            r["left"], r["right"]
        ));
    } else {
        text.push_str(" · 待 mini 回执");
    }
    text
}

enum Event {
    Local(Value),
    Peer(Value),
}
#[derive(Clone)]
struct Alive(Arc<AtomicBool>);
impl Alive {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
    fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    fn stop(&self) {
        self.0.store(false, Ordering::Release);
    }
    fn offer<T>(&self, tx: &SyncSender<T>, msg: T) {
        if matches!(
            tx.try_send(msg),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_))
        ) {
            // Losing an input transition can leave a key down. Close this session instead.
            self.stop();
        }
    }
}
struct InputProcess(std::process::Child);
impl Drop for InputProcess {
    fn drop(&mut self) {
        // Pipe EOF normally releases held inputs and restores the local cursor.
        for _ in 0..40 {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub(crate) fn session(
    role: &str,
    bin: &Path,
    validate: impl Fn() -> io::Result<()>,
    lanes: Lanes,
) -> io::Result<()> {
    let dir = env::var_os("HOME").ok_or_else(|| err("home directory unavailable"))?;
    let spool = Path::new(&dir)
        .join("Library/Caches/io.github.wiredkvm.thunderbolt")
        .join(role);
    fs::create_dir_all(&spool)?;
    drive(role, bin, &spool, lanes, validate, ui::desktop_gestures)
}
fn drive(
    role: &str,
    bin: &Path,
    spool: &Path,
    lanes: Lanes,
    validate: impl Fn() -> io::Result<()>,
    mut report_desktop: impl FnMut(Option<&str>),
) -> io::Result<()> {
    let mine = if role == "book" { "book" } else { "mini" };
    let other = if mine == "book" { "mini" } else { "book" };
    let Lanes { ctl, bulk, sockets } = lanes;
    let (mut cr, mut cw) = ctl.split();
    let (mut br, bw) = bulk.split();
    let alive = Alive::new();
    let online = Arc::new(AtomicBool::new(false));
    let mut lock_pointer = LockPointer::default();
    let (events, rx) = mpsc::sync_channel(512);
    let (network, wire) = mpsc::sync_channel::<Value>(512);
    let (commands, stdin) = mpsc::sync_channel::<Value>(512);
    let mut child = InputProcess(
        Command::new(bin.join("tb-input"))
            .arg(mine)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut child_in = child.0.stdin.take().ok_or_else(|| err("no input pipe"))?;
    let child_out = child.0.stdout.take().ok_or_else(|| err("no output pipe"))?;
    let clip = Arc::new(Clipboard::start(
        bin.join("tb-pasteboard"),
        spool.to_owned(),
        {
            let tx = network.clone();
            let a = alive.clone();
            let online = online.clone();
            move |control| {
                if online.load(Ordering::Acquire) {
                    a.offer(&tx, json!({"kind":"clipboard","body":control}))
                }
            }
        },
        {
            let a = alive.clone();
            let online = online.clone();
            let out = std::sync::Mutex::new(bw);
            move |frame| {
                if !a.get() || !online.load(Ordering::Acquire) {
                    return false;
                }
                let ok = out.lock().is_ok_and(|mut w| w.send(&frame).is_ok());
                if !ok {
                    a.stop()
                }
                ok
            }
        },
        {
            let tx = commands.clone();
            let a = alive.clone();
            move |token| a.offer(&tx, json!({"kind":"replay","side":mine,"token":token}))
        },
        {
            let tx = commands.clone();
            let a = alive.clone();
            move |remote| {
                a.offer(
                    &tx,
                    json!({"kind":"route","source":if remote {other} else {mine}}),
                )
            }
        },
    )?);
    let input_writer = thread::spawn({
        let a = alive.clone();
        let online = online.clone();
        let lock_token = lock_pointer.token.clone();
        move || {
            while a.get() {
                match stdin.recv_timeout(Duration::from_millis(50)) {
                    Ok(v) if !can_deliver(&v, &online, &lock_token) => continue,
                    Ok(v) => {
                        if writeln!(child_in, "{v}")
                            .and_then(|_| child_in.flush())
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
            let _ = writeln!(child_in, "{}", json!({"kind":"online","value":false}));
            a.stop()
        }
    });
    let input_reader = thread::spawn({
        let a = alive.clone();
        let tx = events.clone();
        move || {
            for row in BufReader::new(child_out).lines().map_while(Result::ok) {
                if !a.get() || row.len() > CONTROL_MAX {
                    break;
                }
                match serde_json::from_str(&row) {
                    Ok(v) => a.offer(&tx, Event::Local(v)),
                    Err(_) => break,
                }
            }
            a.stop()
        }
    });
    let peer_reader = thread::spawn({
        let a = alive.clone();
        let tx = events.clone();
        move || {
            while a.get() {
                let Ok(bytes) = cr.recv() else { break };
                if bytes.len() > CONTROL_MAX {
                    break;
                }
                if let Ok(v) = serde_json::from_slice(&bytes) {
                    a.offer(&tx, Event::Peer(v))
                } else {
                    break;
                }
            }
            a.stop()
        }
    });
    let desktop_sends = Arc::new(DesktopGestureSends::default());
    let peer_writer = thread::spawn({
        let a = alive.clone();
        let online = online.clone();
        let lock_token = lock_pointer.token.clone();
        let sends = desktop_sends.clone();
        move || {
            while a.get() {
                match wire.recv_timeout(Duration::from_millis(50)) {
                    Ok(v) if !can_deliver(&v, &online, &lock_token) => continue,
                    Ok(v) => {
                        if cw.send(v.to_string().as_bytes()).is_err() {
                            break;
                        }
                        if mine == "book" {
                            sends.written(&v);
                            if v["kind"] == "wakeDisplay" {
                                ui::emit(
                                    json!({"event":"connectionPhase","phase":"display-wake-sent"}),
                                );
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
            a.stop()
        }
    });
    let data_reader = thread::spawn({
        let a = alive.clone();
        let online = online.clone();
        let c = clip.clone();
        move || {
            while a.get() {
                match br.recv() {
                    Ok(frame) if online.load(Ordering::Acquire) => c.bulk(frame),
                    Ok(_) => (),
                    Err(_) => break,
                }
            }
            a.stop()
        }
    });
    let mut last_peer = Instant::now();
    let mut tick = Instant::now();
    let mut verified = Instant::now();
    let mut readiness = Readiness::default();
    let mut last_status = String::new();
    let mut update_status = |readiness: &Readiness, pointer: PointerFeedback| {
        let status = readiness.summary(pointer);
        if status != last_status {
            ui::status(&status);
            last_status = status;
        }
    };
    let mut announced_online = None;
    let mut receipt = None;
    let mut menu_dirty = false;
    let mut last_sent = (0, 0);
    if mine == "book" {
        report_desktop(Some(&desktop_summary(last_sent, None)));
    }
    let result = (|| -> io::Result<()> {
        while alive.get() {
            if tick.elapsed() >= PING {
                if last_peer.elapsed() > LOST {
                    return Err(err("对端心跳超时"));
                }
                alive.offer(&network, json!({"kind":"ping"}));
                if mine == "book" {
                    let sent = desktop_sends.counts();
                    if menu_dirty || last_sent != sent {
                        report_desktop(Some(&desktop_summary(sent, receipt.as_ref())));
                        last_sent = sent;
                        menu_dirty = false;
                    }
                }
                tick = Instant::now();
            }
            if verified.elapsed() >= Duration::from_secs(3) {
                validate()?;
                verified = Instant::now()
            }
            let (local, v) = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Local(v)) => (true, v),
                Ok(Event::Peer(v)) => {
                    last_peer = Instant::now();
                    (false, v)
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            };
            if v["kind"] == "ready" {
                let was_wake_capable = readiness.can_wake();
                let was_pointer_capable = readiness.can_move_locked_pointer();
                let blocker = readiness.update(if local { mine } else { other }, &v);
                let now_online = readiness.online();
                let was_online = online.swap(now_online, Ordering::AcqRel);
                let incoming_receipt = if (local && mine == "mini") || (!local && mine == "book") {
                    desktop_receipt(&v["desktopGesture"])
                } else {
                    None
                };
                if !local
                    && mine == "book"
                    && incoming_receipt.is_some()
                    && receipt != incoming_receipt
                {
                    receipt.clone_from(&incoming_receipt);
                    menu_dirty = true;
                }
                if local {
                    let mut report = json!({"kind":"ready","ready":v["ready"] == true});
                    if let Some(code) = blocker {
                        report["reason"] = code.into();
                    }
                    if mine == "mini" && readiness.mini_can_wake {
                        report["wakeDisplay"] = true.into();
                    }
                    if mine == "mini" && readiness.mini_console_locked {
                        report["consoleLocked"] = true.into();
                    }
                    if mine == "mini" && readiness.mini_lock_pointer {
                        report["lockPointer"] = true.into();
                    }
                    if mine == "mini" && gesture_feedback(&v["gesture"]).is_some() {
                        report["gesture"] = v["gesture"].clone();
                    }
                    if let Some(r) = incoming_receipt {
                        report["desktopGesture"] = r;
                    }
                    alive.offer(&network, report);
                }
                if now_online != was_online {
                    if now_online {
                        clip.online()
                    } else {
                        clip.disconnect()
                    }
                }
                if announced_online != Some(now_online) {
                    alive.offer(&commands, json!({"kind":"online","value":now_online}));
                    if now_online {
                        ui::emit(json!({"event":"connectionPhase","phase":"input-ready"}));
                    }
                    announced_online = Some(now_online);
                }
                if mine == "book" && was_wake_capable != readiness.can_wake() {
                    alive.offer(
                        &commands,
                        json!({"kind":"wakeCapability","value":readiness.can_wake()}),
                    );
                }
                let pointer_capable = readiness.can_move_locked_pointer();
                if was_pointer_capable != pointer_capable {
                    if !pointer_capable {
                        let token = lock_pointer.revoke();
                        if mine == "mini" && token != 0 {
                            alive.offer(
                                &commands,
                                json!({"kind":"lockPointer","op":"leave","token":token}),
                            );
                        }
                    }
                    if mine == "book" {
                        alive.offer(
                            &commands,
                            json!({"kind":"lockPointerCapability","value":pointer_capable}),
                        );
                    }
                }
                update_status(&readiness, lock_pointer.feedback);
                continue;
            }
            if v["kind"] == "lockPointer" {
                let previous = lock_pointer.feedback;
                if let Some(frame) = lock_pointer.route(
                    local == (mine == "book"),
                    readiness.can_move_locked_pointer(),
                    &v,
                ) {
                    alive.offer(if local { &network } else { &commands }, frame);
                    if lock_pointer.feedback != previous {
                        update_status(&readiness, lock_pointer.feedback);
                    }
                }
                continue;
            }
            // An edge can race with the mini locking after Book last saw it ready.
            // Downgrade that entry to the same wake-only request as a locked edge.
            let locked_entry = v["kind"] == "focus" && v["remote"] == true && !readiness.online();
            if v["kind"] == "wakeDisplay" || locked_entry {
                if local == (mine == "book") && readiness.request_wake(Instant::now()) {
                    alive.offer(
                        if local { &network } else { &commands },
                        json!({"kind":"wakeDisplay"}),
                    );
                }
                continue;
            }
            if needs_online(&v) && !readiness.online() {
                continue;
            }
            if local {
                match v["kind"].as_str() {
                    Some("input" | "focus") if mine == "book" => alive.offer(&network, v),
                    Some("return") if mine == "mini" => alive.offer(&network, v),
                    Some("select") if readiness.online() && v["side"] == mine => {
                        clip.select_at(v["op"] == "cut", v["baseline"].as_i64())
                    }
                    Some("paste") if readiness.online() && v["side"] == mine => {
                        if let Some(token) = v["token"].as_u64() {
                            clip.paste(token)
                        }
                    }
                    Some("cancel") => {
                        if let Some(token) = v["token"].as_u64() {
                            clip.cancel_paste(token)
                        }
                    }
                    _ => {}
                }
            } else {
                match v["kind"].as_str() {
                    Some("ping") => {}
                    Some("input" | "focus") if mine == "mini" => alive.offer(&commands, v),
                    Some("return") if mine == "book" => alive.offer(&commands, v),
                    Some("clipboard") => clip
                        .peer(serde_json::from_value(v["body"].clone()).map_err(io::Error::other)?),
                    _ => return Err(err("unexpected peer control message")),
                }
            }
        }
        Err(err("连接或输入进程已结束"))
    })();
    online.store(false, Ordering::Release);
    lock_pointer.revoke();
    alive.stop();
    if mine == "book" {
        report_desktop(None);
    }
    for s in sockets {
        let _ = s.shutdown(Shutdown::Both);
    }
    clip.disconnect();
    drop(commands);
    drop(network);
    drop(events);
    // Do not wait for a blocked helper pipe before reaping the child.
    drop(child);
    let _ = input_writer.join();
    let _ = input_reader.join();
    let _ = peer_reader.join();
    let _ = peer_writer.join();
    let _ = data_reader.join();
    result
}
#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;

use crate::{
    route::Route,
    wire::{decode_control, encode_control, Event},
};
use std::os::windows::process::CommandExt;
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use wiredkvm_windows_clipboard::{Engine, Role};
use wiredkvm_windows_usb::{Device, Port, Role as UsbRole};

struct Ui {
    route: Route,
    events: Receiver<(u64, String)>,
    generation: u64,
}
struct Runtime {
    inputs: SyncSender<(u64, Event)>,
    clock: Instant,
    ui_tick_ms: AtomicU64,
    commands: SyncSender<(u64, String)>,
    ui: Mutex<Ui>,
    online: AtomicBool,
    clipboard_ready: AtomicBool,
    stop: AtomicBool,
    release: AtomicU64,
    link: AtomicU64,
    clip_session: AtomicU64,
}
static RUN: OnceLock<Arc<Runtime>> = OnceLock::new();
static WORKERS: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());
fn pause(ms: u64) {
    thread::sleep(Duration::from_millis(ms))
}
fn error(msg: &str) -> io::Error {
    io::Error::other(msg)
}
fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
fn init_session() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    (now ^ ((std::process::id() as u64) << 32)).max(1)
}
#[no_mangle]
pub extern "C" fn wk_controller_attached() -> bool {
    Device::discover(UsbRole::Controller).is_ok()
}

#[no_mangle]
pub extern "C" fn wk_start(is_target: bool) -> bool {
    if RUN.get().is_some() {
        return false;
    }
    let (inputs, input_rx) = mpsc::sync_channel(512);
    let (commands, cmd_rx) = mpsc::sync_channel(128);
    let (event_tx, events) = mpsc::sync_channel(128);
    let rt = Arc::new(Runtime {
        inputs,
        clock: Instant::now(),
        ui_tick_ms: AtomicU64::new(0),
        commands,
        ui: Mutex::new(Ui {
            route: Route::default(),
            events,
            generation: 0,
        }),
        online: AtomicBool::new(false),
        clipboard_ready: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        release: AtomicU64::new(1),
        link: AtomicU64::new(0),
        clip_session: AtomicU64::new(0),
    });
    if RUN.set(rt.clone()).is_err() {
        return false;
    }
    let (incoming, from_board) = mpsc::sync_channel(256);
    let (to_board, outgoing) = mpsc::sync_channel(256);
    let mut workers = WORKERS.lock().unwrap();
    if !is_target {
        let r = rt.clone();
        workers.push(thread::spawn(move || {
            while !r.stop.load(SeqCst) {
                let _ = controller(&r, &input_rx, &incoming, &outgoing);
                r.online.store(false, SeqCst);
                r.link.fetch_add(1, SeqCst);
                r.release.fetch_add(1, SeqCst);
                pause(350);
            }
        }));
    }
    workers.push(thread::spawn(move || {
        while !rt.stop.load(SeqCst) {
            if is_target || rt.online.load(SeqCst) {
                let _ = clipboard(&rt, is_target, &cmd_rx, &event_tx, &from_board, &to_board);
                rt.clipboard_ready.store(false, SeqCst);
                rt.clip_session.fetch_add(1, SeqCst);
            }
            pause(450);
        }
    }));
    true
}
#[no_mangle]
pub extern "C" fn wk_stop() {
    if let Some(r) = RUN.get() {
        if r.stop.swap(true, SeqCst) {
            return;
        }
        r.release.fetch_add(1, SeqCst);
        for worker in std::mem::take(&mut *WORKERS.lock().unwrap()) {
            let _ = worker.join();
        }
        wiredkvm_windows_clipboard::shutdown_explorer();
    }
}
#[no_mangle]
pub extern "C" fn wk_online() -> bool {
    RUN.get().is_some_and(|r| r.online.load(SeqCst))
}
#[no_mangle]
pub extern "C" fn wk_clipboard_ready() -> bool {
    RUN.get().is_some_and(|r| r.clipboard_ready.load(SeqCst))
}
#[no_mangle]
pub extern "C" fn wk_release() {
    if let Some(r) = RUN.get() {
        r.release.fetch_add(1, SeqCst);
    }
}
#[no_mangle]
pub extern "C" fn wk_input(k: u8, a: i32, b: i32) -> bool {
    let Some(r) = RUN.get() else { return false };
    if !r.online.load(SeqCst) || !ui_healthy(r) {
        return false;
    }
    if r.inputs
        .try_send((r.release.load(SeqCst), Event(k, a, b)))
        .is_ok()
    {
        return true;
    }
    r.online.store(false, SeqCst);
    r.release.fetch_add(1, SeqCst);
    false
}
fn submit(rt: &Runtime, line: String) -> bool {
    rt.commands
        .try_send((rt.clip_session.load(SeqCst), line))
        .is_ok()
}
#[no_mangle]
pub extern "C" fn wk_context(side: u8) {
    if let Some(r) = RUN.get() {
        let mut ui = r.ui.lock().unwrap();
        let line = ui.route.context(side.min(1));
        submit(r, line);
    }
}
#[no_mangle]
pub extern "C" fn wk_select(cut: bool) {
    if let Some(r) = RUN.get() {
        let mut ui = r.ui.lock().unwrap();
        let line = ui.route.select(cut);
        submit(r, line);
    }
}
#[no_mangle]
pub extern "C" fn wk_paste(hwnd: usize, revision: u32) -> bool {
    let Some(r) = RUN.get() else { return false };
    let mut ui = r.ui.lock().unwrap();
    if ui.generation != r.clip_session.load(SeqCst) {
        return false;
    }
    ui.route
        .paste(hwnd as u64, revision)
        .is_some_and(|line| submit(r, line))
}
#[no_mangle]
pub extern "C" fn wk_cancel() {
    if let Some(r) = RUN.get() {
        let mut ui = r.ui.lock().unwrap();
        if let Some(line) = ui.route.cancel() {
            submit(r, line);
        }
    }
}
/// -1 no replay, 0 local paste, 1 target HID paste. Called on the UI thread.
#[no_mangle]
pub extern "C" fn wk_poll(hwnd: usize, revision: u32) -> i32 {
    let Some(r) = RUN.get() else { return -1 };
    r.ui_tick_ms
        .store(r.clock.elapsed().as_millis() as u64 + 1, SeqCst);
    let mut ui = r.ui.lock().unwrap();
    let gen = r.clip_session.load(SeqCst);
    if ui.generation != gen {
        ui.route.reset();
        ui.generation = gen;
    }
    let mut replay = -1;
    while let Ok((generation, line)) = ui.events.try_recv() {
        if gen != generation {
            continue;
        }
        let mut w = line.split_whitespace();
        match w.next() {
            Some("WKCLIP_LINK") if w.next() == Some("1") => {
                if !ui.route.linked {
                    ui.route.linked = true;
                    let side = ui.route.side;
                    let cmd = ui.route.context(side);
                    submit(r, cmd);
                }
            }
            Some("WKCLIP_RESET") => {
                ui.route.reset();
                replay = -1;
            }
            Some("WKCLIP_ROUTE") => {
                if let Some(projection) = w.next() {
                    ui.route.projection(projection)
                }
            }
            Some("WKCLIP_RESULT") => {
                if let Some(id) = w.next().and_then(|v| v.parse().ok()) {
                    let ready = w.next() == Some("ready");
                    let matched = ui.route.side == 1
                        || w.next().and_then(|v| v.parse::<u32>().ok()) == Some(revision);
                    if ui.route.result(id, ready && matched, hwnd as u64) {
                        replay = i32::from(ui.route.side)
                    }
                }
            }
            _ => {}
        }
    }
    replay
}

struct CommandPort {
    io: Port,
    buffer: Vec<u8>,
    seq: u16,
    gen: u64,
}
impl CommandPort {
    // Read even when the user is idle. Clipboard control frames can arrive
    // independently of WK1 command ACKs on the same CDC interface.
    fn receive(
        &mut self,
        incoming: &SyncSender<(u64, [u8; 64])>,
        expect: Option<u16>,
    ) -> io::Result<Option<bool>> {
        let mut buf = [0; 2048];
        match self.io.read(&mut buf) {
            Ok(n) => self.buffer.extend_from_slice(&buf[..n]),
            Err(e) if !transient(&e) => return Err(e),
            _ => {}
        }
        let mut reply = None;
        while let Some(at) = self.buffer.iter().position(|b| *b == b'\n') {
            let bytes: Vec<_> = self.buffer.drain(..=at).collect();
            let Ok(row) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let line = row.trim_end();
            if let Some(frame) = decode_control(line) {
                let _ = incoming.try_send((self.gen, frame));
            } else if let Some((kind, value)) = line.split_once(',') {
                if kind == "ERR" {
                    return Err(error("board rejected command"));
                }
                if expect.is_some() && value.parse::<u16>().ok() == expect {
                    match kind {
                        "ACK" => reply = Some(true),
                        "WAIT" => reply = Some(false),
                        _ => {}
                    }
                }
            }
        }
        if self.buffer.len() > 8192 {
            return Err(error("invalid line length"));
        }
        Ok(reply)
    }
    fn send(&mut self, event: Event, incoming: &SyncSender<(u64, [u8; 64])>) -> io::Result<bool> {
        self.seq = self.seq.wrapping_add(1);
        write_bounded(&mut self.io, event.encode(self.seq).as_bytes())?;
        let end = Instant::now() + Duration::from_millis(250);
        loop {
            if let Some(ready) = self.receive(incoming, Some(self.seq))? {
                return Ok(ready);
            }
            if Instant::now() >= end {
                return Err(error("board reply timeout"));
            }
            pause(1);
        }
    }
}
fn write_bounded(port: &mut Port, mut bytes: &[u8]) -> io::Result<()> {
    let end = Instant::now() + Duration::from_millis(250);
    while !bytes.is_empty() {
        match port.write(bytes) {
            Ok(n) if n > 0 => bytes = &bytes[n..],
            Err(e) if !transient(&e) => return Err(e),
            _ => pause(1),
        }
        if !bytes.is_empty() && Instant::now() >= end {
            return Err(error("write stalled"));
        }
    }
    Ok(())
}
// The independent USB health probe keeps the board alive even when the
// Windows message loop stalls. Revoke held HID state on a missing UI tick.
fn ui_healthy(r: &Runtime) -> bool {
    let tick = r.ui_tick_ms.load(SeqCst);
    tick != 0 && (r.clock.elapsed().as_millis() as u64 + 1).saturating_sub(tick) < 1000
}

fn controller(
    r: &Runtime,
    inputs: &Receiver<(u64, Event)>,
    incoming: &SyncSender<(u64, [u8; 64])>,
    outgoing: &Receiver<(u64, [u8; 64])>,
) -> io::Result<()> {
    let board = Device::discover(UsbRole::Controller)?;
    let gen = r.link.fetch_add(1, SeqCst) + 1;
    let mut port = CommandPort {
        io: board.open_control()?,
        seq: 0,
        buffer: Vec::new(),
        gen,
    };
    for e in [
        Event(b'P', 0, 0),
        Event(b'O', 1, 0),
        Event(b'S', 0, 0),
        Event(b'Q', 0, 0),
        Event(b'R', 0, 0),
    ] {
        if !port.send(e, incoming)? {
            return Err(error("target not ready"));
        }
    }
    let mut epoch = r.release.load(SeqCst);
    r.online.store(true, SeqCst);
    let mut last = Instant::now();
    let mut backlog = VecDeque::new();
    let mut ui_was_healthy = false;
    while !r.stop.load(SeqCst) && r.online.load(SeqCst) {
        let healthy = ui_healthy(r);
        if ui_was_healthy && !healthy {
            r.release.fetch_add(1, SeqCst);
        }
        ui_was_healthy = healthy;
        let next = r.release.load(SeqCst);
        if next != epoch {
            epoch = next;
            backlog.clear();
            if !port.send(Event(b'R', 0, 0), incoming)? {
                break;
            }
        }
        if last.elapsed() >= Duration::from_millis(80) {
            if !port.send(Event(b'S', 0, 0), incoming)? {
                break;
            }
            last = Instant::now();
        }
        for (stamp, event) in inputs.try_iter().take(64) {
            if stamp == epoch {
                if event.0 == b'A' && backlog.back().is_some_and(|e: &Event| e.0 == b'A') {
                    backlog.pop_back();
                }
                backlog.push_back(event);
                if backlog.len() > 512 {
                    return Err(error("input backlog exceeded"));
                }
            }
        }
        if let Some(event) = backlog.pop_front() {
            if epoch == r.release.load(SeqCst) && !port.send(event, incoming)? {
                break;
            }
        }
        for (stamp, frame) in outgoing.try_iter().take(2) {
            if stamp == gen {
                write_bounded(&mut port.io, encode_control(&frame).as_bytes())?;
            }
        }
        port.receive(incoming, None)?;
        if backlog.is_empty() {
            pause(1)
        }
    }
    let _ = port.send(Event(b'R', 0, 0), incoming);
    Ok(())
}

fn clipboard(
    r: &Runtime,
    target: bool,
    commands: &Receiver<(u64, String)>,
    events: &SyncSender<(u64, String)>,
    incoming: &Receiver<(u64, [u8; 64])>,
    outgoing: &SyncSender<(u64, [u8; 64])>,
) -> io::Result<()> {
    let gen = r.link.load(SeqCst);
    let cg = r.clip_session.fetch_add(1, SeqCst) + 1;
    let device = Device::discover(if target {
        UsbRole::Target
    } else {
        UsbRole::Controller
    })?;
    if !target {
        let dir = std::env::current_exe()?
            .parent()
            .ok_or_else(|| error("no application directory"))?
            .to_path_buf();
        let mut loader = Command::new(dir.join("wiredkvm-cable-loader.exe"))
            .creation_flags(0x08000000) // CREATE_NO_WINDOW for the console loader.
            .arg("--load")
            .arg(dir.join("mac-cable-program.bin"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?;
        loop {
            if let Some(status) = loader.try_wait()? {
                if !status.success() {
                    return Err(error("source disk unavailable"));
                }
                break;
            }
            if r.stop.load(SeqCst) || gen != r.link.load(SeqCst) {
                let _ = loader.kill();
                let _ = loader.wait();
                return Ok(());
            }
            pause(30);
        }
    }
    let mut files = device.open_files()?;
    let mut hid = if target {
        Some(device.open_clipboard_hid()?)
    } else {
        None
    };
    let mut engine = Engine::new(
        if target { Role::Target } else { Role::Host },
        init_session(),
    );
    let since = Instant::now();
    let mut readbuf = [0u8; 32768];
    let mut carry = Vec::with_capacity(readbuf.len() + 512);
    let mut pending = None;
    let mut bytes = Vec::new();
    let mut offset = 0;
    while !r.stop.load(SeqCst) && (target || gen == r.link.load(SeqCst)) {
        let mut work = false;
        for (stamp, cmd) in commands.try_iter().take(32) {
            if stamp == cg {
                engine.command(&cmd);
                work = true
            }
        }
        for _ in 0..16 {
            let msg = if let Some(h) = hid.as_mut() {
                match h.read_frame() {
                    Ok(f) => Some(f),
                    Err(e) if transient(&e) => None,
                    Err(e) => return Err(e),
                }
            } else {
                incoming
                    .try_recv()
                    .ok()
                    .and_then(|(stamp, f)| (stamp == gen).then_some(f))
            };
            if let Some(frame) = msg {
                engine.control(&frame);
                work = true
            } else {
                break;
            }
        }
        match files.read(&mut readbuf) {
            Ok(n) if n > 0 => {
                carry.extend_from_slice(&readbuf[..n]);
                let n = carry.len() / 512 * 512;
                for frame in carry[..n].chunks_exact(512) {
                    engine.bulk(frame.try_into().unwrap());
                }
                carry.drain(..n);
                work = true
            }
            Err(e) if !transient(&e) => return Err(e),
            _ => {}
        }
        engine.tick(since.elapsed().as_millis() as u64);
        r.clipboard_ready.store(engine.peer_ready(), SeqCst);
        for _ in 0..16 {
            let Some(frame) = pending.take().or_else(|| engine.pop_control()) else {
                break;
            };
            let sent = if let Some(h) = hid.as_mut() {
                match h.write_frame(&frame) {
                    Ok(()) => true,
                    Err(e) if transient(&e) => false,
                    Err(e) => return Err(e),
                }
            } else {
                outgoing.try_send((gen, frame)).is_ok()
            };
            if !sent {
                pending = Some(frame);
                break;
            }
            work = true;
        }
        if offset == bytes.len() {
            bytes.clear();
            offset = 0;
            for _ in 0..64 {
                let Some(f) = engine.pop_bulk() else { break };
                bytes.extend_from_slice(&f);
            }
        }
        if offset < bytes.len() {
            match files.write(&bytes[offset..]) {
                Ok(n) => {
                    offset += n;
                    work |= n > 0
                }
                Err(e) if !transient(&e) => return Err(e),
                _ => {}
            }
        }
        while let Some(evt) = engine.pop_event() {
            if !target {
                events
                    .try_send((cg, evt))
                    .map_err(|_| error("clipboard events stalled"))?;
            }
        }
        if !work {
            pause(1)
        }
    }
    engine.disconnect();
    Ok(())
}

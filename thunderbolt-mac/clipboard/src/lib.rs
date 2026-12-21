//! On-demand, bidirectional pasteboard transfer. The caller owns focus and replays
//! a suppressed paste only when its original token still identifies the target.
mod digest;
mod finder;
mod portal;
use finder::Phase;
mod stream;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender, SyncSender},
    Arc, Mutex,
};
use std::thread::{self, Thread};
use std::time::{Duration, Instant, SystemTime};
use stream::{invalid, Receive};

// Allow the native mount helper (12 s) to complete before falling back to staging.
const FINDER_SETUP_TIMEOUT: Duration = Duration::from_secs(14);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct Stamp(u64, u64);
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Control {
    Hello {
        clock: u64,
    },
    Preparing {
        stamp: Stamp,
    },
    Select {
        stamp: Stamp,
        revision: i64,
        transferable: bool,
        blocked: bool,
    },
    StreamReady {
        id: u64,
    },
    Request {
        id: u64,
        revision: i64,
        #[serde(default)]
        finder: bool,
    },
    Cancel {
        id: u64,
    },
    Failed {
        id: u64,
    },
}
#[derive(Deserialize, Clone)]
struct Info {
    revision: i64,
    owned: bool,
    usable: bool,
    target: String,
    #[serde(default)]
    finder: bool,
}
struct Hooks {
    control: Box<dyn Fn(Control) + Send + Sync>,
    bulk: Box<dyn Fn(Vec<u8>) -> bool + Send + Sync>,
    replay: Box<dyn Fn(u64) + Send + Sync>,
    route: Box<dyn Fn(bool) + Send + Sync>,
}
enum Event {
    Online,
    Offline,
    Select(bool, Option<i64>),
    Paste(u64, u64),
    Cancel(Option<u64>),
    Ready(u64, Sender<bool>),
    Applied(u64, Option<Info>),
    Portal(u32, portal::Message),
    PortalPublished(u64, Option<Info>),
    Promoted(u64, u64, i64, Option<Info>),
    Peer(Control),
    Observed(Info),
    Sent(u64, bool),
    Stop,
}
#[derive(Clone)]
struct Queue {
    tx: Sender<Event>,
    actor: Thread,
}
impl Queue {
    fn push(&self, event: Event) {
        let _ = self.tx.send(event);
        self.actor.unpark();
    }
}
#[derive(Default)]
struct Intent {
    serial: u64,
    token: Option<u64>,
}
type Fence = Arc<Mutex<Intent>>;
pub struct Clipboard {
    intent: Fence,
    queue: Queue,
    data: SyncSender<Vec<u8>>,
}
impl Clipboard {
    pub fn start(
        helper: PathBuf,
        spool: PathBuf,
        control_tx: impl Fn(Control) + Send + Sync + 'static,
        bulk_tx: impl Fn(Vec<u8>) -> bool + Send + Sync + 'static,
        replay: impl Fn(u64) + Send + Sync + 'static,
        route: impl Fn(bool) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        if !fs::metadata(&helper)?.is_file() {
            return Err(invalid("pasteboard helper missing"));
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&spool)?;
        let spool = spool.join("tb-clipboard-v1");
        match fs::DirBuilder::new().mode(0o700).create(&spool) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let m = fs::symlink_metadata(&spool)?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(invalid("unsafe clipboard staging directory"));
        }
        let seed = unique()?;
        let hooks = Arc::new(Hooks {
            control: Box::new(control_tx),
            bulk: Box::new(bulk_tx),
            replay: Box::new(replay),
            route: Box::new(route),
        });
        let (tx, events) = mpsc::channel();
        let (data, frames) = mpsc::sync_channel(12);
        let intent = Fence::default();
        let gate = intent.clone();
        let tx2 = tx.clone();
        let task = thread::Builder::new()
            .name("tb-clipboard".into())
            .spawn(move || {
                let queue = Queue {
                    tx: tx2,
                    actor: thread::current(),
                };
                let watcher = Watcher::start(helper.clone(), queue.clone());
                Actor::new(helper, spool, seed, queue, hooks, gate).run(events, frames);
                drop(watcher);
            })?;
        let queue = Queue {
            tx,
            actor: task.thread().clone(),
        };
        Ok(Self {
            queue,
            data,
            intent,
        })
    }
    pub fn online(&self) {
        self.queue.push(Event::Online)
    }
    pub fn disconnect(&self) {
        self.invalidate(None);
        self.queue.push(Event::Offline)
    }
    pub fn select(&self, cut: bool) {
        self.select_at(cut, None)
    }
    pub fn select_at(&self, cut: bool, baseline: Option<i64>) {
        self.invalidate(None);
        self.queue.push(Event::Select(cut, baseline))
    }
    pub fn paste(&self, token: u64) {
        let mut i = self.intent.lock().unwrap();
        i.serial = i.serial.wrapping_add(1);
        i.token = Some(token);
        self.queue.push(Event::Paste(token, i.serial))
    }
    fn invalidate(&self, token: Option<u64>) -> bool {
        let mut i = self.intent.lock().unwrap();
        if token.is_some() && i.token != token {
            return false;
        }
        i.serial = i.serial.wrapping_add(1);
        i.token = None;
        true
    }
    pub fn cancel(&self) {
        self.invalidate(None);
        self.queue.push(Event::Cancel(None))
    }
    pub fn cancel_paste(&self, token: u64) {
        if self.invalidate(Some(token)) {
            self.queue.push(Event::Cancel(Some(token)))
        }
    }
    pub fn peer(&self, c: Control) {
        self.queue.push(Event::Peer(c))
    }
    /// Call from the dedicated bulk reader only. Backpressure bounds resident memory.
    pub fn bulk(&self, frame: Vec<u8>) {
        if frame.len() <= stream::CHUNK + 41 {
            let _ = self.data.send(frame);
            self.queue.actor.unpark();
        }
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        self.invalidate(None);
        self.queue.push(Event::Stop)
    }
}
fn unique() -> io::Result<u64> {
    let mut bytes = [0; 8];
    getrandom::getrandom(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(u64::from_ne_bytes(bytes).max(1))
}
fn stage(spool: &Path, kind: &str) -> io::Result<PathBuf> {
    let p = spool.join(format!("{kind}-{:016x}-{}", unique()?, std::process::id()));
    stream::private_dir(&p)?;
    Ok(p)
}
fn info(helper: &Path) -> io::Result<Info> {
    let out = Command::new(helper).arg("info").output()?;
    if !out.status.success() {
        return Err(invalid("cannot observe pasteboard"));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn end_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}
struct Watcher {
    done: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}
impl Watcher {
    fn start(helper: PathBuf, queue: Queue) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let stop = done.clone();
        let slot = child.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                if let Ok(mut p) = Command::new(&helper)
                    .arg("watch")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()
                {
                    let mut guard = slot.lock().unwrap();
                    if stop.load(Ordering::Acquire) {
                        end_child(&mut p);
                        break;
                    }
                    let stdout = p.stdout.take().unwrap();
                    *guard = Some(p);
                    drop(guard);
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        if let Ok(i) = serde_json::from_str(&line) {
                            queue.push(Event::Observed(i))
                        }
                    }
                    if let Some(mut p) = slot.lock().unwrap().take() {
                        end_child(&mut p)
                    }
                }
                thread::sleep(Duration::from_millis(400));
            }
        });
        Self { done, child }
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(mut p) = self.child.lock().unwrap().take() {
            end_child(&mut p)
        }
    }
}
struct Tx {
    ready: SyncSender<()>,
    id: u64,
    cancel: Arc<AtomicBool>,
}
struct Rx {
    finder: bool,
    phase: Phase,
    published: u64,
    serial: u64,
    applying: bool,
    id: u64,
    token: u64,
    revision: i64,
    source: i64,
    target: String,
    stream: Receive,
    last: Instant,
    progress: Instant,
    panel: Option<Child>,
}
impl Rx {
    fn stop_panel(&mut self) {
        if let Some(mut c) = self.panel.take() {
            end_child(&mut c)
        }
    }
}
struct Actor {
    portal: Option<portal::Portal>,
    helper: PathBuf,
    spool: PathBuf,
    site: u64,
    stamp: Stamp,
    clock: u64,
    queue: Queue,
    hooks: Arc<Hooks>,
    connected: bool,
    local: Option<Info>,
    peer_rev: Option<i64>,
    last_local: bool,
    cut: bool,
    cut_baseline: Option<i64>,
    blocked: bool,
    imported: Option<(u64, i64, i64)>,
    settling: Option<Instant>,
    preparing: bool,
    intent: Fence,
    rx: Option<Rx>,
    tx: Option<Tx>,
    route: bool,
    janitor: Sender<PathBuf>,
}
impl Actor {
    fn new(
        helper: PathBuf,
        spool: PathBuf,
        site: u64,
        queue: Queue,
        hooks: Arc<Hooks>,
        intent: Fence,
    ) -> Self {
        let (janitor, trash) = mpsc::channel::<PathBuf>();
        thread::spawn(move || {
            for path in trash {
                let _ = fs::remove_dir_all(path);
            }
        });
        Self {
            portal: None,
            helper,
            spool,
            site,
            stamp: Stamp(0, 0),
            clock: 0,
            queue,
            hooks,
            connected: false,
            local: None,
            peer_rev: None,
            last_local: false,
            cut: false,
            cut_baseline: None,
            blocked: false,
            imported: None,
            settling: None,
            preparing: false,
            intent,
            rx: None,
            tx: None,
            route: false,
            janitor,
        }
    }
    fn run(mut self, events: Receiver<Event>, frames: Receiver<Vec<u8>>) {
        let mut gc = None;
        loop {
            if gc.is_none_or(|t: Instant| t.elapsed() > Duration::from_secs(3600)) {
                gc = Some(Instant::now());
                let spool = self.spool.clone();
                let helper = self.helper.clone();
                thread::spawn(move || {
                    let _ = collect_stale(&spool, &helper);
                });
            }
            while let Ok(e) = events.try_recv() {
                if matches!(e, Event::Stop) {
                    self.offline();
                    return;
                }
                self.event(e)
            }
            if self.settling.is_some_and(|t| Instant::now() >= t) {
                if let Ok(i) = info(&self.helper) {
                    self.observe(i)
                }
                if self.settling.is_some() {
                    let same_cut = self
                        .cut_baseline
                        .is_some_and(|base| self.local.as_ref().is_none_or(|l| l.revision == base));
                    self.select_local(same_cut)
                }
            }
            if let Ok(b) = frames.try_recv() {
                self.frame(&b);
                continue;
            }
            if self.rx.as_ref().is_some_and(|r| {
                matches!(r.phase, Phase::Mounting | Phase::Offering)
                    && r.last.elapsed() > FINDER_SETUP_TIMEOUT
            }) {
                self.finder_fallback()
            }
            if self.rx.as_ref().is_some_and(|r| {
                r.last.elapsed() > Duration::from_secs(90) || r.stream.stage.join("cancel").exists()
            }) {
                self.cancel_rx(true)
            }
            thread::park_timeout(Duration::from_millis(50));
        }
    }
    fn update_route(&mut self) {
        let route = self.connected
            && (self.preparing || self.blocked || self.peer_rev.is_some())
            && !self.local.as_ref().is_some_and(|l| {
                !self.preparing
                    && !self.blocked
                    && self.imported == self.peer_rev.map(|r| (self.stamp.1, r, l.revision))
                    && l.owned
            });
        if route != self.route {
            self.route = route;
            (self.hooks.route)(route)
        }
    }
    fn cancel_rx(&mut self, notify: bool) {
        if let Some(mut r) = self.rx.take() {
            if notify && self.connected {
                (self.hooks.control)(Control::Cancel { id: r.id })
            }
            r.stop_panel();
            if r.phase != Phase::Staged {
                if let Some(p) = &self.portal {
                    let _ = p.send(serde_json::json!({"op":"fail","id":format!("{:x}",r.id)}));
                }
                if r.phase == Phase::Streaming {
                    self.imported = None;
                    self.update_route();
                }
            }
            if r.phase == Phase::Publishing {
                let _ = fs::remove_file(r.stream.stage.join("active"));
                let _ = self.janitor.send(r.stream.stage);
            } else if r.applying {
                let _ = fs::remove_file(r.stream.stage.join("active"));
            } else {
                let _ = self.janitor.send(r.stream.stage);
            }
        }
    }
    fn cancel_tx(&mut self) {
        if let Some(t) = self.tx.take() {
            t.cancel.store(true, Ordering::Release)
        }
    }
    fn offline(&mut self) {
        self.connected = false;
        self.cancel_rx(false);
        self.cancel_tx();
        self.peer_rev = None;
        self.preparing = false;
        self.blocked = false;
        if !self.last_local {
            self.stamp = Stamp(0, 0);
        }
        self.update_route()
    }
    fn own_selection(&mut self, cut: bool) {
        self.cancel_rx(true);
        if let Some(t) = &self.tx {
            if self.connected {
                (self.hooks.control)(Control::Failed { id: t.id })
            }
        }
        self.cancel_tx();
        self.peer_rev = None;
        self.preparing = false;
        self.blocked = false;
        self.cut = cut;
        self.last_local = true;
        self.clock = self.clock.saturating_add(1);
        self.stamp = Stamp(self.clock, self.site);
        self.update_route();
    }
    fn select_local(&mut self, cut: bool) {
        self.settling = None;
        self.cut_baseline = None;
        self.own_selection(cut);
        self.announce();
    }
    fn announce(&self) {
        if self.connected && self.last_local {
            if self.settling.is_some() {
                (self.hooks.control)(Control::Preparing { stamp: self.stamp });
                return;
            }
            if let Some(l) = &self.local {
                (self.hooks.control)(Control::Select {
                    stamp: self.stamp,
                    revision: l.revision,
                    transferable: !self.cut && !l.owned && l.usable,
                    blocked: self.cut,
                })
            }
        }
    }
    fn observe(&mut self, i: Info) {
        if let Some(previous) = &self.local {
            if i.revision == previous.revision {
                return;
            }
            // A late watch line can follow an explicit info query. A restarted
            // pasteboard server can also reset changeCount; confirm a reset live.
            if i.revision < previous.revision
                && !info(&self.helper).is_ok_and(|live| live.revision == i.revision)
            {
                return;
            }
        }
        let first = self.local.is_none();
        let owned = i.owned;
        self.local = Some(i);
        if !owned {
            self.imported = None;
            if !first || self.settling.is_some() {
                self.select_local(false)
            }
        }
        self.update_route();
    }
    fn event(&mut self, e: Event) {
        match e {
            Event::Online => {
                self.connected = true;
                (self.hooks.control)(Control::Hello { clock: self.clock });
                if let Ok(i) = info(&self.helper) {
                    self.observe(i)
                }
                self.announce()
            }
            Event::Offline => self.offline(),
            Event::Cancel(_)
                if self
                    .rx
                    .as_ref()
                    .is_some_and(|r| r.phase == Phase::Streaming) => {}
            Event::Cancel(token)
                if token.is_none() || self.rx.as_ref().is_some_and(|r| Some(r.token) == token) =>
            {
                self.cancel_rx(true)
            }
            Event::Ready(id, reply) => {
                let allow = self
                    .rx
                    .as_ref()
                    .is_some_and(|r| r.id == id && self.valid(r));
                let _ = reply.send(allow);
            }
            Event::Applied(id, i) => self.applied(id, i),
            Event::Portal(pid, event) => self.portal_event(pid, event),
            Event::PortalPublished(id, i) => self.portal_published(id, i),
            Event::Promoted(id, site, source, info) => {
                if let Some(i) = info.filter(|i| {
                    i.owned && self.local.as_ref().is_none_or(|l| l.revision <= i.revision)
                }) {
                    self.imported = Some((site, source, i.revision));
                    self.local = Some(i);
                    self.update_route();
                }
                if let Some(p) = &self.portal {
                    let _ = p.send(serde_json::json!({"op":"retire","id":format!("{id:x}")}));
                }
            }
            Event::Observed(i) => self.observe(i),
            Event::Select(cut, baseline) => {
                let baseline = baseline.or_else(|| self.local.as_ref().map(|i| i.revision));
                self.cut_baseline = if cut {
                    Some(baseline.unwrap_or(-1))
                } else {
                    None
                };
                let changed = baseline.is_some_and(|base| {
                    self.local
                        .as_ref()
                        .is_some_and(|l| l.revision > base && !l.owned)
                });
                if changed {
                    self.select_local(false)
                } else {
                    self.settling = Some(Instant::now() + Duration::from_millis(180));
                    self.own_selection(false);
                    self.announce()
                }
            }
            Event::Paste(token, serial) => self.paste(token, serial),
            Event::Peer(c) if self.connected => self.peer(c),
            Event::Sent(id, ok) => {
                if self.tx.as_ref().is_some_and(|t| t.id == id) {
                    self.tx = None;
                    if !ok && self.connected {
                        (self.hooks.control)(Control::Failed { id })
                    }
                }
            }
            _ => (),
        }
    }
    fn peer(&mut self, c: Control) {
        match c {
            Control::Hello { clock } => {
                self.clock = self.clock.max(clock);
                self.announce()
            }
            Control::Preparing { stamp } if stamp > self.stamp => {
                self.cancel_rx(true);
                self.cancel_tx();
                self.stamp = stamp;
                self.clock = self.clock.max(stamp.0);
                self.last_local = false;
                self.cut_baseline = None;
                self.settling = None;
                self.preparing = true;
                self.blocked = false;
                self.peer_rev = None;
                self.update_route();
            }
            Control::Select {
                stamp,
                revision,
                transferable,
                blocked,
            } if stamp > self.stamp => {
                self.stamp = stamp;
                self.clock = self.clock.max(stamp.0);
                self.last_local = false;
                self.cut_baseline = None;
                self.settling = None;
                self.preparing = false;
                self.blocked = blocked;
                let waiting = self.rx.as_ref().is_some_and(|r| r.source < 0);
                let version = transferable.then_some(revision);
                if !waiting && self.peer_rev != version {
                    self.cancel_rx(true)
                }
                self.cancel_tx();
                self.peer_rev = version;
                self.update_route();
                if waiting {
                    if let Some(rev) = self.peer_rev.filter(|_| self.route) {
                        let r = self.rx.as_mut().unwrap();
                        r.source = rev;
                        (self.hooks.control)(Control::Request {
                            id: r.id,
                            revision: rev,
                            finder: r.finder,
                        });
                    } else {
                        let r = self.rx.as_ref().unwrap();
                        let token = r.token;
                        let valid = !self.blocked && self.valid(r);
                        self.cancel_rx(false);
                        if valid {
                            (self.hooks.replay)(token)
                        }
                    }
                }
            }
            Control::StreamReady { id } => {
                if let Some(t) = self.tx.as_ref().filter(|t| t.id == id) {
                    let _ = t.ready.try_send(());
                }
            }
            Control::Request {
                id,
                revision,
                finder,
            } => {
                if !self.last_local
                    || self.settling.is_some()
                    || self.cut
                    || !self
                        .local
                        .as_ref()
                        .is_some_and(|i| i.revision == revision && i.usable && !i.owned)
                {
                    (self.hooks.control)(Control::Failed { id });
                    return;
                }
                self.cancel_tx();
                let flag = Arc::new(AtomicBool::new(false));
                let (gate, wait) = mpsc::sync_channel(1);
                self.tx = Some(Tx {
                    ready: gate,
                    id,
                    cancel: flag.clone(),
                });
                let helper = self.helper.clone();
                let spool = self.spool.clone();
                let queue = self.queue.clone();
                let hooks = self.hooks.clone();
                thread::spawn(move || {
                    let result = serve(
                        &helper,
                        &spool,
                        revision,
                        id,
                        &flag,
                        &hooks,
                        finder.then_some(wait),
                    );
                    queue.push(Event::Sent(id, result.is_ok()))
                });
            }
            Control::Cancel { id } if self.tx.as_ref().is_some_and(|t| t.id == id) => {
                self.cancel_tx()
            }
            Control::Failed { id } if self.rx.as_ref().is_some_and(|r| r.id == id) => {
                self.cancel_rx(false)
            }
            _ => (),
        }
    }
    fn valid(&self, r: &Rx) -> bool {
        let i = self.intent.lock().unwrap();
        i.serial == r.serial && i.token == Some(r.token) && !r.stream.stage.join("cancel").exists()
    }
    fn paste(&mut self, token: u64, serial: u64) {
        self.cancel_rx(true);
        let Ok(i) = info(&self.helper) else { return };
        self.observe(i.clone());
        if self.intent.lock().unwrap().serial != serial {
            return;
        }
        if self.blocked {
            return;
        }
        if !self.route {
            (self.hooks.replay)(token);
            return;
        };
        let source = self.peer_rev.unwrap_or(-1);
        if i.target.is_empty() {
            return;
        }
        let (Ok(path), Ok(id)) = (stage(&self.spool, "in"), unique()) else {
            return;
        };
        let now = Instant::now();
        self.rx = Some(Rx {
            finder: i.finder,
            phase: Phase::Staged,
            published: 0,
            serial,
            applying: false,
            id,
            token,
            revision: i.revision,
            source,
            target: i.target,
            stream: Receive::new(path),
            last: now,
            progress: now,
            panel: None,
        });
        if source >= 0 {
            (self.hooks.control)(Control::Request {
                id,
                revision: source,
                finder: i.finder,
            });
        }
    }
    fn frame(&mut self, b: &[u8]) {
        let Some(r) = self.rx.as_mut() else { return };
        if r.applying || r.source < 0 || b.len() < 9 || b[..8] != r.id.to_be_bytes() {
            return;
        }
        r.last = Instant::now();
        let tag = b[8];
        let final_prefix = if tag == 4 {
            r.stream.prefix().map(|(p, n)| (p.to_owned(), n))
        } else {
            None
        };
        match r.stream.handle(tag, &b[9..]) {
            Err(e) => {
                eprintln!("tb-clipboard receive: {}", e.kind());
                self.cancel_rx(true)
            }
            Ok(true) if r.phase == Phase::Streaming => self.finish_finder(),
            Ok(true) => self.commit(),
            Ok(false) if tag == 1 && !r.stream.portal().is_empty() => self.finder_start(),
            Ok(false) if r.phase == Phase::Streaming => {
                if tag == 2 {
                    r.published = 0;
                }
                if tag == 9 {
                    let prefix = r.stream.prefix().map(|(p, n)| (p.to_owned(), n));
                    self.prefix(false, prefix)
                } else if tag == 4 {
                    self.prefix(true, final_prefix)
                }
            }
            Ok(false) => {
                if r.progress.elapsed() >= Duration::from_millis(120) {
                    r.progress = Instant::now();
                    if r.stream.stage.join("cancel").exists() {
                        self.cancel_rx(true);
                        return;
                    }
                    if r.stream.total() >= 8 * 1024 * 1024 {
                        let p = r.stream.stage.join("progress.next");
                        if fs::write(&p, format!("{} {}", r.stream.written, r.stream.total()))
                            .is_ok()
                        {
                            let _ = fs::rename(p, r.stream.stage.join("progress"));
                        }
                        if r.panel.is_none() {
                            r.panel = Command::new(&self.helper)
                                .arg("progress")
                                .arg(&r.stream.stage)
                                .spawn()
                                .ok();
                        }
                    }
                }
            }
        }
    }
    fn commit(&mut self) {
        if !self.rx.as_ref().is_some_and(|r| self.valid(r)) {
            self.cancel_rx(true);
            return;
        }
        let r = self.rx.as_mut().unwrap();
        r.stop_panel();
        r.applying = true;
        let dir = r.stream.stage.clone();
        let helper = self.helper.clone();
        let id = r.id;
        let revision = r.revision;
        let target = r.target.clone();
        let has_files = r.stream.has_files();
        let queue = self.queue.clone();
        let trash = self.janitor.clone();
        if fs::write(dir.join("active"), []).is_err() {
            r.applying = false;
            self.cancel_rx(true);
            return;
        }
        thread::spawn(move || {
            let result = apply(
                &helper,
                &dir,
                id,
                revision,
                &target,
                &queue,
                WriteMode::Final { has_files },
            )
            .ok();
            if !has_files || !dir.join("committed").exists() {
                let _ = trash.send(dir);
            }
            queue.push(Event::Applied(id, result));
        });
    }
    fn applied(&mut self, id: u64, info: Option<Info>) {
        if self.rx.as_ref().is_none_or(|r| r.id != id) {
            return;
        }
        let r = self.rx.take().unwrap();
        if let Some(i) = info.filter(|i| i.owned) {
            let current = self.local.as_ref().is_none_or(|l| l.revision <= i.revision);
            let same = i.target == r.target;
            if current {
                self.imported = Some((self.stamp.1, r.source, i.revision));
                self.local = Some(i);
                self.update_route();
            }
            if current && same && self.valid(&r) {
                (self.hooks.replay)(r.token)
            }
        }
    }
}
// The helper prepares all representations before asking permission to mutate the
// board. Cancellation can run on the actor while large rich images materialize.
enum WriteMode {
    Final { has_files: bool },
    Portal,
}
fn apply(
    helper: &Path,
    dir: &Path,
    id: u64,
    revision: i64,
    target: &str,
    queue: &Queue,
    mode: WriteMode,
) -> io::Result<Info> {
    let mut child = Command::new(helper)
        .arg(if matches!(mode, WriteMode::Portal) {
            "import-portal"
        } else {
            "import"
        })
        .arg(dir)
        .arg(revision.to_string())
        .arg(target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| {
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line.trim() != "ready" {
            return Err(invalid("native import not ready"));
        }
        let (tx, rx) = mpsc::channel();
        queue.push(Event::Ready(id, tx));
        if !rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false) {
            return Err(invalid("cancelled before commit"));
        }
        if matches!(mode, WriteMode::Final { has_files: true }) {
            fs::write(dir.join("committed"), [])?;
        }
        child.stdin.take().unwrap().write_all(b"commit\n")?;
        line.clear();
        reader.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    })();
    if result.is_err() {
        end_child(&mut child)
    } else {
        let _ = child.wait();
    }
    result
}
fn serve(
    helper: &Path,
    spool: &Path,
    revision: i64,
    id: u64,
    cancel: &AtomicBool,
    hooks: &Hooks,
    ready: Option<Receiver<()>>,
) -> io::Result<()> {
    let check = || {
        if cancel.load(Ordering::Acquire) {
            Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
        } else {
            Ok(())
        }
    };
    check()?;
    let dir = stage(spool, "out")?;
    let result = (|| {
        let mut child = Command::new(helper)
            .arg("export")
            .arg(&dir)
            .arg(revision.to_string())
            .spawn()?;
        loop {
            if let Err(e) = check() {
                end_child(&mut child);
                return Err(e);
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(invalid("capture changed"));
                }
                break;
            }
            thread::sleep(Duration::from_millis(8));
        }
        let gate = || {
            let started = Instant::now();
            loop {
                check()?;
                match ready
                    .as_ref()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(40))
                {
                    Ok(()) => return Ok(()),
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if started.elapsed() < Duration::from_secs(30) => {}
                    _ => return Err(invalid("Finder preparation timed out")),
                }
            }
        };
        stream::send(
            id,
            &dir,
            check,
            || {
                if info(helper)?.revision == revision {
                    Ok(())
                } else {
                    Err(invalid("source changed"))
                }
            },
            ready.as_ref().map(|_| &gate as &dyn Fn() -> io::Result<()>),
            |b| (hooks.bulk)(b),
        )
    })();
    let _ = fs::remove_dir_all(dir);
    result
}

// Completed Finder URLs stay usable across reconnects and process restarts. Collect
// only our uniquely named directories older than one day, outside current clipboard ownership.
fn collect_stale(spool: &Path, helper: &Path) -> io::Result<()> {
    let mut old = Vec::new();
    for entry in fs::read_dir(spool)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let parts: Vec<_> = name.split('-').collect();
        if parts.len() != 3
            || !matches!(parts[0], "in" | "out")
            || parts[1].len() != 16
            || !parts[1].bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        let Ok(pid) = parts[2].parse::<i32>() else {
            continue;
        };
        if pid <= 0 {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_dir()
            || SystemTime::now()
                .duration_since(meta.modified()?)
                .unwrap_or_default()
                < Duration::from_secs(86400)
        {
            continue;
        }
        if !path.join("committed").exists() && unsafe { libc::kill(pid, 0) } == 0 {
            continue;
        }
        old.push(path);
    }
    if old.is_empty() {
        return Ok(());
    }
    let out = Command::new(helper).arg("held").arg(spool).output()?;
    if !out.status.success() {
        return Err(invalid("unable to check held file URLs"));
    }
    let held: Vec<PathBuf> = serde_json::from_slice(&out.stdout)?;
    for path in old {
        let resolved = path.canonicalize()?;
        if !held.iter().any(|p| p.starts_with(&resolved)) {
            let _ = fs::remove_dir_all(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

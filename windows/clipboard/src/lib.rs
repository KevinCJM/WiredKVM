//! Windows endpoint for the existing CH32 clipboard protocol. This worker owns
//! clipboard state; the embedding input controller owns hardware discovery,
//! capture and the final focus-checked replay of an intercepted Paste.
mod files;
#[allow(dead_code)] // The shared Unix adapter uses additional errors and I/O limits.
#[path = "../../../native/transfer-tree/src/manifest.rs"]
mod manifest;
mod os;
mod payload;
mod preparation;
mod progressive;
mod stream;
mod wire;
use files::{parse_uuid, uuid, Offer, Scratch, Source};
use os::Board;
use payload::{invalid, Content, Rep};
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    io::{self, Read},
    path::PathBuf,
};
use stream::{Delivered, Streams};
use wire::{hash, le32, le64, report, Event, Link, Message};
use wiredkvm_clipboard_state::{Snapshot, State};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Role {
    Host,
    Target,
}
impl Role {
    fn side(self) -> u32 {
        u32::from(self == Self::Target)
    }
}
type Origin = (u32, u64, u64);
fn lineage(s: Snapshot) -> Option<Origin> {
    match s.provenance {
        1 => Some((s.side, s.session, s.stamp)),
        2 => Some((s.original_side, s.original_session, s.original_stamp)),
        _ => None,
    }
}
struct Lease {
    id: u64,
    revision: u64,
    origin: Origin,
    window: Option<u64>,
    content: Option<Content>,
    file_offer: Option<String>,
    file_kind: Option<String>,
    completed_file: Option<Delivered>,
    file_job: Option<files::FileJob>,
    bundle: Option<String>,
    roots: Option<Vec<PathBuf>>,
    selection: Option<progressive::Selection>,
    scratch: Option<std::sync::Arc<Scratch>>,
    deadline: u64,
}
impl Lease {
    fn new(id: u64, revision: u64, origin: Origin, deadline: u64) -> Self {
        Self {
            id,
            revision,
            origin,
            window: None,
            content: None,
            file_offer: None,
            file_kind: None,
            completed_file: None,
            file_job: None,
            bundle: None,
            roots: None,
            selection: None,
            scratch: None,
            deadline,
        }
    }
    fn prepared(&self) -> bool {
        self.content.as_ref().is_some_and(|c| {
            if let Some(roots) = &self.roots {
                return c.file_order(roots.len()).is_ok();
            }
            if matches!(self.file_kind.as_deref(), Some("file" | "collection")) {
                return self
                    .selection
                    .as_ref()
                    .is_some_and(|s| c.pure_files(s.roots));
            }
            c.file_order(0).is_ok()
        })
    }
    fn advance_files(&mut self) -> io::Result<()> {
        if let Some(job) = &self.file_job {
            if let Some((scratch, roots)) = job.poll()? {
                self.file_job = None;
                self.roots = Some(roots);
                self.scratch = Some(scratch);
            }
            return Ok(());
        }
        if let (Some(content), Some(selection)) = (&self.content, &self.selection) {
            content.file_order(selection.roots)?;
            if content.pure_files(selection.roots) {
                self.completed_file = None;
                return Ok(());
            }
            if let Some(d) = self.completed_file.take() {
                self.file_job = Some(files::FileJob::start(d)?);
            }
        }
        Ok(())
    }
}
struct Paste {
    id: u64,
    dir: u32,
    origin: Origin,
    waiting: HashSet<String>,
    committing: bool,
    acked: bool,
    deadline: u64,
}
#[derive(Clone, Copy)]
struct Decision {
    id: u64,
    to: u32,
    seq: u64,
    rev: u64,
    focus: u64,
    deadline: u64,
}
struct Departure {
    nonce: u64,
    seq: u64,
    focus: u64,
    rev: u64,
    session: u64,
    stamp: u64,
    deadline: u64,
}
pub struct Engine {
    role: Role,
    #[cfg(windows)]
    worker: preparation::Worker,
    board: Box<dyn Board>,
    now: u64,
    link: Link,
    streams: Streams,
    state: State,
    rev: u64,
    stamp: u64,
    origin: Option<Origin>,
    advertised: Option<u64>,
    compatible: bool,
    peer_snapshot_ready: bool,
    remote_stamp: u64,
    events: VecDeque<String>,
    route: String,
    lease: Option<Lease>,
    paste: Option<Paste>,
    decision: Option<Decision>,
    departure: Option<Departure>,
    highest: u64,
    last_replay: u64,
    cancelled_replays: VecDeque<u64>,
    serial: u64,
    #[cfg(not(windows))]
    published_paths: Vec<std::sync::Arc<Scratch>>,
    ready_ids: HashSet<String>,
    active_source: Option<(u64, u64)>,
    committed: Option<(u64, u64)>,
    commit_receipt: Option<(u32, u64)>,
}

impl Engine {
    pub fn new(role: Role, session: u64) -> Self {
        #[cfg(windows)]
        let board = Box::new(os::SystemBoard::new());
        #[cfg(not(windows))]
        let board = Box::new(os::MemoryBoard::default());
        Self::with_board(role, session, board)
    }
    fn with_board(role: Role, session: u64, board: Box<dyn Board>) -> Self {
        let rev = board.revision();
        Self {
            role,
            #[cfg(windows)]
            worker: preparation::Worker::new(),
            board,
            now: 0,
            link: Link::new(session),
            streams: Streams::new(role.side() as u8, 0),
            state: State::default(),
            rev,
            stamp: 1,
            origin: None,
            advertised: None,
            compatible: false,
            peer_snapshot_ready: false,
            remote_stamp: 0,
            events: VecDeque::new(),
            route: String::new(),
            lease: None,
            paste: None,
            decision: None,
            departure: None,
            highest: 0,
            last_replay: 0,
            cancelled_replays: VecDeque::new(),
            serial: 0,
            #[cfg(not(windows))]
            published_paths: Vec::new(),
            ready_ids: HashSet::new(),
            active_source: None,
            committed: None,
            commit_receipt: None,
        }
    }
    /// The peer has completed the handshake and advertised an acceptable build and snapshot.
    pub fn peer_ready(&self) -> bool {
        self.link.ready && self.compatible && self.peer_snapshot_ready
    }
    pub fn pop_event(&mut self) -> Option<String> {
        self.events.pop_front()
    }
    pub fn pop_control(&mut self) -> Option<[u8; 64]> {
        self.streams
            .controls
            .pop_front()
            .or_else(|| self.link.out.pop_front())
    }
    pub fn pop_bulk(&mut self) -> Option<[u8; 512]> {
        self.streams.next()
    }
    pub fn disconnect(&mut self) {
        let session = self.link.local.wrapping_add(1).max(1);
        self.link = Link::new(session);
        self.reset()
    }
    fn reset(&mut self) {
        #[cfg(windows)]
        self.worker.stop_job();
        if let Some(p) = self.paste.take() {
            self.result(p.id, false)
        }
        self.lease = None;
        self.decision = None;
        self.departure = None;
        self.ready_ids.clear();
        self.last_replay = 0;
        self.cancelled_replays.clear();
        self.active_source = None;
        self.committed = None;
        self.streams = Streams::new(self.role.side() as u8, 0);
        self.state = State::default();
        self.compatible = false;
        self.peer_snapshot_ready = false;
        self.remote_stamp = 0;
        self.origin = None;
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.advertised = None;
        self.route.clear();
        self.events.push_back("WKCLIP_RESET 0".into());
        self.emit_route()
    }
    fn local(&self) -> Snapshot {
        let (side, session, stamp) = self.origin.unwrap_or_default();
        Snapshot {
            side: self.role.side(),
            session: self.link.local,
            stamp: self.stamp,
            revision: self.rev,
            provenance: if self.origin.is_some() { 2 } else { 1 },
            original_side: side,
            original_session: session,
            original_stamp: stamp,
            ..Default::default()
        }
    }
    fn metadata(&self) -> Vec<u8> {
        let s = self.local();
        let mut b = b"WKCV".to_vec();
        b.extend(s.stamp.to_le_bytes());
        b.extend(s.revision.to_le_bytes());
        b.extend([s.provenance as u8, s.original_side as u8]);
        b.extend(s.original_session.to_le_bytes());
        b.extend(s.original_stamp.to_le_bytes());
        b
    }
    fn emit_route(&mut self) {
        if self.role != Role::Host {
            return;
        }
        let p = self.state.projection();
        let a = self.state.snapshot(0).unwrap_or_default();
        let b = self.state.snapshot(1).unwrap_or_default();
        let mask = (0..2)
            .filter(|&d| {
                p.selected_side >= 2
                    || d == p.selected_side
                    || (p.cut_blocked == 0 && lineage(a).is_some() && lineage(a) == lineage(b))
            })
            .fold(0, |m, d| m | (1 << d));
        let line = format!(
            "WKCLIP_ROUTE {},{},{},{},{},{},{},{},{}",
            p.generation,
            p.applied_sequence,
            p.selected_side,
            a.stamp,
            b.stamp,
            a.original_stamp,
            b.original_stamp,
            p.cut_blocked,
            mask
        );
        if line != self.route {
            self.route = line.clone();
            self.events.push_back(line)
        }
    }
    fn result(&mut self, id: u64, ok: bool) {
        self.events.push_back(if ok {
            format!("WKCLIP_RESULT {id} ready {}", self.rev)
        } else {
            format!("WKCLIP_RESULT {id} blocked")
        })
    }
    fn send(&mut self, kind: &str, id: u64, data: Vec<u8>) {
        self.link.pending.push_back(Message::new(kind, id, data))
    }
    fn cancel(&mut self, id: u64, notify: bool) {
        if self.role == Role::Target
            && id > self.last_replay
            && !self.cancelled_replays.contains(&id)
        {
            // Metadata queries and paste intents have independent nonce sequences.
            // Cancellation names just one intent, including when it overtakes prepare.
            if self.cancelled_replays.len() == 128 {
                self.cancelled_replays.pop_front();
            }
            self.cancelled_replays.push_back(id);
        }
        self.link.forget_tx(id);
        self.streams.abort(id);
        if self.lease.as_ref().is_some_and(|p| p.id == id) {
            self.lease = None;
            self.ready_ids.clear()
        }
        if self.active_source.is_some_and(|s| s.0 == id) {
            #[cfg(windows)]
            self.worker.stop_job();
            self.active_source = None
        }
        if self.decision.is_some_and(|d| d.id == id) {
            self.decision = None;
            self.result(id, false)
        }
        if self.paste.as_ref().is_some_and(|p| p.id == id) {
            self.paste = None;
            self.state.abort(id);
            self.result(id, false);
            self.emit_route()
        }
        if notify && self.link.ready {
            self.streams.controls.push_back(stream::cmd(
                7,
                self.role.side() as u8,
                self.streams.epoch,
                [0; 16],
                id,
            ))
        }
    }
    fn poll(&mut self) {
        let rev = self.board.revision();
        if rev == self.rev {
            return;
        }
        self.rev = rev;
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.origin = None;
        self.advertised = None;
        self.committed = None;
        self.departure = None;
        if let Some(d) = self.decision {
            self.cancel(d.id, true)
        }
        if let Some(id) = self
            .paste
            .as_ref()
            .map(|p| p.id)
            .or_else(|| self.lease.as_ref().map(|l| l.id))
            .or_else(|| self.active_source.map(|s| s.0))
        {
            self.cancel(id, true)
        }
        if self.link.ready {
            self.state.observe(
                self.local(),
                self.role == Role::Host && self.state.projection().context_side == 0,
            );
            self.emit_route()
        }
    }
    pub fn tick(&mut self, now_ms: u64) {
        self.now = now_ms;
        self.poll();
        if let Some(e) = self.link.tick(self.now) {
            self.event(e)
        }
        if self.link.ready
            && self
                .advertised
                .is_none_or(|t| self.now.saturating_sub(t) >= 150)
        {
            let mut b = b"WKOD".to_vec();
            b.extend(16u32.to_le_bytes());
            b.extend(self.stamp.to_le_bytes());
            b.extend(self.stamp.to_le_bytes());
            b.extend((64u32 << 20).to_le_bytes());
            b.extend(5u32.to_le_bytes());
            if self.link.out.len() < 128 {
                self.link
                    .out
                    .push_back(report(6, 3, self.link.local, 0, 0, &b));
                self.link
                    .out
                    .push_back(report(7, 0x42, self.link.local, 0, 0, &self.metadata()));
                if self.role == Role::Target {
                    if let Some(window) = self.board.target_focus() {
                        let mut body = b"WKFW".to_vec();
                        body.extend(window.to_le_bytes());
                        self.link
                            .out
                            .push_back(report(7, 0x43, self.link.local, 0, 0, &body));
                    }
                }
                self.advertised = Some(self.now)
            }
        }
        #[cfg(windows)]
        while let Ok((id, revision, res)) = self.worker.result.try_recv() {
            if self.active_source == Some((id, revision)) && self.board.revision() == revision {
                if res
                    .and_then(|prepared| self.prepared(id, prepared))
                    .is_err()
                {
                    self.cancel(id, true)
                }
            }
        }
        self.streams.tick(self.now);
        while let Some((n, id, selection)) = self.streams.selections.pop_front() {
            if let Some(l) = self
                .lease
                .as_mut()
                .filter(|l| l.id == n && l.file_offer.as_ref() == Some(&id))
            {
                l.selection = Some(selection);
                self.readiness();
                self.try_apply_host()
            }
        }
        if let Some(l) = self.lease.as_mut() {
            let id = l.id;
            if l.advance_files().is_err() {
                self.cancel(id, true);
            } else {
                self.readiness();
            }
        }
        while let Some(id) = self.streams.failures.pop_front() {
            self.cancel(id, true)
        }
        if self.paste.as_ref().is_some_and(|p| self.now >= p.deadline) {
            self.cancel(self.paste.as_ref().unwrap().id, true)
        }
        if self.lease.as_ref().is_some_and(|l| self.now >= l.deadline) {
            self.cancel(self.lease.as_ref().unwrap().id, true)
        }
        if self
            .departure
            .as_ref()
            .is_some_and(|d| self.now >= d.deadline)
        {
            self.departure = None;
            if let Some(d) = self.decision {
                self.cancel(d.id, false)
            }
        }
        self.resolve();
        self.try_apply_host()
    }
    pub fn control(&mut self, b: &[u8; 64]) {
        if stream::valid_cmd(b) {
            if b[4] == 7 && self.streams.epoch != 0 && le64(&b[8..]) == self.streams.epoch {
                self.cancel(le64(&b[32..]), false)
            } else {
                self.streams.control(b)
            }
            return;
        }
        if let Some((id, revision)) = self.commit_receipt {
            if b[4] == 3 && le32(&b[20..]) == id && self.board.revision() != revision {
                self.link.invalidate_receipt(id);
            }
        }
        let e = self.link.receive(b, self.now);
        self.event(e)
    }
    pub fn bulk(&mut self, b: &[u8; 512]) {
        if let Ok(Some(d)) = self.streams.receive(b) {
            let id = d.offer.nonce;
            if self.deliver(d).is_err() {
                self.cancel(id, true)
            }
        }
    }
    fn event(&mut self, e: Event) {
        match e {
            Event::None => (),
            Event::PeerReset => self.reset(),
            Event::Connected => {
                self.reset();
                self.streams =
                    Streams::new(self.role.side() as u8, self.link.local ^ self.link.remote);
                self.streams.progressive = self.board.progressive();
                self.state.reset(self.role.side(), self.link.local);
                self.state.reset(1 - self.role.side(), self.link.remote);
                self.state.observe(self.local(), false);
                self.emit_route()
            }
            Event::Message(id, seq, b) => {
                self.poll();
                self.commit_receipt = None;
                let ok = self.compatible
                    && Message::parse(&b).is_some_and(|m| {
                        let commit = m.kind == "commit";
                        let ok = self.message(m).is_ok();
                        if commit && ok {
                            self.commit_receipt = Some((id, self.rev));
                        }
                        ok
                    });
                self.link.accept(id, seq, ok)
            }
            Event::Completed(m, accepted) => {
                if !accepted {
                    // A late snapshot is normally rejected after its query has been
                    // superseded. It owns no transfer and must not cancel a paste.
                    if m.kind == "metadata-snapshot" {
                        return;
                    }
                    self.cancel(m.nonce, true);
                    return;
                }
                if self.completed(m.clone()).is_err() {
                    self.cancel(m.nonce, true)
                }
            }
            Event::Advertisement(3, b) if b.len() == 32 && &b[..4] == b"WKOD" => {
                let compatible = le32(&b[4..]) == 16
                    && le32(&b[24..]) == 64 << 20
                    && le32(&b[28..]) == 5
                    && le64(&b[8..]) != 0;
                if self.compatible && !compatible {
                    self.peer_snapshot_ready = false;
                    for id in [
                        self.paste.as_ref().map(|p| p.id),
                        self.lease.as_ref().map(|l| l.id),
                        self.active_source.map(|s| s.0),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<HashSet<_>>()
                    {
                        self.cancel(id, false);
                    }
                    self.state.reset(1 - self.role.side(), self.link.remote);
                    self.decision = None;
                    self.departure = None;
                    self.route.clear();
                    self.events.push_back("WKCLIP_RESET 0".into())
                }
                self.compatible = compatible;
                self.remote_stamp = if compatible { le64(&b[8..]) } else { 0 }
            }
            Event::Advertisement(0x42, b) if self.compatible => {
                let _ = self.remote_observe(&b, false);
            }
            Event::Advertisement(_, _) => (),
        }
    }
    fn remote_observe(&mut self, b: &[u8], fresh: bool) -> bool {
        if b.len() != 38 || &b[..4] != b"WKCV" {
            return false;
        }
        let side = 1 - self.role.side();
        let stamp = le64(&b[4..]);
        if fresh && stamp >= self.remote_stamp {
            self.remote_stamp = stamp
        }
        if stamp != self.remote_stamp {
            return false;
        }
        let s = Snapshot {
            side,
            session: self.link.remote,
            stamp,
            revision: le64(&b[12..]),
            provenance: b[20] as u32,
            original_side: b[21] as u32,
            original_session: le64(&b[22..]),
            original_stamp: le64(&b[30..]),
            ..Default::default()
        };
        let prev = self.state.snapshot(side);
        if let Some((id, origin)) = self
            .paste
            .as_ref()
            .filter(|p| p.dir == 1 && p.committing)
            .map(|p| (p.id, p.origin))
        {
            if lineage(s) == Some(origin) && self.state.commit(id, s) {
                self.emit_route();
                self.check_peer_commit();
                return true;
            }
        }
        let select = self.role == Role::Host
            && s.provenance == 1
            && prev.is_some_and(|p| p.stamp != stamp)
            && self.state.projection().context_side == side;
        if !self.state.observe(s, select) {
            return false;
        }
        if !self.peer_snapshot_ready && self.role == Role::Host {
            self.events.push_back("WKCLIP_LINK 1".into())
        }
        self.peer_snapshot_ready = true;
        if let Some(id) = self
            .paste
            .as_ref()
            .filter(|p| !p.committing && !self.state.active(p.id))
            .map(|p| p.id)
        {
            self.cancel(id, true)
        }
        self.emit_route();
        true
    }
    fn check_peer_commit(&mut self) {
        if self
            .paste
            .as_ref()
            .is_some_and(|p| p.acked && self.state.snapshot(1).and_then(lineage) == Some(p.origin))
        {
            let id = self.paste.take().unwrap().id;
            self.result(id, true);
            self.emit_route()
        }
    }
    fn completed(&mut self, m: Message) -> io::Result<()> {
        let n = m.nonce;
        if self.role != Role::Host {
            return Ok(());
        }
        let Some(p) = self.paste.as_ref().filter(|p| p.id == n) else {
            return Ok(());
        };
        match m.kind.as_str() {
            "prepare" if p.dir == 1 => self.prepare(n)?,
            "text" if p.dir == 1 => self.send_commit(n),
            "commit" => {
                self.active_source = None;
                self.paste.as_mut().unwrap().acked = true;
                self.check_peer_commit()
            }
            _ => (),
        }
        Ok(())
    }
    fn send_commit(&mut self, n: u64) {
        if let Some(p) = self.paste.as_mut().filter(|p| p.id == n && !p.committing) {
            p.committing = true;
            self.send("commit", n, vec![])
        }
    }
    fn message(&mut self, m: Message) -> io::Result<()> {
        let n = m.nonce;
        match m.kind.as_str() {
            "metadata-refresh" if m.body.is_empty() => {
                self.advertised = None;
                self.send("metadata-snapshot", n, self.metadata());
                return Ok(());
            }
            "metadata-snapshot" if self.role == Role::Host => {
                let departing = self.departure.as_ref().is_some_and(|d| d.nonce == n);
                if !departing && !self.decision.is_some_and(|d| d.id == n) {
                    return Err(invalid());
                }
                if !self.remote_observe(&m.body, true) {
                    return Err(invalid());
                }
                if departing {
                    let d = self.departure.take().unwrap();
                    if self.rev == d.rev {
                        self.state
                            .confirm_departure(1, d.seq, d.focus, d.session, d.stamp);
                        self.emit_route()
                    }
                }
                self.resolve();
                return Ok(());
            }
            "window-paste" if self.role == Role::Target && m.body.len() == 16 => {
                let window = le64(&m.body);
                let revision = le64(&m.body[8..]);
                if n <= self.last_replay
                    || self.cancelled_replays.contains(&n)
                    || window == 0
                    || self.board.target_focus() != Some(window)
                    || self
                        .committed
                        .is_none_or(|(last, rev)| last > n || rev != revision)
                    || self.board.revision() != revision
                {
                    return Err(invalid());
                }
                self.last_replay = n;
                return self
                    .board
                    .replay(window, revision)
                    .then_some(())
                    .ok_or_else(invalid);
            }
            "stream-diagnostic" => return Ok(()),
            "cancel" if m.body.is_empty() => {
                self.cancel(n, false);
                return Ok(());
            }
            "prepare" | "pull" if self.role == Role::Target => {
                let j: Value = serde_json::from_slice(&m.body)?;
                let get = |s: &str| {
                    j[s].as_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or_else(invalid)
                };
                let side = get("originalSide")?;
                let origin = (
                    u32::try_from(side).map_err(|_| invalid())?,
                    get("originalSession")?,
                    get("originalStamp")?,
                );
                let window = if m.kind == "prepare" {
                    self.board.target_focus()
                } else {
                    None
                };
                if let Some(current) = window {
                    if current == 0
                        || get("window")? != current
                        || n <= self.last_replay
                        || self.cancelled_replays.contains(&n)
                    {
                        return Err(invalid());
                    }
                }
                if j.as_object().map(|j| j.len()) != Some(if window.is_some() { 6 } else { 5 })
                    || origin.0 > 1
                    || origin.1 == 0
                    || origin.2 == 0
                    || get("destination")? != self.stamp
                {
                    return Err(invalid());
                }
                if let Some(old) = self
                    .lease
                    .as_ref()
                    .map(|p| p.id)
                    .or_else(|| self.active_source.map(|a| a.0))
                {
                    if old != n {
                        self.cancel(old, true)
                    }
                }
                if m.kind == "prepare" {
                    self.ready_ids.clear();
                    let mut lease = Lease::new(n, self.rev, origin, self.now + 180000);
                    lease.window = window;
                    self.lease = Some(lease)
                } else {
                    if get("source")? != self.stamp || lineage(self.local()) != Some(origin) {
                        return Err(invalid());
                    }
                    self.prepare(n)?
                }
                return Ok(());
            }
            "stream-ready" if self.role == Role::Host => {
                let s = std::str::from_utf8(&m.body).map_err(|_| invalid())?;
                let p = self
                    .paste
                    .as_mut()
                    .filter(|p| p.id == n && p.dir == 1)
                    .ok_or_else(invalid)?;
                if !p.waiting.remove(s) {
                    return Err(invalid());
                }
                if p.waiting.is_empty() {
                    self.send_commit(n)
                }
                return Ok(());
            }
            "commit" if self.role == Role::Target && m.body.is_empty() => {
                if self.committed == Some((n, self.board.revision())) {
                    return Ok(());
                }
                return self.apply(n);
            }
            _ => (),
        }
        let l = self
            .lease
            .as_mut()
            .filter(|l| l.id == n && l.revision == self.rev && self.now < l.deadline)
            .ok_or_else(invalid)?;
        match m.kind.as_str() {
            "text" if l.content.is_none() && l.bundle.is_none() && l.file_offer.is_none() => {
                std::str::from_utf8(&m.body).map_err(|_| invalid())?;
                l.content = Some(Content::text(m.body));
            }
            "stream-offer" => {
                let j = serde_json::from_slice(&m.body)?;
                let offer = Offer::parse(&j, n).ok_or_else(invalid)?;
                let id = uuid(offer.id);
                match offer.kind.as_str() {
                    "clipboard-bundle" if l.bundle.is_none() && l.content.is_none() => {
                        l.bundle = Some(id)
                    }
                    "file" | "collection" | "png"
                        if l.file_offer.is_none() && l.content.is_none() =>
                    {
                        l.file_kind = Some(offer.kind.clone());
                        l.file_offer = Some(id)
                    }
                    _ => return Err(invalid()),
                }
                self.streams.expect(offer)?;
            }
            "bundle-metadata"
                if l.file_offer.is_some() && l.bundle.is_none() && m.body.len() <= 128 << 10 =>
            {
                let name = m
                    .name
                    .filter(|s| parse_uuid(s).is_some())
                    .ok_or_else(invalid)?;
                let c = Content::decode(&m.body)?;
                if !c.items.iter().flatten().all(|r| r.kind == "file-url") {
                    return Err(invalid());
                }
                l.bundle = Some(name);
                l.content = Some(c);
                self.readiness()
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
    fn prepare(&mut self, n: u64) -> io::Result<()> {
        let value = self.board.capture(self.rev)?;
        if self.rev != self.board.revision() {
            return Err(invalid());
        }
        self.active_source = Some((n, self.rev));
        if let Some(s) = value.plain() {
            if s.len() > 1 << 20 {
                return Err(invalid());
            }
            self.send("text", n, s.to_vec());
            return Ok(());
        }
        #[cfg(windows)]
        {
            self.worker.submit(n, self.rev, value);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let prep =
                preparation::Prepared::build(value, &std::sync::atomic::AtomicBool::new(false))?;
            self.prepared(n, prep)
        }
    }
    fn prepared(&mut self, n: u64, prepared: preparation::Prepared) -> io::Result<()> {
        let preparation::Prepared {
            bundle,
            files,
            references_only,
        } = prepared;
        if let Some(source) = files {
            self.offer(n, source, "collection")?
        }
        if references_only {
            if bundle.len() > 128 << 10 {
                return Err(invalid());
            }
            let ids = self.next_id();
            let mut m = Message::new("bundle-metadata", n, bundle);
            let id = uuid(ids);
            m.name = Some(id.clone());
            if let Some(p) = &mut self.paste {
                p.waiting.insert(id);
            }
            self.link.pending.push_back(m)
        } else {
            self.offer(n, Source::bytes(bundle), "clipboard-bundle")?
        }
        Ok(())
    }
    fn next_id(&mut self) -> [u8; 16] {
        self.serial = self.serial.wrapping_add(1).max(1);
        let mut seed = self.link.local.to_le_bytes().to_vec();
        seed.extend(self.serial.to_le_bytes());
        let mut id: [u8; 16] = hash(&seed)[..16].try_into().unwrap();
        id[6] = id[6] & 15 | 64;
        id[8] = id[8] & 63 | 128;
        id
    }
    fn offer(&mut self, n: u64, source: Source, kind: &str) -> io::Result<()> {
        let id = self.next_id();
        let o = Offer {
            id,
            nonce: n,
            generation: self.serial,
            size: source.size,
            kind: kind.into(),
            name: if kind == "collection" {
                "WiredKVM Selection".into()
            } else {
                "Clipboard".into()
            },
            manifest: source.manifest.as_ref().map(|s| s.0),
            digest: source.manifest.as_ref().map(|s| s.1.clone()),
        };
        let metadata = o.json();
        self.streams.send(o, source)?;
        if let Some(p) = &mut self.paste {
            p.waiting.insert(uuid(id));
        }
        self.send("stream-offer", n, metadata);
        Ok(())
    }
    fn deliver(&mut self, mut d: Delivered) -> io::Result<()> {
        let n = d.offer.nonce;
        if self.board.progressive()
            && matches!(d.offer.kind.as_str(), "file" | "collection")
            && self.committed.is_some_and(|(nonce, _)| nonce == n)
        {
            return Ok(());
        }
        let l = self
            .lease
            .as_mut()
            .filter(|l| l.id == n && l.revision == self.board.revision())
            .ok_or_else(invalid)?;
        let id = uuid(d.offer.id);
        match d.offer.kind.as_str() {
            "clipboard-bundle" if l.bundle.as_ref() == Some(&id) => {
                let mut b = vec![];
                d.file.read_to_end(&mut b)?;
                l.content = Some(Content::decode(&b)?);
            }
            "png" if l.file_offer.as_ref() == Some(&id) => {
                let mut b = vec![];
                d.file.read_to_end(&mut b)?;
                if !payload::valid_png(&b) {
                    return Err(invalid());
                }
                l.content = Some(Content {
                    items: vec![vec![Rep::new("png", b)]],
                    files: vec![],
                });
            }
            "collection" | "file" if l.file_offer.as_ref() == Some(&id) => {
                if self.board.progressive() {
                    l.completed_file = Some(d);
                } else {
                    l.roots = Some(d.scratch.extract(
                        d.file,
                        &d.offer,
                        &std::sync::atomic::AtomicBool::new(false),
                    )?);
                    l.scratch = Some(d.scratch);
                }
            }
            _ => return Err(invalid()),
        }
        self.readiness();
        self.try_apply_host();
        Ok(())
    }
    fn readiness(&mut self) {
        if self.role != Role::Target {
            return;
        }
        let Some(l) = &self.lease else { return };
        let n = l.id;
        let mut ids = vec![];
        if (l.file_kind.as_deref() == Some("collection")
            && (l.selection.is_some() || l.roots.is_some()))
            || (l.file_kind.as_deref() == Some("png") && l.content.is_some())
        {
            ids.extend(l.file_offer.clone())
        }
        if l.prepared() {
            ids.extend(l.bundle.clone())
        }
        for id in ids {
            if self.ready_ids.insert(id.clone()) {
                self.send("stream-ready", n, id.into_bytes())
            }
        }
    }
    fn try_apply_host(&mut self) {
        if self.role == Role::Host && self.lease.as_ref().is_some_and(Lease::prepared) {
            let id = self.lease.as_ref().unwrap().id;
            if self.apply(id).is_ok() {
                self.paste = None;
                self.result(id, true)
            } else {
                self.cancel(id, true)
            }
        }
    }
    fn apply(&mut self, id: u64) -> io::Result<()> {
        let l = self
            .lease
            .as_ref()
            .filter(|l| {
                l.id == id
                    && l.revision == self.board.revision()
                    && self.now < l.deadline
                    && l.window
                        .is_none_or(|w| self.board.target_focus() == Some(w))
                    && l.prepared()
            })
            .ok_or_else(invalid)?;
        if self.role == Role::Host && !self.state.active(id) {
            return Err(invalid());
        }
        let mut c = l.content.as_ref().unwrap().clone();
        if let Some(roots) = &l.roots {
            c.files = roots.clone()
        }
        let rev = if let Some(s) = l.selection.as_ref().filter(|s| c.pure_files(s.roots)) {
            self.board.publish(l.revision, s)?
        } else {
            self.board.apply(l.revision, &c)?
        };
        // CF_HDROP publishes paths without a consumer-release notification.
        // Retain them even if a second local copy races this revision check.
        if let Some(scratch) = &l.scratch {
            #[cfg(windows)]
            scratch.preserve_paths();
            #[cfg(not(windows))]
            self.published_paths.push(scratch.clone());
        }
        if rev != self.board.revision() {
            return Err(invalid());
        }
        let l = self.lease.take().unwrap();
        self.rev = rev;
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.origin = Some(l.origin);
        self.advertised = None;
        self.ready_ids.clear();
        self.committed = Some((id, rev));
        if self.role == Role::Host {
            if !self.state.commit(id, self.local()) {
                return Err(invalid());
            }
        } else {
            self.state.observe(self.local(), false);
        }
        self.emit_route();
        Ok(())
    }
    fn resolve(&mut self) {
        let Some(d) = self.decision else { return };
        if self.departure.is_some() && self.now < d.deadline {
            return;
        }
        let rev = if d.to == 0 {
            d.rev
        } else {
            self.state.snapshot(1).map_or(0, |s| s.revision)
        };
        let p = self.state.plan(d.id, d.to, d.seq, rev, d.focus);
        if (p.action == 3 || p.reason == 6) && self.now < d.deadline {
            return;
        }
        self.decision = None;
        if p.action == 0 {
            self.result(d.id, true);
            return;
        }
        let Some(origin) = lineage(p.source).filter(|_| p.action == 1 && self.compatible) else {
            self.state.abort(d.id);
            self.result(d.id, false);
            return;
        };
        self.paste = Some(Paste {
            id: d.id,
            dir: d.to,
            origin,
            waiting: HashSet::new(),
            committing: false,
            acked: false,
            deadline: self.now + 180000,
        });
        if d.to == 0 {
            self.ready_ids.clear();
            self.lease = Some(Lease::new(d.id, self.rev, origin, self.now + 180000))
        }
        let b=json!({"source":p.source.stamp.to_string(),"destination":(if d.to==1{p.destination.stamp}else{p.source.stamp}).to_string(),"originalSide":origin.0.to_string(),"originalSession":origin.1.to_string(),"originalStamp":origin.2.to_string()}).to_string().into_bytes();
        self.send(if d.to == 1 { "prepare" } else { "pull" }, d.id, b);
        self.emit_route()
    }
    pub fn command(&mut self, line: &str) {
        if self.role != Role::Host {
            return;
        }
        let w: Vec<_> = line.split_ascii_whitespace().collect();
        self.poll();
        let p = self.state.projection();
        match w.as_slice() {
            ["CANCEL", n] => {
                if let Ok(n) = n.parse::<u64>() {
                    if n != 0 {
                        self.cancel(n, true)
                    } else {
                        if let Some(id) = self.decision.map(|d| d.id) {
                            self.cancel(id, true)
                        }
                        if let Some(id) = self.paste.as_ref().map(|p| p.id) {
                            self.cancel(id, true)
                        }
                    }
                }
            }
            ["CONTEXT", seq, side, f] => {
                if let (Ok(seq), Ok(side), Ok(f)) = (seq.parse(), side.parse(), f.parse()) {
                    if self.state.context(seq, side, f) {
                        if let Some(id) = self.paste.as_ref().map(|p| p.id) {
                            self.cancel(id, true)
                        }
                        if let Some(d) = self.decision.take() {
                            self.result(d.id, false)
                        }
                        self.departure = None;
                        if p.context_side == 1 && side == 0 && self.compatible {
                            if let Some(peer) = self.state.snapshot(1) {
                                self.serial = self.serial.wrapping_add(1).max(1);
                                let n = self.serial | (1 << 63);
                                self.departure = Some(Departure {
                                    nonce: n,
                                    seq,
                                    focus: f,
                                    rev: self.rev,
                                    session: peer.session,
                                    stamp: peer.stamp,
                                    deadline: self.now + 750,
                                });
                                self.send("metadata-refresh", n, vec![])
                            }
                        }
                        self.emit_route()
                    }
                }
            }
            ["SELECT", seq, side, op, base, focus] => {
                if let (Ok(seq), Ok(side), Ok(base), Ok(f)) = (
                    seq.parse(),
                    side.parse(),
                    base.parse(),
                    focus.parse::<u64>(),
                ) {
                    if f == p.focus_epoch
                        && side == p.context_side
                        && seq > p.applied_sequence
                        && matches!(*op, "copy" | "cut")
                    {
                        if let Some(id) = self.paste.as_ref().map(|p| p.id) {
                            self.cancel(id, true)
                        }
                        if let Some(d) = self.decision.take() {
                            self.result(d.id, false)
                        }
                        self.departure = None;
                        self.state.select(seq, side, *op == "cut", base);
                        self.emit_route()
                    }
                }
            }
            ["PASTE", id, dest, seq, rev, f] => {
                if let (Ok(id), Ok(to), Ok(seq), Ok(rev), Ok(focus)) = (
                    id.parse(),
                    dest.parse(),
                    seq.parse(),
                    rev.parse(),
                    f.parse(),
                ) {
                    if id <= self.highest || focus != p.focus_epoch || to != p.context_side {
                        return;
                    }
                    self.highest = id;
                    if let Some(p) = &self.paste {
                        self.cancel(p.id, true)
                    }
                    if let Some(d) = self.decision.take() {
                        self.result(d.id, false)
                    }
                    self.decision = Some(Decision {
                        id,
                        to,
                        seq,
                        rev,
                        focus,
                        deadline: self.now + 750,
                    });
                    self.resolve();
                    if self.decision.is_some() && self.departure.is_none() && self.compatible {
                        self.send("metadata-refresh", id, vec![])
                    }
                }
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};
    #[derive(Clone, Default)]
    struct TestBoard(Rc<RefCell<os::MemoryBoard>>);
    impl Board for TestBoard {
        fn revision(&self) -> u64 {
            self.0.borrow().revision()
        }
        fn capture(&self, r: u64) -> io::Result<Content> {
            self.0.borrow().capture(r)
        }
        fn apply(&mut self, r: u64, c: &Content) -> io::Result<u64> {
            self.0.borrow_mut().apply(r, c)
        }
    }
    struct Pair {
        a: Engine,
        b: Engine,
        ba: TestBoard,
        bb: TestBoard,
        now: u64,
        results: Vec<String>,
    }
    impl Pair {
        fn new() -> Self {
            let ba = TestBoard::default();
            let bb = TestBoard::default();
            let mut pair = Self {
                a: Engine::with_board(Role::Host, 101, Box::new(ba.clone())),
                b: Engine::with_board(Role::Target, 192, Box::new(bb.clone())),
                ba,
                bb,
                now: 0,
                results: vec![],
            };
            pair.steps(500);
            pair
        }
        fn step(&mut self) {
            self.now += 2;
            self.a.tick(self.now);
            self.b.tick(self.now);
            for _ in 0..128 {
                let mut moved = false;
                if let Some(c) = self.a.pop_control() {
                    self.b.control(&c);
                    moved = true
                }
                if let Some(c) = self.b.pop_control() {
                    self.a.control(&c);
                    moved = true
                }
                if let Some(c) = self.a.pop_bulk() {
                    self.b.bulk(&c);
                    moved = true
                }
                if let Some(c) = self.b.pop_bulk() {
                    self.a.bulk(&c);
                    moved = true
                }
                if !moved {
                    break;
                }
            }
            while let Some(e) = self.a.pop_event() {
                self.results.push(e)
            }
        }
        fn steps(&mut self, n: usize) {
            for _ in 0..n {
                self.step()
            }
        }
        fn set(&mut self, side: u32, c: &Content) {
            let b = if side == 0 {
                &mut self.ba
            } else {
                &mut self.bb
            };
            b.apply(b.revision(), c).unwrap();
            self.steps(150)
        }
        fn forward(&mut self, v: &Content) {
            self.a.command("SELECT 1 0 copy 0 0");
            self.set(0, v);
            self.a.command("CONTEXT 2 1 1");
            self.a.command("PASTE 1 1 2 0 1");
            self.steps(600);
            assert!(
                self.results
                    .iter()
                    .any(|s| s.starts_with("WKCLIP_RESULT 1 ready")),
                "{:?}",
                self.results
            );
        }
        fn reverse(&mut self, v: &Content) {
            self.a.command("CONTEXT 1 1 1");
            self.a.command("SELECT 2 1 copy 0 1");
            self.set(1, v);
            self.a.command("CONTEXT 3 0 2");
            self.a.command("PASTE 1 0 3 0 2");
            self.steps(600);
            assert!(
                self.results
                    .iter()
                    .any(|s| s.starts_with("WKCLIP_RESULT 1 ready")),
                "{:?}",
                self.results
            );
        }
    }
    #[test]
    fn plain_text_both_roles() {
        let c = Content::text("中文\n🙂".as_bytes().into());
        let mut p = Pair::new();
        p.forward(&c);
        assert_eq!(p.bb.0.borrow().content, c);
        let mut r = Pair::new();
        r.reverse(&c);
        assert_eq!(r.ba.0.borrow().content, c);
    }
    #[test]
    fn rich_data_uses_bulk_and_preserves_fallback() {
        let c = Content {
            items: vec![vec![
                Rep::new("text", b"text".to_vec()),
                Rep::new("rtf", vec![b'x'; 70_000]),
                Rep::new("html", b"<b>text</b>".into()),
            ]],
            files: vec![],
        };
        let mut p = Pair::new();
        p.forward(&c);
        assert_eq!(p.bb.0.borrow().content, c);
        let mut r = Pair::new();
        r.reverse(&c);
        assert_eq!(r.ba.0.borrow().content, c);
    }
    #[test]
    fn reject_corrupted_bundle_and_cells() {
        let mut b = Content::text(b"x".into()).encode().unwrap();
        *b.last_mut().unwrap() ^= 1;
        assert!(Content::decode(&b).is_err());
        let c = stream::cmd(7, 1, 14, [0; 16], 5);
        assert!(stream::valid_cmd(&c));
        let mut bad = c;
        bad[6] = 1;
        assert!(!stream::valid_cmd(&bad));
    }
    #[test]
    fn file_collection_includes_empty_entries() {
        let root = Scratch::new("fixture").unwrap();
        let d = root.directory().join("夹");
        std::fs::create_dir(&d).unwrap();
        std::fs::create_dir(d.join("empty-dir")).unwrap();
        std::fs::write(d.join("empty"), []).unwrap();
        std::fs::write(d.join("file"), vec![45u8; 90000]).unwrap();
        let c = Content {
            items: vec![vec![Rep::file(0)]],
            files: vec![d],
        };
        let mut p = Pair::new();
        p.forward(&c);
        let path = p.bb.0.borrow().content.files[0].clone();
        assert!(path.join("empty-dir").is_dir());
        assert_eq!(std::fs::read(path.join("file")).unwrap(), vec![45u8; 90000]);
        assert_eq!(std::fs::metadata(path.join("empty")).unwrap().len(), 0);
    }
    #[test]
    fn html_offsets_are_bytes() {
        let s = "<b>漢字🌈</b>".as_bytes();
        assert_eq!(
            os::html_from_windows(&os::html_to_windows(s).unwrap()).unwrap(),
            s
        );
    }
    #[test]
    fn blocked_paste_never_overwrites_new_copy() {
        let mut p = Pair::new();
        let c = Content::text(b"source".into());
        p.set(0, &c);
        p.a.command("SELECT 1 0 copy 0 0");
        p.a.command("CONTEXT 2 1 1");
        p.a.command("PASTE 1 1 2 0 1");
        p.step();
        let own = Content::text(b"keep".into());
        p.bb.apply(p.bb.revision(), &own).unwrap();
        p.steps(300);
        assert_eq!(p.bb.0.borrow().content, own);
    }
    #[derive(Clone, Default)]
    struct VirtualBoard {
        board: TestBoard,
        selection: Rc<RefCell<Option<progressive::Selection>>>,
    }
    impl Board for VirtualBoard {
        fn progressive(&self) -> bool {
            true
        }
        fn revision(&self) -> u64 {
            self.board.revision()
        }
        fn capture(&self, r: u64) -> io::Result<Content> {
            self.board.capture(r)
        }
        fn apply(&mut self, r: u64, v: &Content) -> io::Result<u64> {
            self.board.apply(r, v)
        }
        fn publish(&mut self, r: u64, selection: &progressive::Selection) -> io::Result<u64> {
            let rev = self.board.apply(r, &Content::default())?;
            *self.selection.borrow_mut() = Some(selection.clone());
            Ok(rev)
        }
    }
    #[test]
    fn explorer_is_published_before_large_file_completion() {
        let tmp = Scratch::new("progressive").unwrap();
        let path = tmp.directory().join("large.bin");
        let bytes = vec![27u8; 2 << 20];
        std::fs::write(&path, &bytes).unwrap();
        let mut pair = Pair::new();
        let target = VirtualBoard::default();
        pair.b = Engine::with_board(Role::Target, 0xabcdef, Box::new(target.clone()));
        pair.steps(500);
        let input = Content {
            items: vec![vec![Rep::file(0)]],
            files: vec![path],
        };
        pair.a.command("SELECT 1 0 copy 0 0");
        pair.set(0, &input);
        pair.a.command("CONTEXT 2 1 1");
        pair.a.command("PASTE 1 1 2 0 1");
        for _ in 0..400 {
            pair.step();
            if target.selection.borrow().is_some() {
                break;
            }
        }
        let selection = target
            .selection
            .borrow()
            .clone()
            .expect("Explorer file descriptors must be published");
        let file = &selection.entries[0];
        let end = file.offset + file.size - 1;
        assert_eq!(
            selection.read(end, &mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        pair.steps(350);
        let mut last = [0];
        assert_eq!(selection.read(end, &mut last).unwrap(), 1);
        assert_eq!(last[0], 27);
    }
    #[test]
    fn mixed_file_reference_and_text_commit_together_after_final_digest() {
        let tmp = Scratch::new("mixed-file-formats").unwrap();
        let path = tmp.directory().join("preserve.bin");
        let bytes = vec![37u8; 1 << 20];
        std::fs::write(&path, &bytes).unwrap();
        let content = Content {
            items: vec![
                vec![Rep::file(0), Rep::new("text", b"caption".into())],
                vec![Rep::new("html", b"<b>item two</b>".into())],
            ],
            files: vec![path],
        };
        let mut pair = Pair::new();
        let mut target = VirtualBoard::default();
        let old = Content::text(b"local original".into());
        let revision = target.board.apply(0, &old).unwrap();
        pair.b = Engine::with_board(Role::Target, 0xabcdef, Box::new(target.clone()));
        pair.steps(500);
        pair.a.command("SELECT 1 0 copy 0 0");
        pair.set(0, &content);
        pair.a.command("CONTEXT 2 1 1");
        pair.a.command("PASTE 1 1 2 0 1");
        for _ in 0..500 {
            pair.step();
            if pair.b.lease.as_ref().is_some_and(|l| l.selection.is_some()) {
                break;
            }
        }
        assert!(pair.b.lease.as_ref().unwrap().selection.is_some());
        assert_eq!(target.board.capture(revision).unwrap(), old);
        for _ in 0..1600 {
            pair.step();
            if target.board.revision() != revision {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(target.board.revision(), revision + 1);
        assert!(
            target.selection.borrow().is_none(),
            "mixed selection must not transiently publish files alone"
        );
        let value = target.board.capture(revision + 1).unwrap();
        assert_eq!(value.items, content.items);
        assert_eq!(std::fs::read(&value.files[0]).unwrap(), bytes);
        target
            .board
            .apply(revision + 1, &Content::text(b"new copy".into()))
            .unwrap();
        pair.step();
        pair.b.disconnect();
        assert_eq!(std::fs::read(&value.files[0]).unwrap(), bytes);
    }

    #[test]
    fn compatible_again_requires_fresh_snapshot_and_reemits_link() {
        let mut pair = Pair::new();
        assert!(pair.a.peer_ready() && pair.b.peer_ready());
        pair.a.events.clear();
        let mut offer = b"WKOD".to_vec();
        offer.extend(15u32.to_le_bytes());
        offer.extend(pair.b.stamp.to_le_bytes());
        offer.extend(pair.b.stamp.to_le_bytes());
        offer.extend((64u32 << 20).to_le_bytes());
        offer.extend(5u32.to_le_bytes());
        pair.a.event(Event::Advertisement(3, offer.clone()));
        assert!(!pair.a.peer_ready());
        offer[4..8].copy_from_slice(&16u32.to_le_bytes());
        pair.a.event(Event::Advertisement(3, offer));
        assert!(!pair.a.peer_ready());
        pair.a.event(Event::Advertisement(0x42, pair.b.metadata()));
        assert!(pair.a.peer_ready());
        assert_eq!(
            pair.a
                .events
                .iter()
                .filter(|s| s.as_str() == "WKCLIP_LINK 1")
                .count(),
            1
        );
        pair.a.disconnect();
        assert!(!pair.a.peer_ready());
    }

    #[test]
    fn windows_names_are_checked_before_creation() {
        for n in [
            "CON.txt", "LPT9", "a:b", "end.", "end ", "COM¹", "..", "AUX.foo",
        ] {
            assert!(!files::valid_name(n))
        }
        assert!(files::valid_name("中文.txt"));
    }
}

// Only the isolated macOS Swift/Rust interoperability harness links this ABI.
#[cfg(all(feature = "cross-os-interop-test", target_os = "macos"))]
#[path = "../../../tests/cross_os_rust_peer.rs"]
mod interop;

/// Call once on normal process exit after stopping all USB/clipboard workers.
pub fn shutdown_explorer() {
    #[cfg(windows)]
    progressive::win::shutdown();
}

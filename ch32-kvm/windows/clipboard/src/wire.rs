//! Build-16 WKC3 reliable control channel. Session IDs and final ACKs are
//! independent in each direction; the final ACK records semantic acceptance.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

pub(crate) const MAX: usize = 1_500_000;
pub(crate) fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}
pub(crate) fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
pub(crate) fn hash(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}
pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(2 * b.len());
    for v in b {
        let _ = write!(&mut s, "{v:02x}");
    }
    s
}
#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub kind: String,
    pub nonce: u64,
    pub name: Option<String>,
    pub body: Vec<u8>,
}
impl Message {
    pub fn new(kind: &str, nonce: u64, body: Vec<u8>) -> Self {
        Self {
            kind: kind.into(),
            nonce,
            name: None,
            body,
        }
    }
    fn encode(&self) -> Vec<u8> {
        let mut j = json!({"version":1,"kind":self.kind,"nonce":self.nonce.to_string(),"size":self.body.len(),"sha256":hex(&hash(&self.body)),"body":STANDARD.encode(&self.body)});
        if let Some(n) = &self.name {
            j["name"] = json!(n)
        }
        let b = serde_json::to_vec(&j).expect("JSON value");
        let mut out = hash(&b).to_vec();
        out.extend(b);
        out
    }
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 33 || b.len() > MAX || hash(&b[32..]) != b[..32] {
            return None;
        }
        let j: Value = serde_json::from_slice(&b[32..]).ok()?;
        let nonce: u64 = j["nonce"].as_str()?.parse().ok()?;
        let size = j["size"].as_u64()?;
        if j["version"] != 1 || nonce == 0 || size > 1 << 20 || !j["fileID"].is_null() {
            return None;
        }
        let body = STANDARD.decode(j["body"].as_str()?).ok()?;
        if body.len() as u64 != size || j["sha256"] != hex(&hash(&body)) {
            return None;
        }
        Some(Self {
            kind: j["kind"].as_str()?.to_owned(),
            nonce,
            name: j["name"].as_str().map(str::to_owned),
            body,
        })
    }
}
pub(crate) fn report(
    kind: u8,
    flags: u8,
    session: u64,
    seq: u32,
    id: u32,
    body: &[u8],
) -> [u8; 64] {
    let mut b = [0; 64];
    b[..4].copy_from_slice(b"WKC3");
    b[4] = kind;
    b[5] = flags;
    b[6..8].copy_from_slice(&(body.len() as u16).to_le_bytes());
    b[8..16].copy_from_slice(&session.to_le_bytes());
    b[16..20].copy_from_slice(&seq.to_le_bytes());
    b[20..24].copy_from_slice(&id.to_le_bytes());
    b[24..24 + body.len()].copy_from_slice(body);
    b
}
struct Tx {
    message: Message,
    bytes: Vec<u8>,
    id: u32,
    acked: usize,
    sent: usize,
    last: u64,
    retries: u8,
}
struct Rx {
    id: u32,
    next: u32,
    data: Vec<u8>,
}
pub(crate) enum Event {
    None,
    Connected,
    PeerReset,
    Message(u32, u32, Vec<u8>),
    Completed(Message, bool),
    Advertisement(u8, Vec<u8>),
}
pub(crate) struct Link {
    pub local: u64,
    pub remote: u64,
    pub ready: bool,
    pub out: VecDeque<[u8; 64]>,
    pub pending: VecDeque<Message>,
    tx: Option<Tx>,
    rx: Option<Rx>,
    done: Option<(u32, u32, bool)>,
    next_id: u32,
    last_rx_id: u32,
    retired: VecDeque<u64>,
    last_rx: u64,
    hello: Option<u64>,
}
impl Link {
    pub fn new(session: u64) -> Self {
        Self {
            local: session.max(1),
            remote: 0,
            ready: false,
            out: VecDeque::new(),
            pending: VecDeque::new(),
            tx: None,
            rx: None,
            done: None,
            next_id: 0,
            last_rx_id: 0,
            retired: VecDeque::new(),
            last_rx: 0,
            hello: None,
        }
    }
    fn reset_streams(&mut self) {
        self.tx = None;
        self.rx = None;
        self.done = None;
        self.last_rx_id = 0;
        self.pending.clear();
        self.out.clear();
        self.ready = false;
        self.hello = None
    }
    pub fn forget_tx(&mut self, nonce: u64) {
        self.pending.retain(|m| m.nonce != nonce);
        if self.tx.as_ref().is_some_and(|t| t.message.nonce == nonce) {
            let t = self.tx.take().unwrap();
            self.out.retain(|b| b[4] != 3 || le32(&b[20..]) != t.id);
            self.out.push_back(report(5, 0, self.local, 0, t.id, &[]));
        }
    }
    pub fn tick(&mut self, now: u64) -> Option<Event> {
        if self.ready && now.saturating_sub(self.last_rx) > 3000 {
            // Silence does not prove the peer restarted. Rotate our challenge,
            // but retain its identity and the high-water mark for old DATA.
            let last_rx_id = self.last_rx_id;
            self.reset_streams();
            self.last_rx_id = last_rx_id;
            self.local = self.local.wrapping_add(1).max(1);
            return Some(Event::PeerReset);
        }
        if !self.ready {
            if self.hello.is_none_or(|v| now.saturating_sub(v) >= 500) {
                self.out.push_back(report(1, 0, self.local, 0, 0, &[]));
                self.hello = Some(now)
            }
            return None;
        }
        if self.tx.is_none() {
            if let Some(message) = self.pending.pop_front() {
                self.next_id = self.next_id.wrapping_add(1).max(1);
                let bytes = message.encode();
                self.tx = Some(Tx {
                    message,
                    bytes,
                    id: self.next_id,
                    acked: 0,
                    sent: 0,
                    last: now,
                    retries: 0,
                })
            }
        }
        if let Some(t) = self.tx.as_mut() {
            if t.sent > t.acked && now.saturating_sub(t.last) >= 200 {
                if t.retries >= 15 {
                    let t = self.tx.take().unwrap();
                    return Some(Event::Completed(t.message, false));
                }
                t.sent = t.acked;
                t.retries += 1;
            }
            let count = t.bytes.len().div_ceil(40);
            while t.sent < count && t.sent < t.acked + 4 && self.out.len() < 128 {
                let i = t.sent;
                let s = i * 40;
                let end = (s + 40).min(t.bytes.len());
                self.out.push_back(report(
                    3,
                    u8::from(i == 0) | if i + 1 == count { 2 } else { 0 },
                    self.local,
                    i as u32,
                    t.id,
                    &t.bytes[s..end],
                ));
                t.sent += 1;
                t.last = now;
            }
        }
        None
    }
    pub fn invalidate_receipt(&mut self, id: u32) {
        if let Some((done, end, _)) = self.done {
            if done == id {
                self.done = Some((id, end, false));
            }
        }
    }
    pub fn accept(&mut self, id: u32, seq: u32, accepted: bool) {
        self.done = Some((id, seq, accepted));
        self.ack(id, seq, accepted)
    }
    fn ack(&mut self, id: u32, seq: u32, ok: bool) {
        self.out.push_back(report(
            4,
            if ok { 0 } else { 128 },
            self.remote,
            seq,
            id,
            &[],
        ))
    }
    pub fn receive(&mut self, b: &[u8; 64], now: u64) -> Event {
        let n = u16::from_le_bytes([b[6], b[7]]) as usize;
        if &b[..4] != b"WKC3" || n > 40 {
            return Event::None;
        }
        let session = le64(&b[8..]);
        let seq = le32(&b[16..]);
        let id = le32(&b[20..]);
        let body = &b[24..24 + n];
        if session == 0 {
            return Event::None;
        }
        match b[4] {
            1 if n == 0 && b[5] == 0 && !self.retired.contains(&session) => {
                let changed = self.remote != 0 && session != self.remote;
                if changed {
                    if self.ready {
                        self.local = self.local.wrapping_add(1).max(1);
                    }
                    self.retired.push_back(self.remote);
                    if self.retired.len() > 64 {
                        self.retired.pop_front();
                    }
                    self.reset_streams()
                }
                self.remote = session;
                self.last_rx = now;
                self.out
                    .push_back(report(2, 0, session, 0, 0, &self.local.to_le_bytes()));
                if !self.ready {
                    self.out.push_back(report(1, 0, self.local, 0, 0, &[]))
                }
                if changed {
                    return Event::PeerReset;
                }
            }
            2 if n == 8 && session == self.local => {
                let peer = le64(body);
                if peer != 0
                    && !self.retired.contains(&peer)
                    && (self.remote == 0 || self.remote == peer)
                {
                    self.remote = peer;
                    self.last_rx = now;
                    if !self.ready {
                        self.ready = true;
                        return Event::Connected;
                    }
                }
            }
            6 | 7 if self.ready && session == self.remote => {
                self.last_rx = now;
                if b[4] == 6 {
                    self.out.push_back(report(7, 0, self.local, 0, 0, &[]))
                }
                if seq == 0 && id == 0 {
                    return Event::Advertisement(b[5], body.to_vec());
                }
            }
            5 if session == self.local && self.tx.as_ref().is_some_and(|t| t.id == id) => {
                let t = self.tx.take().unwrap();
                return Event::Completed(t.message, false);
            }
            5 if session == self.remote => {
                if self.rx.as_ref().is_some_and(|r| r.id == id) {
                    self.rx = None
                }
            }
            4 if self.ready && session == self.local => {
                if let Some(t) = &mut self.tx {
                    if t.id == id && (seq as usize) < t.sent {
                        self.last_rx = now;
                        if b[5] & 128 != 0 {
                            let t = self.tx.take().unwrap();
                            return Event::Completed(t.message, false);
                        }
                        let advance = seq as usize + 1;
                        if advance > t.acked {
                            t.acked = advance;
                            t.retries = 0;
                            t.last = now
                        }
                        if t.acked == t.bytes.len().div_ceil(40) {
                            let t = self.tx.take().unwrap();
                            return Event::Completed(t.message, true);
                        }
                    }
                }
            }
            3 if self.ready && session == self.remote && id != 0 && n > 0 && b[5] & !3 == 0 => {
                self.last_rx = now;
                if let Some((done, end, ok)) = self.done {
                    if id == done {
                        self.ack(id, end, ok);
                        return Event::None;
                    }
                }
                if self.rx.as_ref().map(|r| r.id) != Some(id) {
                    if seq != 0 || b[5] & 1 == 0 {
                        return Event::None;
                    }
                    if self.last_rx_id != 0 && (id.wrapping_sub(self.last_rx_id) as i32) <= 0 {
                        self.ack(id, seq, false);
                        return Event::None;
                    }
                    self.last_rx_id = id;
                    self.rx = Some(Rx {
                        id,
                        next: 0,
                        data: Vec::new(),
                    })
                }
                let r = self.rx.as_mut().unwrap();
                if seq != r.next {
                    let next = r.next;
                    if next != 0 {
                        self.ack(id, next - 1, true)
                    }
                    return Event::None;
                }
                if (seq == 0) != (b[5] & 1 != 0) || n + r.data.len() > MAX {
                    self.rx = None;
                    self.accept(id, seq, false);
                    return Event::None;
                }
                r.data.extend(body);
                r.next += 1;
                if b[5] & 2 != 0 {
                    let r = self.rx.take().unwrap();
                    return Event::Message(id, seq, r.data);
                }
                self.ack(id, seq, true)
            }
            _ => {}
        }
        Event::None
    }
}

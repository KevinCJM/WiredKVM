//! WKB5 controls ride the independent priority lane, WKS5 verified cells the
//! file CDC. Bounded transmit credit allows a cancel/new paste without draining
//! a file. The physical endpoint forwards the grant to the firmware too.
use crate::{
    files::{uuid, Offer, Scratch, Source},
    payload::invalid,
    wire::{le32, le64},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
};
pub(crate) fn cmd(kind: u8, origin: u8, epoch: u64, id: [u8; 16], generation: u64) -> [u8; 64] {
    let mut b = [0; 64];
    b[..4].copy_from_slice(b"WKB5");
    b[4] = kind;
    b[5] = origin;
    b[8..16].copy_from_slice(&epoch.to_le_bytes());
    b[16..32].copy_from_slice(&id);
    b[32..40].copy_from_slice(&generation.to_le_bytes());
    let crc = crc(&b[..60]);
    b[60..].copy_from_slice(&crc.to_le_bytes());
    b
}
fn crc(b: &[u8]) -> u32 {
    let mut c = u32::MAX;
    for v in b {
        c ^= u32::from(*v);
        for _ in 0..8 {
            c = (c >> 1) ^ if c & 1 != 0 { 0xedb88320 } else { 0 }
        }
    }
    !c
}
pub(crate) fn valid_cmd(b: &[u8; 64]) -> bool {
    &b[..4] == b"WKB5"
        && b[5] < 2
        && b[6..8] == [0; 2]
        && b[40..60] == [0; 20]
        && le32(&b[60..]) == crc(&b[..60])
}
fn cell(kind: u8, epoch: u64, id: [u8; 16], off: u64, body: &[u8]) -> [u8; 512] {
    let mut b = [0; 512];
    b[..4].copy_from_slice(b"WKS5");
    b[4..8].copy_from_slice(&512u32.to_le_bytes());
    b[8] = kind;
    b[12..20].copy_from_slice(&epoch.to_le_bytes());
    b[20..36].copy_from_slice(&id);
    b[36..44].copy_from_slice(&off.to_le_bytes());
    b[44..48].copy_from_slice(&(body.len() as u32).to_le_bytes());
    let mut h = Sha256::new();
    h.update(&b[..48]);
    h.update(body);
    b[48..80].copy_from_slice(&h.finalize());
    b[80..80 + body.len()].copy_from_slice(body);
    b
}
struct Tx {
    activity: u64,
    source: Source,
    offer: Offer,
    offset: u64,
    acked: u64,
    allowed: bool,
    done: bool,
    hash: Sha256,
}
struct Rx {
    activity: u64,
    prefix: Option<std::sync::Arc<crate::progressive::Prefix>>,
    manifest: Vec<u8>,
    published: bool,
    scratch: std::sync::Arc<Scratch>,
    file: File,
    offer: Offer,
    offset: u64,
    hash: Sha256,
    accepted: bool,
    dirty: bool,
}
pub(crate) struct Delivered {
    pub offer: Offer,
    pub scratch: std::sync::Arc<Scratch>,
    pub file: File,
}
pub(crate) struct Streams {
    side: u8,
    pub epoch: u64,
    tx: HashMap<[u8; 16], Tx>,
    rx: HashMap<[u8; 16], Rx>,
    last: u64,
    now: u64,
    pub controls: VecDeque<[u8; 64]>,
    out: VecDeque<[u8; 512]>,
    pub failures: VecDeque<u64>,
    pub progressive: bool,
    pub selections: VecDeque<(u64, String, crate::progressive::Selection)>,
    pending_retire: Vec<([u8; 16], u64)>,
}
impl Streams {
    pub fn new(side: u8, epoch: u64) -> Self {
        Self {
            side,
            epoch,
            tx: HashMap::new(),
            rx: HashMap::new(),
            last: 0,
            now: 0,
            controls: VecDeque::new(),
            out: VecDeque::new(),
            failures: VecDeque::new(),
            progressive: false,
            selections: VecDeque::new(),
            pending_retire: vec![],
        }
    }
    pub fn send(&mut self, offer: Offer, source: Source) -> io::Result<()> {
        if self.tx.len() >= 4 || self.tx.contains_key(&offer.id) {
            return Err(invalid());
        }
        self.tx.insert(
            offer.id,
            Tx {
                activity: self.now,
                source,
                offer,
                offset: 0,
                acked: 0,
                allowed: false,
                done: false,
                hash: Sha256::new(),
            },
        );
        Ok(())
    }
    pub fn expect(&mut self, offer: Offer) -> io::Result<()> {
        if self.rx.len() >= 4 || self.rx.contains_key(&offer.id) {
            return Err(invalid());
        }
        #[cfg(windows)]
        {
            let promised: u64 = self.rx.values().map(|r| r.offer.size - r.offset).sum();
            if crate::files::available_storage()?
                < promised
                    .saturating_add(offer.size)
                    .saturating_add(256 << 20)
            {
                return Err(invalid());
            }
        }
        let scratch = std::sync::Arc::new(Scratch::new(&uuid(offer.id))?);
        let file = scratch.file()?;
        self.controls.push_back(cmd(
            2,
            1 - self.side,
            self.epoch,
            offer.id,
            offer.generation,
        ));
        let prefix = if self.progressive && matches!(offer.kind.as_str(), "file" | "collection") {
            Some(crate::progressive::Prefix::new(scratch.clone())?)
        } else {
            None
        };
        let published = offer.kind == "file" && prefix.is_some();
        if let Some(p) = prefix.as_ref().filter(|_| published) {
            let selection = crate::progressive::Selection::from_offer(&offer, p.clone(), &[])?;
            self.selections
                .push_back((offer.nonce, uuid(offer.id), selection))
        }
        self.rx.insert(
            offer.id,
            Rx {
                activity: self.now,
                prefix,
                manifest: vec![],
                published,
                scratch,
                file,
                offer,
                offset: 0,
                hash: Sha256::new(),
                accepted: false,
                dirty: false,
            },
        );
        Ok(())
    }
    pub fn abort(&mut self, nonce: u64) {
        let tx: Vec<_> = self
            .tx
            .values()
            .filter(|i| i.offer.nonce == nonce)
            .map(|i| (i.offer.id, i.offer.generation, self.side))
            .chain(
                self.rx
                    .values()
                    .filter(|i| i.offer.nonce == nonce)
                    .map(|i| (i.offer.id, i.offer.generation, 1 - self.side)),
            )
            .collect();
        for (id, g, side) in tx {
            self.purge(id);
            self.controls.push_back(cmd(3, side, self.epoch, id, g))
        }
    }
    fn purge(&mut self, id: [u8; 16]) {
        self.tx.remove(&id);
        if let Some(r) = self.rx.remove(&id) {
            if let Some(p) = r.prefix {
                p.cancel()
            }
        }
        self.selections.retain(|(_, i, _)| *i != uuid(id));
        self.out.retain(|c| c[20..36] != id);
        self.controls.retain(|c| c[16..32] != id)
    }
    fn fail(&mut self, id: [u8; 16]) {
        if let Some(n) = self
            .tx
            .get(&id)
            .map(|v| v.offer.nonce)
            .or_else(|| self.rx.get(&id).map(|v| v.offer.nonce))
        {
            self.abort(n);
            self.failures.push_back(n)
        }
    }
    pub fn control(&mut self, b: &[u8; 64]) {
        if !valid_cmd(b) || self.epoch == 0 || le64(&b[8..]) != self.epoch {
            return;
        }
        let id: [u8; 16] = b[16..32].try_into().unwrap();
        let g = le64(&b[32..]);
        let reply = |k| cmd(k, b[5], self.epoch, id, g);
        match b[4] {
            2 if b[5] == self.side => {
                if let Some(t) = self.tx.get_mut(&id) {
                    if t.offer.generation == g {
                        t.allowed = true;
                        t.activity = self.now;
                        self.controls.push_back(reply(4));
                    }
                }
            }
            4 if b[5] != self.side => {
                if let Some(r) = self.rx.get_mut(&id) {
                    if r.offer.generation == g {
                        r.accepted = true;
                    }
                }
            }
            3 => {
                let r = reply(5);
                self.fail(id);
                self.controls.push_back(r)
            }
            6 => self.controls.push_back(reply(8)),
            8 => self
                .pending_retire
                .retain(|&(i, generation)| id != i || g != generation),
            _ => {}
        }
    }
    pub fn tick(&mut self, now: u64) {
        self.now = now;
        let expired: Vec<_> = self
            .tx
            .iter()
            .filter(|(_, t)| now.saturating_sub(t.activity) >= 60_000)
            .map(|(id, _)| *id)
            .chain(
                self.rx
                    .iter()
                    .filter(|(_, r)| now.saturating_sub(r.activity) >= 60_000)
                    .map(|(id, _)| *id),
            )
            .collect();
        for id in expired {
            self.fail(id)
        }
        let cancelled: Vec<_> = self
            .rx
            .iter()
            .filter(|(_, r)| r.prefix.as_ref().is_some_and(|p| p.cancelled()))
            .map(|(id, _)| *id)
            .collect();
        for id in cancelled {
            self.fail(id)
        }
        if self.epoch == 0 {
            return;
        }
        if self.last == 0 || now.saturating_sub(self.last) >= 500 {
            self.last = now;
            self.controls
                .push_back(cmd(1, self.side, self.epoch, [0; 16], 0));
            for r in self.rx.values() {
                if !r.accepted {
                    self.controls.push_back(cmd(
                        2,
                        1 - self.side,
                        self.epoch,
                        r.offer.id,
                        r.offer.generation,
                    ))
                }
            }
            for &(id, g) in &self.pending_retire {
                self.controls
                    .push_back(cmd(6, self.side, self.epoch, id, g))
            }
        }
        for r in self.rx.values_mut() {
            if r.dirty {
                let id = r.offer.id;
                self.out.retain(|f| !(f[8] == 3 && f[20..36] == id));
                self.out.push_back(cell(3, self.epoch, id, r.offset, &[]));
                r.dirty = false
            }
        }
    }
    pub fn next(&mut self) -> Option<[u8; 512]> {
        if let Some(b) = self.out.pop_front() {
            return Some(b);
        }
        let t = self.tx.values_mut().find(|t| {
            t.allowed
                && !t.done
                && (t.offset < t.offer.size && t.offset - t.acked < 128 * 432
                    || t.acked == t.offset && t.offset == t.offer.size)
        })?;
        let id = t.offer.id;
        if t.offset == t.offer.size {
            let mut extra = [0];
            if !matches!(t.source.data.read(&mut extra), Ok(0)) {
                self.fail(id);
                return None;
            }
            t.done = true;
            return Some(cell(
                2,
                self.epoch,
                id,
                t.offset,
                &t.hash.clone().finalize(),
            ));
        }
        let mut b = [0; 432];
        let credit = 128 * 432 - (t.offset - t.acked);
        let n = (t.offer.size - t.offset).min(432).min(credit) as usize;
        if t.source.data.read_exact(&mut b[..n]).is_err() {
            self.fail(id);
            return None;
        }
        let off = t.offset;
        t.offset += n as u64;
        t.hash.update(&b[..n]);
        Some(cell(1, self.epoch, id, off, &b[..n]))
    }
    pub fn receive(&mut self, b: &[u8; 512]) -> io::Result<Option<Delivered>> {
        if &b[..4] != b"WKS5"
            || le32(&b[4..]) != 512
            || b[9..12] != [0; 3]
            || le64(&b[12..]) != self.epoch
            || self.epoch == 0
        {
            return Ok(None);
        }
        let id: [u8; 16] = b[20..36].try_into().unwrap();
        if !self.rx.contains_key(&id) && !self.tx.contains_key(&id) {
            return Ok(None);
        }
        let r = self.apply_cell(id, b);
        if r.is_err() {
            self.fail(id)
        }
        r
    }
    fn apply_cell(&mut self, id: [u8; 16], b: &[u8; 512]) -> io::Result<Option<Delivered>> {
        let off = le64(&b[36..]);
        let n = le32(&b[44..]) as usize;
        if n > 432 || b[80 + n..].iter().any(|&v| v != 0) {
            return Err(invalid());
        }
        let body = &b[80..80 + n];
        let mut h = Sha256::new();
        h.update(&b[..48]);
        h.update(body);
        if h.finalize()[..] != b[48..80] {
            return Err(invalid());
        }
        if b[8] == 3 || b[8] == 5 {
            let t = self.tx.get_mut(&id).ok_or_else(invalid)?;
            if n != 0 || off < t.acked || off > t.offset {
                return Err(invalid());
            }
            if off > t.acked {
                t.activity = self.now;
            }
            t.acked = off;
            if b[8] == 5 {
                if !t.done || off != t.offer.size {
                    return Err(invalid());
                }
                let g = t.offer.generation;
                self.tx.remove(&id);
                if self.pending_retire.len() < 16 {
                    self.pending_retire.push((id, g))
                }
                self.controls
                    .push_back(cmd(6, self.side, self.epoch, id, g))
            }
            return Ok(None);
        }
        let r = self.rx.get_mut(&id).ok_or_else(invalid)?;
        if r.offset != off {
            return Err(invalid());
        }
        if b[8] == 1 && n != 0 && n as u64 <= r.offer.size - off {
            r.file.write_all(body)?;
            r.offset += n as u64;
            r.activity = self.now;
            r.hash.update(body);
            r.dirty = true;
            if let Some(p) = r.prefix.as_ref() {
                p.advance(r.offset);
                if !r.published {
                    if let Some(n) = r.offer.manifest {
                        let count = body.len().min(n - r.manifest.len());
                        r.manifest.extend(&body[..count]);
                        if r.manifest.len() == n {
                            let sel = crate::progressive::Selection::from_offer(
                                &r.offer,
                                p.clone(),
                                &r.manifest,
                            )?;
                            r.manifest.clear();
                            r.published = true;
                            self.selections.push_back((r.offer.nonce, uuid(id), sel));
                        }
                    }
                }
            }
            return Ok(None);
        }
        if b[8] != 2 || off != r.offer.size || n != 32 || r.hash.clone().finalize()[..] != *body {
            return Err(invalid());
        }
        let mut r = self.rx.remove(&id).unwrap();
        if let Some(p) = r.prefix.as_ref() {
            p.finish()
        }
        r.file.seek(SeekFrom::Start(0))?;
        self.out.push_back(cell(5, self.epoch, id, off, &[]));
        Ok(Some(Delivered {
            offer: r.offer,
            scratch: r.scratch,
            file: r.file,
        }))
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        for r in self.rx.values() {
            if let Some(p) = &r.prefix {
                p.cancel()
            }
        }
    }
}

#[cfg(test)]
mod credit_tests {
    use super::*;

    #[test]
    fn data_cells_respect_every_partial_window_and_stop_until_ack() {
        const WINDOW: u64 = 128 * 432;
        let id = [1; 16];
        for credit in 1..=432 {
            let mut streams = Streams::new(0, 7);
            let source = Source::bytes(vec![0x5a; 432]);
            let offer = Offer {
                id,
                nonce: 1,
                generation: 1,
                size: WINDOW + 432,
                kind: "file".into(),
                name: "test".into(),
                manifest: None,
                digest: None,
            };
            streams.send(offer, source).unwrap();
            let tx = streams.tx.get_mut(&id).unwrap();
            tx.allowed = true;
            tx.offset = WINDOW;
            tx.acked = credit;
            let frame = streams.next().unwrap();
            assert_eq!(le64(&frame[36..]), WINDOW);
            assert_eq!(u64::from(le32(&frame[44..])), credit);
            assert!(streams.next().is_none());
        }
    }
}

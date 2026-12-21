#[path = "attrs.rs"]
mod attrs;
use crate::digest::Sha256;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const CHUNK: usize = 96 * 1024;
const MAX_META: usize = 64 * 1024;
const MAX_ENTRIES: usize = 500_000;
const MAX_RICH: u64 = 256 * 1024 * 1024;
const TYPES: &[&str] = &[
    "public.utf8-plain-text",
    "public.utf16-external-plain-text",
    "public.html",
    "public.rtf",
    "com.apple.flat-rtfd",
    "public.png",
    "public.tiff",
    "public.jpeg",
    "public.heic",
    "com.adobe.pdf",
    "public.url",
];
pub(crate) fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn json<T: Serialize>(v: &T) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(v)?)
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Item {
    pub file: Option<String>,
    pub types: Vec<String>,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PortalFile {
    pub relative: String,
    pub size: u64,
    pub mtime: i64,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Manifest {
    pub items: Vec<Item>,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub portal: Vec<PortalFile>,
}
// Native capture keeps source paths strictly local. Only basenames enter the wire manifest.
#[derive(Deserialize)]
pub struct Export {
    pub items: Vec<Item>,
}
#[derive(Serialize, Deserialize, Debug)]
struct Header {
    path: String,
    size: u64,
    dir: bool,
    executable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<attrs::Metadata>,
}
struct Source {
    header: Header,
    src: PathBuf,
    signature: (u64, u64, u64, i64, i64, i64, i64),
}
fn signature(m: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && path.split('/').count() <= 128
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != ".." && c.len() <= 255 && !c.contains('\0'))
}
fn valid_items(items: &[Item]) -> io::Result<()> {
    if items.is_empty() || items.len() > 128 {
        return Err(invalid("unsupported item count"));
    }
    for item in items {
        if let Some(name) = &item.file {
            if !item.types.is_empty() || !safe(name) || name.contains('/') {
                return Err(invalid("invalid file item"));
            }
        } else if item.types.is_empty()
            || item.types.len() > TYPES.len()
            || item.types.iter().any(|t| !TYPES.contains(&t.as_str()))
            || item.types.iter().collect::<HashSet<_>>().len() != item.types.len()
        {
            return Err(invalid("invalid representations"));
        }
    }
    Ok(())
}
fn walk(
    src: PathBuf,
    path: String,
    entries: &mut Vec<Source>,
    preserve_metadata: bool,
    check: &mut impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    check()?;
    if entries.len() >= MAX_ENTRIES || !safe(&path) {
        return Err(invalid("tree limits"));
    }
    let m = fs::symlink_metadata(&src)?;
    if !m.is_file() && !m.is_dir() {
        return Err(invalid("symlink or special file in selection"));
    }
    let dir = m.is_dir();
    entries.push(Source {
        header: Header {
            path: path.clone(),
            size: if dir { 0 } else { m.len() },
            dir,
            executable: m.mode() & 0o111 != 0,
            metadata: if preserve_metadata {
                Some(attrs::Metadata::capture(&src, &m)?)
            } else {
                None
            },
        },
        src: src.clone(),
        signature: signature(&m),
    });
    if dir {
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid("non-UTF8 name"))?;
            walk(
                entry.path(),
                format!("{path}/{name}"),
                entries,
                preserve_metadata,
                check,
            )?;
        }
    }
    Ok(())
}
/// The transport wraps these bounded frames on a separate reliable, ordered lane.
pub fn send(
    id: u64,
    stage: &Path,
    check: impl Fn() -> io::Result<()>,
    finish_check: impl Fn() -> io::Result<()>,
    finder_gate: Option<&dyn Fn() -> io::Result<()>>,
    mut sink: impl FnMut(Vec<u8>) -> bool,
) -> io::Result<()> {
    let bytes = fs::read(stage.join("export.json"))?;
    if bytes.len() > MAX_META {
        return Err(invalid("export metadata too large"));
    }
    let mut emit = |tag: u8, body: &[u8]| -> io::Result<()> {
        check()?;
        let mut frame = Vec::with_capacity(9 + body.len());
        frame.extend(id.to_be_bytes());
        frame.push(tag);
        frame.extend_from_slice(body);
        if sink(frame) {
            Ok(())
        } else {
            Err(invalid("bulk link closed"))
        }
    };
    let mut last = Instant::now();
    let mut scan = || {
        check()?;
        if last.elapsed() > Duration::from_secs(2) {
            emit(8, &[])?;
            last = Instant::now();
        }
        Ok(())
    };
    let mut exp: Export = serde_json::from_slice(&bytes)?;
    let mut entries = Vec::new();
    for (i, item) in exp.items.iter_mut().enumerate() {
        if let Some(path) = &mut item.file {
            let src = PathBuf::from(&*path);
            let name = src
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| invalid("invalid root name"))?
                .to_owned();
            walk(src, format!("{i}/{name}"), &mut entries, true, &mut scan)?;
            *path = name;
        } else {
            for j in 0..item.types.len() {
                let path = format!("{i}/r{j}");
                walk(stage.join(&path), path, &mut entries, false, &mut scan)?;
            }
        }
    }
    valid_items(&exp.items)?;
    let mut total = 0u64;
    for e in &entries {
        let extra = e
            .header
            .metadata
            .as_ref()
            .map(|m| m.bytes())
            .transpose()?
            .unwrap_or(0);
        total = total
            .checked_add(e.header.size)
            .and_then(|n| n.checked_add(extra))
            .ok_or_else(|| invalid("size overflow"))?;
    }
    let eligible = finder_gate.is_some()
        && total >= 8 * 1024 * 1024
        && entries.len() == exp.items.len()
        && entries.iter().all(|entry| !entry.header.dir)
        && exp.items.iter().all(|i| i.file.is_some());
    let portal = if eligible {
        entries
            .iter()
            .map(|e| {
                Some(PortalFile {
                    relative: e.header.path.clone(),
                    size: e.header.size,
                    mtime: e.header.metadata.as_ref()?.finder_mtime()?,
                })
            })
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    } else {
        vec![]
    };
    let progressive = !portal.is_empty();
    let manifest = Manifest {
        portal,
        items: exp.items,
        bytes: total,
    };
    let metadata = json(&manifest)?;
    if metadata.len() > MAX_META {
        return Err(invalid("manifest too large"));
    }
    emit(1, &metadata)?;
    if progressive {
        finder_gate.unwrap()()?;
    }
    let mut buf = vec![0; CHUNK];
    for entry in &entries {
        check()?;
        if signature(&fs::symlink_metadata(&entry.src)?) != entry.signature {
            return Err(invalid("source changed"));
        }
        let header = json(&entry.header)?;
        if header.len() > MAX_META {
            return Err(invalid("header too large"));
        }
        emit(2, &header)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&entry.src)?;
        if signature(&file.metadata()?) != entry.signature {
            return Err(invalid("source replaced"));
        }
        if !entry.header.dir {
            let mut hash = Sha256::new();
            let mut left = entry.header.size;
            while left > 0 {
                check()?;
                let limit = left.min(CHUNK as u64) as usize;
                file.read_exact(&mut buf[..limit])?;
                hash.update(&buf[..limit]);
                if progressive {
                    let mut frame = Vec::with_capacity(32 + limit);
                    let mut digest = Sha256::new();
                    digest.update(&buf[..limit]);
                    frame.extend(digest.finalize());
                    frame.extend_from_slice(&buf[..limit]);
                    emit(9, &frame)?;
                } else {
                    emit(3, &buf[..limit])?;
                }
                left -= limit as u64;
            }
            emit(4, &hash.finalize())?;
        }
        if let Some(meta) = &entry.header.metadata {
            meta.send(&entry.src, &file, &mut emit)?;
        }
        if signature(&file.metadata()?) != entry.signature {
            return Err(invalid("file changed during read"));
        }
    }
    let mut verified = Instant::now();
    for entry in &entries {
        check()?;
        if verified.elapsed() > Duration::from_secs(2) {
            emit(8, &[])?;
            verified = Instant::now();
        }
        if signature(&fs::symlink_metadata(&entry.src)?) != entry.signature {
            return Err(invalid("selection changed during transfer"));
        }
    }
    finish_check()?;
    emit(5, &[])
}
struct OpenFile {
    relative: String,
    size: u64,
    file: File,
    left: u64,
    hash: Sha256,
}
pub struct Receive {
    pub stage: PathBuf,
    manifest: Option<Manifest>,
    open: Option<OpenFile>,
    pending: Option<attrs::Pending>,
    dirs: Vec<(PathBuf, attrs::Stat)>,
    entries: usize,
    pub written: u64,
    rich: u64,
    roots: HashSet<String>,
}
impl Receive {
    pub fn new(stage: PathBuf) -> Self {
        Self {
            stage,
            manifest: None,
            open: None,
            pending: None,
            dirs: Vec::new(),
            entries: 0,
            written: 0,
            rich: 0,
            roots: HashSet::new(),
        }
    }
    pub fn portal(&self) -> &[PortalFile] {
        self.manifest
            .as_ref()
            .map(|m| m.portal.as_slice())
            .unwrap_or(&[])
    }
    pub fn prefix(&self) -> Option<(&str, u64)> {
        self.open
            .as_ref()
            .map(|f| (f.relative.as_str(), f.size - f.left))
    }
    pub fn has_files(&self) -> bool {
        self.manifest
            .as_ref()
            .is_some_and(|m| m.items.iter().any(|i| i.file.is_some()))
    }
    pub fn total(&self) -> u64 {
        self.manifest.as_ref().map(|m| m.bytes).unwrap_or(0)
    }
    fn root_set(m: &Manifest) -> HashSet<String> {
        let mut roots = HashSet::new();
        for (i, item) in m.items.iter().enumerate() {
            if let Some(name) = &item.file {
                roots.insert(format!("{i}/{name}"));
            } else {
                for j in 0..item.types.len() {
                    roots.insert(format!("{i}/r{j}"));
                }
            }
        }
        roots
    }
    pub fn handle(&mut self, tag: u8, body: &[u8]) -> io::Result<bool> {
        match tag {
            8 if body.is_empty() => (), // sender is enumerating or checking a large tree
            1 if self.manifest.is_none() && body.len() <= MAX_META => {
                let m: Manifest = serde_json::from_slice(body)?;
                valid_items(&m.items)?;
                if !m.portal.is_empty()
                    && (m.items.len() != m.portal.len()
                        || m.portal.iter().try_fold(0u64, |n, p| n.checked_add(p.size))
                            != Some(m.bytes)
                        || !m
                            .items
                            .iter()
                            .zip(&m.portal)
                            .enumerate()
                            .all(|(i, (it, p))| {
                                it.file
                                    .as_ref()
                                    .is_some_and(|name| p.relative == format!("{i}/{name}"))
                            }))
                {
                    return Err(invalid("invalid progressive file offer"));
                }
                for i in 0..m.items.len() {
                    fs::create_dir(self.stage.join(i.to_string()))?;
                }
                self.manifest = Some(m);
            }
            2 if self.manifest.is_some() && self.open.is_none() && body.len() <= MAX_META => {
                if let Some(last) = self.pending.take() {
                    last.finish(&mut self.dirs)?;
                }
                let h: Header = serde_json::from_slice(body)?;
                self.entries += 1;
                if self.entries > MAX_ENTRIES || !safe(&h.path) || (h.dir && h.size != 0) {
                    return Err(invalid("invalid tree entry"));
                }
                let (idx, rel) = h
                    .path
                    .split_once('/')
                    .ok_or_else(|| invalid("invalid path"))?;
                let i = idx.parse::<usize>().map_err(|_| invalid("invalid index"))?;
                let m = self.manifest.as_ref().unwrap();
                let item = m.items.get(i).ok_or_else(|| invalid("unknown item"))?;
                let extra = if let Some(meta) = &h.metadata {
                    if item.file.is_none() {
                        return Err(invalid("metadata on rich representation"));
                    }
                    meta.validate(h.dir)?;
                    meta.bytes()?
                } else {
                    0
                };
                if i.to_string() != idx
                    || h.size
                        .checked_add(extra)
                        .is_none_or(|n| n > m.bytes - self.written)
                {
                    return Err(invalid("mismatched entry"));
                }
                if let Some(name) = &item.file {
                    if rel == name {
                        self.roots.insert(h.path.clone());
                    } else if rel.split('/').next() != Some(name.as_str()) {
                        return Err(invalid("unreferenced file"));
                    }
                } else {
                    if h.dir
                        || !(0..item.types.len()).any(|j| rel == format!("r{j}"))
                        || h.size > MAX_RICH - self.rich
                    {
                        return Err(invalid("invalid rich segment"));
                    }
                    self.rich += h.size;
                    self.roots.insert(h.path.clone());
                }
                if !m.portal.is_empty()
                    && (h.dir
                        || h.executable
                        || m.portal[i].relative != h.path
                        || m.portal[i].size != h.size
                        || h.metadata.as_ref().and_then(attrs::Metadata::finder_mtime)
                            != Some(m.portal[i].mtime))
                {
                    return Err(invalid("progressive file metadata mismatch"));
                }
                let p = self.stage.join(&h.path);
                // The sender walks depth-first. Finalize each completed subtree
                // before its sibling so cancellation does not wait for the entire tree.
                while self.dirs.last().is_some_and(|(dir, _)| !p.starts_with(dir)) {
                    let (dir, stat) = self.dirs.pop().unwrap();
                    stat.restore(&dir, true)?;
                }
                if h.dir {
                    fs::create_dir(&p)?
                } else {
                    let f = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(if h.executable && item.file.is_some() {
                            0o700
                        } else {
                            0o600
                        })
                        .open(&p)?;
                    self.open = Some(OpenFile {
                        relative: h.path,
                        size: h.size,
                        file: f,
                        left: h.size,
                        hash: Sha256::new(),
                    });
                }
                if let Some(metadata) = h.metadata {
                    self.pending = Some(attrs::Pending::new(p, h.dir, metadata)?);
                }
            }
            6 if self.open.is_none() => {
                self.pending
                    .as_mut()
                    .ok_or_else(|| invalid("orphan attribute"))?
                    .write(body)?;
                self.written += body.len() as u64;
            }
            7 if self.open.is_none() => {
                self.pending
                    .as_mut()
                    .ok_or_else(|| invalid("orphan attribute"))?
                    .end(body)?;
            }
            3 | 9 if !body.is_empty() && body.len() <= CHUNK + 32 => {
                let progressive = !self.portal().is_empty();
                if (tag == 9) != progressive {
                    return Err(invalid("wrong file chunk mode"));
                }
                let body = if progressive {
                    if body.len() <= 32 {
                        return Err(invalid("empty progressive chunk"));
                    }
                    let (expected, data) = body.split_at(32);
                    let mut digest = Sha256::new();
                    digest.update(data);
                    if digest.finalize().as_slice() != expected {
                        return Err(invalid("chunk checksum mismatch"));
                    }
                    data
                } else {
                    body
                };
                if body.len() > CHUNK {
                    return Err(invalid("oversize chunk"));
                }
                let f = self
                    .open
                    .as_mut()
                    .ok_or_else(|| invalid("body without file"))?;
                if body.len() as u64 > f.left {
                    return Err(invalid("excess bytes"));
                }
                f.file.write_all(body)?;
                f.hash.update(body);
                f.left -= body.len() as u64;
                self.written += body.len() as u64;
            }
            4 => {
                let f = self
                    .open
                    .take()
                    .ok_or_else(|| invalid("end without file"))?;
                if f.left != 0 || f.hash.finalize().as_slice() != body {
                    return Err(invalid("checksum or length mismatch"));
                }
            }
            5 if self.open.is_none() && body.is_empty() => {
                if let Some(last) = self.pending.take() {
                    last.finish(&mut self.dirs)?;
                }
                let m = self
                    .manifest
                    .as_ref()
                    .ok_or_else(|| invalid("no manifest"))?;
                if self.written != m.bytes || self.roots != Self::root_set(m) {
                    return Err(invalid("incomplete manifest"));
                }
                for (path, stat) in self.dirs.drain(..).rev() {
                    stat.restore(&path, true)?;
                }
                fs::write(self.stage.join("import.json"), json(m)?)?;
                return Ok(true);
            }
            _ => return Err(invalid("invalid transfer frame")),
        }
        Ok(false)
    }
}
pub fn private_dir(p: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(p)
}

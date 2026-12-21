//! Portable WKTB0001 manifest and bounds, shared by Unix and Windows adapters.
use std::{
    collections::{HashMap, HashSet},
    io,
};
pub const MAX_ENTRIES: usize = 100_000;
pub const MAX_ROOTS: usize = 128;
pub const MAX_DEPTH: usize = 64;
pub const MAX_MANIFEST: usize = 8 * 1024 * 1024;
pub const MAX_TOTAL: u64 = 64 * 1024 * 1024 * 1024;
pub const MAX_READ: usize = 65_536;
const MAGIC: &[u8; 8] = b"WKTB0001";

#[derive(Debug)]
pub enum Error {
    Invalid,
    Limit,
    Changed,
    Cancelled,
    Unsupported,
    Io(io::Error),
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Directory = 1,
    File = 2,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub kind: Kind,
    pub size: u64,
    pub offset: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub entries: Vec<Entry>,
    pub roots: u32,
    pub payload_size: u64,
}

pub(crate) fn path_key(path: &str) -> Result<String> {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let mut depth = 0;
    for p in path.split('/') {
        depth += 1;
        if p.is_empty() || p == "." || p == ".." || p.len() > 255 {
            return Err(Error::Invalid);
        }
    }
    if depth > MAX_DEPTH {
        return Err(Error::Limit);
    }
    Ok(path.to_lowercase())
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        if self.entries.is_empty()
            || self.entries.len() > MAX_ENTRIES
            || self.roots == 0
            || self.roots as usize > MAX_ROOTS
        {
            return Err(Error::Limit);
        }
        let mut seen = HashMap::new();
        let mut keys = HashSet::new();
        let mut roots = 0;
        let mut offset: u64 = 0;
        let mut wire_len: usize = 32;
        for e in &self.entries {
            let key = path_key(&e.path)?;
            if !keys.insert(key) || seen.contains_key(&e.path) {
                return Err(Error::Invalid);
            }
            if let Some((parent, _)) = e.path.rsplit_once('/') {
                if seen.get(parent) != Some(&Kind::Directory) {
                    return Err(Error::Invalid);
                }
            } else {
                roots += 1;
            }
            if e.offset != offset || (e.kind == Kind::Directory && e.size != 0) {
                return Err(Error::Invalid);
            }
            offset = offset.checked_add(e.size).ok_or(Error::Limit)?;
            wire_len = wire_len
                .checked_add(24 + e.path.len())
                .ok_or(Error::Limit)?;
            if offset > MAX_TOTAL || wire_len > MAX_MANIFEST {
                return Err(Error::Limit);
            }
            seen.insert(e.path.clone(), e.kind);
        }
        if roots != self.roots || offset != self.payload_size {
            return Err(Error::Invalid);
        }
        if offset.checked_add(wire_len as u64).ok_or(Error::Limit)? > MAX_TOTAL {
            return Err(Error::Limit);
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.roots.to_le_bytes());
        out.extend_from_slice(&self.payload_size.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        for e in &self.entries {
            out.extend_from_slice(&[e.kind as u8, 0, 0, 0]);
            out.extend_from_slice(&(e.path.len() as u32).to_le_bytes());
            out.extend_from_slice(&e.size.to_le_bytes());
            out.extend_from_slice(&e.offset.to_le_bytes());
            out.extend_from_slice(e.path.as_bytes());
        }
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 32
            || bytes.len() > MAX_MANIFEST
            || &bytes[..8] != MAGIC
            || bytes[24..32] != [0; 8]
        {
            return Err(Error::Invalid);
        }
        let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if count == 0 || count > MAX_ENTRIES {
            return Err(Error::Limit);
        }
        let mut out = Self {
            entries: Vec::new(),
            roots: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            payload_size: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
        };
        let mut pos = 32usize;
        for _ in 0..count {
            if bytes.len() - pos < 24 || bytes[pos + 1..pos + 4] != [0; 3] {
                return Err(Error::Invalid);
            }
            let kind = match bytes[pos] {
                1 => Kind::Directory,
                2 => Kind::File,
                _ => return Err(Error::Invalid),
            };
            let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let size = u64::from_le_bytes(bytes[pos + 8..pos + 16].try_into().unwrap());
            let offset = u64::from_le_bytes(bytes[pos + 16..pos + 24].try_into().unwrap());
            pos += 24;
            if len > 4096 || len > bytes.len() - pos {
                return Err(Error::Invalid);
            }
            let path = std::str::from_utf8(&bytes[pos..pos + len])
                .map_err(|_| Error::Invalid)?
                .to_owned();
            pos += len;
            out.entries.push(Entry {
                path,
                kind,
                size,
                offset,
            });
        }
        if pos != bytes.len() {
            return Err(Error::Invalid);
        }
        out.validate()?;
        Ok(out)
    }
}

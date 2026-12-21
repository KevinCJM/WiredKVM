//! OS-independent WKCB binary bundle; the JSON manifest never contains image bytes.
use crate::wire::{hash, hex, le32, le64};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, path::PathBuf};
pub(crate) fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported or invalid clipboard data",
    )
}
pub(crate) const LIMIT: usize = 128 << 20;
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rep {
    pub kind: String,
    pub body: Vec<u8>,
    pub reference: Option<usize>,
}
impl Rep {
    pub fn new(kind: &str, body: Vec<u8>) -> Self {
        Self {
            kind: kind.into(),
            body,
            reference: None,
        }
    }
    pub fn file(i: usize) -> Self {
        Self {
            kind: "file-url".into(),
            body: vec![],
            reference: Some(i),
        }
    }
    pub(crate) fn validate(&self) -> bool {
        match self.kind.as_str() {
            "text" => {
                self.reference.is_none()
                    && self.body.len() <= 1 << 20
                    && std::str::from_utf8(&self.body).is_ok()
            }
            "html" | "rtf" => self.reference.is_none() && self.body.len() <= 1 << 20,
            "png" => {
                self.reference.is_none() && self.body.len() <= 64 << 20 && valid_png(&self.body)
            }
            "file-url" => self.body.is_empty() && self.reference.is_some_and(|i| i < 128),
            _ => false,
        }
    }
}
pub(crate) fn valid_png(b: &[u8]) -> bool {
    if b.len() < 33 || &b[..8] != b"\x89PNG\r\n\x1a\n" || &b[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(b[20..24].try_into().unwrap());
    w > 0 && h > 0 && w <= 8192 && h <= 8192 && w * h <= 16_777_216
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Content {
    pub items: Vec<Vec<Rep>>,
    pub files: Vec<PathBuf>,
}
impl Content {
    pub fn text(text: Vec<u8>) -> Self {
        Self {
            items: vec![vec![Rep::new("text", text)]],
            files: vec![],
        }
    }
    pub fn file_order(&self, roots: usize) -> io::Result<Vec<usize>> {
        let mut order = Vec::new();
        let mut seen = vec![false; roots];
        for rep in self.items.iter().flatten().filter(|r| r.kind == "file-url") {
            let index = rep.reference.ok_or_else(invalid)?;
            let visited = seen.get_mut(index).ok_or_else(invalid)?;
            if *visited {
                return Err(invalid());
            }
            *visited = true;
            order.push(index);
        }
        if order.len() != roots {
            return Err(invalid());
        }
        Ok(order)
    }
    pub fn pure_files(&self, roots: usize) -> bool {
        roots != 0 && self.items.len() == roots && self.items.iter().enumerate().all(|(i, reps)|
            matches!(reps.as_slice(), [r] if r.kind == "file-url" && r.reference == Some(i)))
    }
    pub fn plain(&self) -> Option<&[u8]> {
        match self.items.as_slice() {
            [item] => match item.as_slice() {
                [r] if r.kind == "text" => Some(&r.body),
                _ => None,
            },
            _ => None,
        }
    }
    fn validate(&self, receiving: bool) -> io::Result<()> {
        if self.items.is_empty() || self.items.len() > 128 {
            return Err(invalid());
        }
        for item in &self.items {
            if item.is_empty() || item.len() > 5 {
                return Err(invalid());
            }
            let mut seen = std::collections::HashSet::new();
            for r in item {
                // A peer may include an undecodable optional picture alongside usable
                // text. Its framing, reference, budget and digest still have to pass.
                let optional_image = receiving
                    && r.kind == "png"
                    && r.reference.is_none()
                    && r.body.len() <= 64 << 20;
                if !(r.validate() || optional_image) || !seen.insert(r.kind.as_str()) {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate(false)?;
        let mut offset = 0;
        let mut manifest = vec![];
        for item in &self.items {
            let mut reps = vec![];
            for r in item {
                let mut j = json!({"kind":r.kind,"offset":offset,"length":r.body.len(),"sha256":hex(&hash(&r.body))});
                if let Some(i) = r.reference {
                    j["fileReference"] = json!(i.to_string())
                }
                reps.push(j);
                offset += r.body.len();
                if offset > LIMIT {
                    return Err(invalid());
                }
            }
            manifest.push(json!({"representations":reps}));
        }
        let descriptor = serde_json::to_vec(&json!({"version":1,"items":manifest}))?;
        if descriptor.len() > 1 << 20 || 52 + descriptor.len() + offset > LIMIT {
            return Err(invalid());
        }
        let mut out = b"WKCB\x01\0\0\0".to_vec();
        out.extend((descriptor.len() as u32).to_le_bytes());
        out.extend((offset as u64).to_le_bytes());
        out.resize(52, 0);
        out.extend(descriptor);
        for r in self.items.iter().flatten() {
            out.extend(&r.body)
        }
        let mut h = Sha256::new();
        h.update(&out[..20]);
        h.update(&out[52..]);
        out[20..52].copy_from_slice(&h.finalize());
        Ok(out)
    }
    pub fn decode(b: &[u8]) -> io::Result<Self> {
        if !(52..=LIMIT).contains(&b.len()) || &b[..8] != b"WKCB\x01\0\0\0" {
            return Err(invalid());
        }
        let m = le32(&b[8..]) as usize;
        if m > 1 << 20 || 52 + m > b.len() || le64(&b[12..]) != (b.len() - 52 - m) as u64 {
            return Err(invalid());
        }
        let mut h = Sha256::new();
        h.update(&b[..20]);
        h.update(&b[52..]);
        if h.finalize()[..] != b[20..52] {
            return Err(invalid());
        }
        let j: Value = serde_json::from_slice(&b[52..52 + m])?;
        let items = j["items"].as_array().ok_or_else(invalid)?;
        if j["version"] != 1 || items.len() > 128 {
            return Err(invalid());
        }
        let mut off = 0;
        let body = &b[52 + m..];
        let mut result = Self::default();
        for item in items {
            let descriptors = item["representations"].as_array().ok_or_else(invalid)?;
            if descriptors.len() > 5 {
                return Err(invalid());
            }
            let mut reps = vec![];
            for d in descriptors {
                let len = usize::try_from(d["length"].as_u64().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                if d["offset"].as_u64() != Some(off as u64) || len > body.len() - off {
                    return Err(invalid());
                }
                let data = &body[off..off + len];
                off += len;
                if d["sha256"] != hex(&hash(data)) {
                    return Err(invalid());
                }
                let mut r = Rep::new(d["kind"].as_str().ok_or_else(invalid)?, data.into());
                if !d["fileReference"].is_null() {
                    r.reference = Some(
                        d["fileReference"]
                            .as_str()
                            .and_then(|v| v.parse().ok())
                            .ok_or_else(invalid)?,
                    )
                }
                reps.push(r)
            }
            result.items.push(reps)
        }
        if off != body.len() {
            return Err(invalid());
        }
        result.validate(true)?;
        Ok(result)
    }
}

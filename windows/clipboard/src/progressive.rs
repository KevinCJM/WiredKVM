//! Explorer reads a verified prefix through an independent file handle. A final
//! byte is withheld until the whole WKS5 digest passes; cancelled reads fail.
use crate::{
    files::{valid_name, Offer, Scratch},
    manifest::{Entry, Kind, Manifest},
    payload::invalid,
    wire::{hash, hex},
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};
pub(crate) struct Prefix {
    file: Mutex<File>,
    written: AtomicU64,
    verified: AtomicBool,
    cancelled: AtomicBool,
    _keep: Arc<Scratch>,
}
impl Prefix {
    pub fn new(scratch: Arc<Scratch>) -> io::Result<Arc<Self>> {
        let file = scratch.reader()?;
        Ok(Arc::new(Self {
            file: Mutex::new(file),
            written: AtomicU64::new(0),
            verified: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            _keep: scratch,
        }))
    }
    pub fn advance(&self, n: u64) {
        self.written.store(n, Ordering::Release)
    }
    pub fn finish(&self) {
        self.verified.store(true, Ordering::Release)
    }
    pub fn cancel(&self) {
        if !self.verified.load(Ordering::Acquire) {
            self.cancelled.store(true, Ordering::Release)
        }
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    fn read(&self, at: u64, out: &mut [u8], final_at: u64) -> io::Result<usize> {
        if self.cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let written = self.written.load(Ordering::Acquire);
        let end = if self.verified.load(Ordering::Acquire) {
            final_at
        } else {
            final_at.saturating_sub(1)
        };
        let n = (written.min(end).saturating_sub(at)).min(out.len() as u64) as usize;
        if n == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut f = self.file.lock().map_err(|_| invalid())?;
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut out[..n])?;
        Ok(n)
    }
}
#[derive(Clone)]
pub(crate) struct Selection {
    pub entries: Arc<[Entry]>,
    pub prefix: Arc<Prefix>,
    pub roots: usize,
}
impl Selection {
    pub fn from_offer(o: &Offer, prefix: Arc<Prefix>, manifest: &[u8]) -> io::Result<Self> {
        let (mut entries, roots) = if o.kind == "file" {
            (
                vec![Entry {
                    path: o.name.clone(),
                    size: o.size,
                    offset: 0,
                    kind: Kind::File,
                }],
                1,
            )
        } else {
            if o.manifest != Some(manifest.len())
                || o.digest.as_deref() != Some(&hex(&hash(manifest)))
            {
                return Err(invalid());
            }
            let m = Manifest::decode(manifest).map_err(|_| invalid())?;
            if m.payload_size.checked_add(manifest.len() as u64) != Some(o.size) {
                return Err(invalid());
            }
            (m.entries, m.roots as usize)
        };
        for e in &mut entries {
            if !e.path.split('/').all(valid_name) || e.path.encode_utf16().count() >= 260 {
                return Err(invalid());
            }
            e.offset += manifest.len() as u64
        }
        Ok(Self {
            entries: entries.into(),
            prefix,
            roots,
        })
    }
    pub fn read(&self, at: u64, out: &mut [u8]) -> io::Result<usize> {
        // Offsets are monotonic and directories/empty files may share an offset
        // with the next non-empty file; validated manifests preserve that ordering.
        let pos = self.entries.partition_point(|e| e.offset <= at);
        let e = self
            .entries
            .get(pos.checked_sub(1).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        if e.kind != Kind::File || at >= e.offset + e.size {
            return Err(invalid());
        }
        self.prefix.read(at, out, e.offset + e.size)
    }
}
#[cfg(windows)]
pub(crate) mod win {
    use super::*;
    use std::{ffi::c_void, ptr};
    #[repr(C)]
    struct Descriptor {
        name: *const u16,
        size: u64,
        directory: i32,
        offset: u64,
    }
    #[repr(C)]
    struct Source {
        ctx: *const c_void,
        read: extern "C" fn(*const c_void, u64, *mut u8, u32, *mut u32) -> i32,
        cancel: extern "C" fn(*const c_void),
        release: extern "C" fn(*const c_void),
    }
    extern "C" {
        fn wk_explorer_publish(
            revision: u32,
            rows: *const Descriptor,
            count: u32,
            src: Source,
            sequence: *mut u32,
        ) -> i32;
        fn wk_explorer_shutdown();
    }
    pub(crate) fn shutdown() {
        unsafe { wk_explorer_shutdown() }
    }
    extern "C" fn read(
        context: *const c_void,
        at: u64,
        dst: *mut u8,
        cap: u32,
        n: *mut u32,
    ) -> i32 {
        if n.is_null() || context.is_null() || dst.is_null() {
            return 0x80070057u32 as i32;
        }
        unsafe { *n = 0 }
        let data = unsafe { std::slice::from_raw_parts_mut(dst, (cap as usize).min(1 << 20)) };
        let selection = unsafe { &*context.cast::<Selection>() };
        match selection.read(at, data) {
            Ok(count) => {
                unsafe {
                    *n = count as u32;
                }
                0
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0x8000000au32 as i32,
            Err(_) => 0x80004004u32 as i32,
        }
    }
    extern "C" fn stop(ctx: *const c_void) {
        if !ctx.is_null() {
            unsafe { &*ctx.cast::<Selection>() }.prefix.cancel()
        }
    }
    extern "C" fn free(ctx: *const c_void) {
        if !ctx.is_null() {
            drop(unsafe { Box::from_raw(ctx as *mut Selection) })
        }
    }
    pub fn publish(revision: u64, s: &Selection) -> io::Result<u64> {
        let names: Vec<Vec<u16>> = s
            .entries
            .iter()
            .map(|e| {
                e.path
                    .replace('/', "\\")
                    .encode_utf16()
                    .chain([0])
                    .collect()
            })
            .collect();
        let rows: Vec<_> = s
            .entries
            .iter()
            .zip(&names)
            .map(|(e, name)| Descriptor {
                name: name.as_ptr(),
                size: e.size,
                directory: i32::from(e.kind == Kind::Directory),
                offset: e.offset,
            })
            .collect();
        let ctx = Box::into_raw(Box::new(s.clone())).cast::<c_void>();
        let mut seq = 0;
        let hr = unsafe {
            wk_explorer_publish(
                revision as u32,
                rows.as_ptr(),
                rows.len() as u32,
                Source {
                    ctx,
                    read,
                    cancel: stop,
                    release: free,
                },
                ptr::addr_of_mut!(seq),
            )
        };
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        Ok(seq as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn range_waits_for_hash_and_aborts_on_disconnect() {
        let scratch = Arc::new(Scratch::new("read-test").unwrap());
        let mut f = scratch.file().unwrap();
        let p = Prefix::new(scratch).unwrap();
        f.write_all(b"abc").unwrap();
        p.advance(3);
        let mut buf = [0; 3];
        assert_eq!(p.read(0, &mut buf, 3).unwrap(), 2);
        assert_eq!(
            p.read(2, &mut buf, 3).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        p.finish();
        assert_eq!(p.read(2, &mut buf, 3).unwrap(), 1);
        assert_eq!(buf[0], b'c');
        let s = Arc::new(Scratch::new("cancel-test").unwrap());
        let _file = s.file().unwrap();
        let p = Prefix::new(s).unwrap();
        p.cancel();
        assert_eq!(
            p.read(0, &mut buf, 1).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }
    #[test]
    fn nested_path_ranges_preserve_manifest_offsets() {
        let m = Manifest {
            roots: 1,
            payload_size: 3,
            entries: vec![
                Entry {
                    kind: Kind::Directory,
                    path: "a".into(),
                    size: 0,
                    offset: 0,
                },
                Entry {
                    kind: Kind::File,
                    path: "a/f".into(),
                    size: 3,
                    offset: 0,
                },
            ],
        };
        let bytes = m.encode().unwrap();
        let o = Offer {
            id: [1; 16],
            nonce: 7,
            generation: 4,
            size: bytes.len() as u64 + 3,
            kind: "collection".into(),
            name: "Selection".into(),
            manifest: Some(bytes.len()),
            digest: Some(hex(&hash(&bytes))),
        };
        let s = Arc::new(Scratch::new("range-test").unwrap());
        let mut f = s.file().unwrap();
        let prefix = Prefix::new(s).unwrap();
        f.write_all(&bytes).unwrap();
        f.write_all(b"off").unwrap();
        prefix.advance(o.size);
        prefix.finish();
        let sel = Selection::from_offer(&o, prefix, &bytes).unwrap();
        let mut b = [0; 3];
        assert_eq!(sel.read(bytes.len() as u64, &mut b).unwrap(), 3);
        assert_eq!(&b, b"off");
        assert!(sel.read(0, &mut b).is_err());
    }
}

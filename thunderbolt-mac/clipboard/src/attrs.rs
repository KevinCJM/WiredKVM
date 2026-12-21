//! Portable file metadata on macOS. Darwin's ordinary xattr syscall is atomic.
//! Resource forks use the named-fork descriptor and never need a whole-fork buffer.
use super::{invalid, CHUNK, MAX_META};
use crate::digest::Sha256;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::ptr;

const FORK: &str = "com.apple.ResourceFork";
// fsetxattr on Darwin accepts a single complete ordinary value. Bound that one
// allocation; resource forks have no such limit. All network frames use CHUNK.
const MAX_ATOMIC: u64 = 16 * 1024 * 1024;
#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Attribute {
    name: String,
    size: u64,
}
#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Stat {
    mode: u32,
    sec: i64,
    nsec: i64,
}
#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Metadata {
    stat: Stat,
    attrs: Vec<Attribute>,
}
fn checked(n: isize) -> io::Result<usize> {
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}
// Machine-specific provenance, TCC decisions and filesystem encodings must be
// supplied by the destination OS. Data forks are already transparently decoded.
fn portable(name: &str) -> io::Result<bool> {
    if matches!(
        name,
        "com.apple.provenance" | "com.apple.macl" | "com.apple.decmpfs" | "com.apple.rootless"
    ) {
        return Ok(false);
    }
    if name.is_empty() || name.len() > 127 || name.bytes().any(|b| b < 32 || b == 127 || b == b'/')
    {
        return Err(invalid("invalid xattr name"));
    }
    if matches!(
        name,
        FORK | "com.apple.FinderInfo"
            | "com.apple.quarantine"
            | "com.apple.TextEncoding"
            | "com.apple.lastuseddate#PS"
    ) || name.starts_with("com.apple.metadata:")
    {
        return Ok(true);
    }
    if name.starts_with("com.apple.")
        || name.starts_with("system.")
        || name.starts_with("security.")
        || name.starts_with("trusted.")
    {
        return Err(invalid("unsupported protected macOS attribute"));
    }
    Ok(true)
}
fn open_data(p: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
}
fn open_fork(path: &Path, base: &File, write: bool) -> io::Result<File> {
    let p = path.join("..namedfork/rsrc");
    let f = OpenOptions::new()
        .read(!write)
        .write(write)
        .create(write)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)?;
    let a = base.metadata()?;
    let b = f.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err(invalid("fork identity changed"));
    }
    Ok(f)
}
fn xsize(f: &File, name: &CString) -> io::Result<usize> {
    checked(unsafe { libc::fgetxattr(f.as_raw_fd(), name.as_ptr(), ptr::null_mut(), 0, 0, 0) })
}
fn get(f: &File, name: &CString, size: usize) -> io::Result<Vec<u8>> {
    let mut value = vec![0u8; size];
    let n = checked(unsafe {
        libc::fgetxattr(
            f.as_raw_fd(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
            0,
            0,
        )
    })?;
    if n != size {
        return Err(invalid("source attribute changed"));
    }
    Ok(value)
}
fn set(f: &File, name: &str, value: &[u8]) -> io::Result<()> {
    let name = CString::new(name)?;
    checked(unsafe {
        libc::fsetxattr(
            f.as_raw_fd(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    } as isize)?;
    Ok(())
}
// Access-control entries contain machine-local identities. Refuse files with
// explicit ACLs or immutable/append-only bits rather than silently weakening them.
fn check_access_rules(f: &File, m: &fs::Metadata) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::macos::fs::MetadataExt as DarwinMetadata;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, ty: libc::c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> libc::c_int;
    }
    let flags = DarwinMetadata::st_flags(m);
    if flags & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND) != 0 {
        return Err(invalid("unsupported immutable or append-only selection"));
    }
    let acl = unsafe { acl_get_fd_np(f.as_raw_fd(), 0x100) }; // ACL_TYPE_EXTENDED from sys/acl.h
    if !acl.is_null() {
        unsafe { acl_free(acl) };
        return Err(invalid("file with extended ACL requires a native backup"));
    }
    let err = io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(libc::ENOENT | libc::ENOATTR | libc::ENOTSUP)
    ) {
        Ok(())
    } else {
        Err(err)
    }
}
impl Metadata {
    pub(super) fn finder_mtime(&self) -> Option<i64> {
        (self.attrs.is_empty() && self.stat.mode & 0o111 == 0).then_some(self.stat.sec)
    }
    pub(super) fn capture(path: &Path, m: &fs::Metadata) -> io::Result<Self> {
        let file = open_data(path)?;
        let opened = file.metadata()?;
        if (opened.dev(), opened.ino()) != (m.dev(), m.ino()) {
            return Err(invalid("source replaced"));
        }
        check_access_rules(&file, m)?;
        let fd = file.as_raw_fd();
        let count = checked(unsafe { libc::flistxattr(fd, ptr::null_mut(), 0, 0) })?;
        if count > MAX_META {
            return Err(invalid("too many file attributes"));
        }
        let mut raw = vec![0u8; count];
        if count != 0 {
            let n = checked(unsafe { libc::flistxattr(fd, raw.as_mut_ptr().cast(), count, 0) })?;
            if n != count {
                return Err(invalid("source attributes changed"));
            }
        }
        let mut attrs = Vec::new();
        for n in raw.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let name = std::str::from_utf8(n).map_err(|_| invalid("non-UTF8 attribute name"))?;
            if !portable(name)? {
                continue;
            }
            let size = if name == FORK {
                open_fork(path, &file, false)?.metadata()?.len()
            } else {
                xsize(&file, &CString::new(name)?)? as u64
            };
            attrs.push(Attribute {
                name: name.to_owned(),
                size,
            });
        }
        // A nonempty named fork must travel even when the filesystem omitted
        // its synthetic xattr from the listing. Probe it directly by file ID.
        if m.is_file() && !attrs.iter().any(|a| a.name == FORK) {
            match open_fork(path, &file, false) {
                Ok(fork) => {
                    let size = fork.metadata()?.len();
                    if size > 0 {
                        attrs.push(Attribute {
                            name: FORK.into(),
                            size,
                        });
                    }
                }
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::ENOATTR | libc::ENOENT | libc::ENOTSUP | libc::ENOTDIR)
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        let meta = Self {
            stat: Stat {
                mode: m.mode() & 0o777,
                sec: m.mtime(),
                nsec: m.mtime_nsec(),
            },
            attrs,
        };
        meta.validate(m.is_dir())?;
        Ok(meta)
    }
    pub(super) fn bytes(&self) -> io::Result<u64> {
        self.attrs.iter().try_fold(0u64, |n, a| {
            n.checked_add(a.size)
                .ok_or_else(|| invalid("attribute size overflow"))
        })
    }
    pub(super) fn validate(&self, dir: bool) -> io::Result<()> {
        if self.stat.mode > 0o777
            || !(0..1_000_000_000).contains(&self.stat.nsec)
            || self.attrs.len() > 128
        {
            return Err(invalid("invalid file metadata"));
        }
        let mut seen = HashSet::new();
        for a in &self.attrs {
            if !portable(&a.name)?
                || !seen.insert(&a.name)
                || (a.name == FORK && dir)
                || (a.name != FORK && a.size > MAX_ATOMIC)
            {
                return Err(invalid("unsupported file attribute"));
            }
        }
        self.bytes()?;
        Ok(())
    }
    pub(super) fn send(
        &self,
        path: &Path,
        base: &File,
        emit: &mut impl FnMut(u8, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        for a in &self.attrs {
            let mut hash = Sha256::new();
            if a.name == FORK {
                let mut file = open_fork(path, base, false)?;
                let mut left = a.size;
                let mut buf = vec![0; CHUNK];
                while left != 0 {
                    let n = left.min(CHUNK as u64) as usize;
                    file.read_exact(&mut buf[..n])?;
                    hash.update(&buf[..n]);
                    emit(6, &buf[..n])?;
                    left -= n as u64;
                }
                if file.metadata()?.len() != a.size {
                    return Err(invalid("fork changed"));
                }
            } else {
                let data = get(base, &CString::new(a.name.as_str())?, a.size as usize)?;
                for chunk in data.chunks(CHUNK) {
                    hash.update(chunk);
                    emit(6, chunk)?;
                }
            }
            emit(7, &hash.finalize())?;
        }
        Ok(())
    }
}
impl Stat {
    pub(super) fn restore(self, path: &Path, dir: bool) -> io::Result<()> {
        let f = open_data(path)?;
        // Keep Finder and the stage janitor able to read/traverse/remove owned
        // private stages. Group/other bits follow the source; set-id never travels.
        let mode = self.mode | if dir { 0o700 } else { 0o400 };
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        let times = [
            libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            },
            libc::timespec {
                tv_sec: self.sec,
                tv_nsec: self.nsec,
            },
        ];
        checked(unsafe { libc::futimens(f.as_raw_fd(), times.as_ptr()) } as isize)?;
        Ok(())
    }
}
enum Body {
    Fork(File),
    Atomic(Vec<u8>),
}
struct WriteAttr {
    body: Body,
    hash: Sha256,
    left: u64,
}
pub(super) struct Pending {
    path: PathBuf,
    stat: Stat,
    dir: bool,
    base: File,
    attrs: VecDeque<Attribute>,
    active: Option<WriteAttr>,
}
impl Pending {
    pub(super) fn new(path: PathBuf, dir: bool, meta: Metadata) -> io::Result<Self> {
        let base = open_data(&path)?;
        Ok(Self {
            path,
            stat: meta.stat,
            dir,
            base,
            attrs: meta.attrs.into(),
            active: None,
        })
    }
    fn active(&mut self) -> io::Result<&mut WriteAttr> {
        if self.active.is_none() {
            let a = self
                .attrs
                .front()
                .ok_or_else(|| invalid("unexpected attribute data"))?;
            let body = if a.name == FORK {
                Body::Fork(open_fork(&self.path, &self.base, true)?)
            } else {
                Body::Atomic(Vec::new())
            };
            self.active = Some(WriteAttr {
                body,
                hash: Sha256::new(),
                left: a.size,
            });
        }
        Ok(self.active.as_mut().unwrap())
    }
    pub(super) fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        let a = self.active()?;
        if chunk.is_empty() || chunk.len() > CHUNK || chunk.len() as u64 > a.left {
            return Err(invalid("invalid attribute segment"));
        }
        match &mut a.body {
            Body::Fork(f) => f.write_all(chunk)?,
            Body::Atomic(b) => b.extend_from_slice(chunk),
        }
        a.hash.update(chunk);
        a.left -= chunk.len() as u64;
        Ok(())
    }
    pub(super) fn end(&mut self, digest: &[u8]) -> io::Result<()> {
        self.active()?;
        let a = self.active.take().unwrap();
        if a.left != 0 || a.hash.finalize().as_slice() != digest {
            return Err(invalid("attribute checksum mismatch"));
        }
        let desc = self.attrs.pop_front().unwrap();
        if let Body::Atomic(bytes) = a.body {
            set(&self.base, &desc.name, &bytes)?
        }
        Ok(())
    }
    pub(super) fn finish(self, dirs: &mut Vec<(PathBuf, Stat)>) -> io::Result<()> {
        if self.active.is_some() || !self.attrs.is_empty() {
            return Err(invalid("missing file metadata"));
        }
        if self.dir {
            dirs.push((self.path, self.stat));
            Ok(())
        } else {
            self.stat.restore(&self.path, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{private_dir, send, Receive};
    use serde_json::json;
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn temp() -> Temp {
        let p = std::env::temp_dir().join(format!("tb-attrs-{:016x}", crate::unique().unwrap()));
        private_dir(&p).unwrap();
        Temp(p)
    }
    fn xattr(f: &File, n: &str) -> Vec<u8> {
        let name = CString::new(n).unwrap();
        get(f, &name, xsize(f, &name).unwrap()).unwrap()
    }
    #[test]
    fn resource_fork_quarantine_finderinfo_user_attributes_and_times_round_trip() {
        let tmp = temp();
        let folder = tmp.0.join("folder");
        private_dir(&folder).unwrap();
        let src = folder.join("doc");
        fs::write(&src, b"payload").unwrap();
        let source = File::open(&src).unwrap();
        let mut finder = [0u8; 32];
        finder[0..8].copy_from_slice(b"TEXTttxt");
        set(&source, "com.apple.FinderInfo", &finder).unwrap();
        set(&source, "com.apple.quarantine", b"0081;60000000;Test;").unwrap();
        set(&source, "org.example.test", b"custom value").unwrap();
        let root = File::open(&folder).unwrap();
        set(&root, "org.example.directory", b"folder tag").unwrap();
        let data: Vec<u8> = (0..(CHUNK * 7 + 9)).map(|v| (v % 251) as u8).collect();
        open_fork(&src, &source, true)
            .unwrap()
            .write_all(&data)
            .unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o551)).unwrap();
        let (sec, nsec) = (1_700_000_000, 123_456_789);
        Stat {
            mode: 0o551,
            sec,
            nsec,
        }
        .restore(&src, false)
        .unwrap();
        Stat {
            mode: 0o751,
            sec: sec - 7,
            nsec,
        }
        .restore(&folder, true)
        .unwrap();
        fs::write(
            tmp.0.join("export.json"),
            json!({"items":[{"file":folder,"types":[]}]}).to_string(),
        )
        .unwrap();
        let stage = tmp.0.join("in");
        private_dir(&stage).unwrap();
        let mut destination = Receive::new(stage.clone());
        let mut attr_frames = 0;
        let mut finished = false;
        send(
            45,
            &tmp.0,
            || Ok(()),
            || Ok(()),
            None,
            |f| {
                assert!(f.len() <= CHUNK + 9);
                if f[8] == 6 {
                    attr_frames += 1;
                }
                finished = destination.handle(f[8], &f[9..]).unwrap();
                true
            },
        )
        .unwrap();
        assert!(finished, "metadata transfer did not complete");
        assert!(attr_frames >= 8, "received {attr_frames} attribute frames");
        let dst = stage.join("0/folder/doc");
        let restored = File::open(&dst).unwrap();
        let mut check = Vec::new();
        open_fork(&dst, &restored, false)
            .unwrap()
            .read_to_end(&mut check)
            .unwrap();
        assert_eq!(data, check);
        assert_eq!(fs::read(&dst).unwrap(), b"payload");
        for name in [
            "com.apple.FinderInfo",
            "com.apple.quarantine",
            "org.example.test",
        ] {
            assert_eq!(xattr(&source, name), xattr(&restored, name))
        }
        let d = File::open(dst.parent().unwrap()).unwrap();
        assert_eq!(xattr(&d, "org.example.directory"), b"folder tag");
        assert_eq!(d.metadata().unwrap().mtime(), sec - 7);
        let m = restored.metadata().unwrap();
        assert_eq!(m.mode() & 0o777, 0o551);
        assert_eq!((m.mtime(), m.mtime_nsec()), (sec, nsec));
    }
    #[test]
    fn metadata_refuses_privileged_names_modes_oversize_and_truncated_attribute() {
        let tmp = temp();
        let p = tmp.0.join("file");
        fs::write(&p, []).unwrap();
        let spec = |name: &str, size: u64, mode: u32| Metadata {
            stat: Stat {
                mode,
                sec: 0,
                nsec: 0,
            },
            attrs: vec![Attribute {
                name: name.into(),
                size,
            }],
        };
        for name in [
            "com.apple.macl",
            "com.apple.provenance",
            "com.apple.system.Security",
            "security.capability",
        ] {
            assert!(spec(name, 8, 0o600).validate(false).is_err())
        }
        assert!(spec(FORK, 0, 0o4755).validate(false).is_err());
        assert!(spec("org.test.large", MAX_ATOMIC + 1, 0o600)
            .validate(false)
            .is_err());
        assert!(spec(FORK, 1u64 << 34, 0o600).validate(false).is_ok());
        let mut pending = Pending::new(p, false, spec("org.test.short", 8, 0o600)).unwrap();
        pending.write(b"x").unwrap();
        assert!(pending.end(&[0; 32]).is_err());
        assert!(pending.finish(&mut vec![]).is_err());
    }
}

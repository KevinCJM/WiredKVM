//! File collections are streamed from stable handles. Inbound data stays in a
//! private staging directory until the manifest, all sizes and final digest pass.
#[cfg(windows)]
mod logon_staging;
use crate::{
    manifest::{Entry, Kind, Manifest, MAX_DEPTH, MAX_ENTRIES, MAX_MANIFEST, MAX_ROOTS, MAX_TOTAL},
    payload::invalid,
    wire::{hash, hex},
};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::SystemTime,
};
pub(crate) fn valid_name(s: &str) -> bool {
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.ends_with([' ', '.'])
        && !s.contains(|c: char| c < ' ' || "<>:\"/\\|?*".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|n| {
                n.len() == 1 && "123456789".contains(n) || matches!(n, "¹" | "²" | "³")
            })
        })
}
pub(crate) struct Scratch {
    dir: PathBuf,
    #[cfg(windows)]
    published: AtomicBool,
}
impl Scratch {
    #[cfg(windows)]
    pub fn preserve_paths(&self) {
        self.published.store(true, Ordering::Release);
    }
    pub fn reader(&self) -> io::Result<File> {
        File::open(self.dir.join("incoming"))
    }
    #[cfg(test)]
    pub fn directory(&self) -> &Path {
        &self.dir
    }
    pub fn new(id: &str) -> io::Result<Self> {
        #[cfg(windows)]
        let root = logon_staging::root()?;
        #[cfg(not(windows))]
        let root = std::env::temp_dir();
        for n in 0..32 {
            let p = root.join(format!("WiredKVM-{}-{id}-{n}", std::process::id()));
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let mut builder = builder;
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&p) {
                Ok(()) => {
                    return Ok(Self {
                        dir: p,
                        #[cfg(windows)]
                        published: AtomicBool::new(false),
                    })
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(invalid())
    }
    pub fn file(&self) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.dir.join("incoming"))
    }
    pub fn extract(
        &self,
        mut f: File,
        o: &Offer,
        stopped: &AtomicBool,
    ) -> io::Result<Vec<PathBuf>> {
        let check = || {
            if stopped.load(Ordering::Acquire) {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "file paste cancelled",
                ))
            } else {
                Ok(())
            }
        };
        check()?;
        f.seek(SeekFrom::Start(0))?;
        let dir = self.dir.join("files");
        fs::create_dir(&dir)?;
        if o.kind == "file" {
            let p = dir.join(&o.name);
            if f.metadata()?.len() != o.size {
                return Err(invalid());
            }
            drop(f);
            fs::rename(self.dir.join("incoming"), &p)?;
            return Ok(vec![p]);
        }
        let len = o.manifest.ok_or_else(invalid)?;
        let mut bytes = vec![0; len];
        f.read_exact(&mut bytes)?;
        if hex(&hash(&bytes)) != o.digest.as_deref().unwrap_or("") {
            return Err(invalid());
        }
        let m = Manifest::decode(&bytes).map_err(|_| invalid())?;
        if m.payload_size + len as u64 != o.size {
            return Err(invalid());
        }
        if m.entries.iter().any(|e| !e.path.split('/').all(valid_name)) {
            return Err(invalid());
        }
        // The collection and expanded paths briefly coexist. Check the payload
        // reservation after verification and before creating the second copy.
        #[cfg(windows)]
        if available_storage()? < m.payload_size.saturating_add(256 << 20) {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "insufficient clipboard staging space",
            ));
        }
        let mut roots = vec![];
        let mut buffer = vec![0u8; 128 << 10];
        for e in m.entries {
            check()?;
            let dest = dir.join(&e.path);
            if !e.path.contains('/') {
                roots.push(dest.clone())
            }
            if e.kind == Kind::Directory {
                fs::create_dir(dest)?
            } else {
                let mut out = File::create_new(dest)?;
                let mut remaining = e.size;
                while remaining > 0 {
                    check()?;
                    let count = remaining.min(buffer.len() as u64) as usize;
                    f.read_exact(&mut buffer[..count])?;
                    io::Write::write_all(&mut out, &buffer[..count])?;
                    remaining -= count as u64;
                }
            }
        }
        drop(f);
        fs::remove_file(self.dir.join("incoming"))?;
        Ok(roots)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.published.load(Ordering::Acquire) {
            return;
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}
/// Materialize a fully verified collection away from the clipboard/USB pump.
pub(crate) struct FileJob {
    stopped: Arc<AtomicBool>,
    result: mpsc::Receiver<io::Result<(Arc<Scratch>, Vec<PathBuf>)>>,
}
impl FileJob {
    pub fn start(d: crate::stream::Delivered) -> io::Result<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let (sender, result) = mpsc::channel();
        std::thread::Builder::new()
            .name("WiredKVM verified files".into())
            .spawn(move || {
                let paths = d.scratch.extract(d.file, &d.offer, &stop);
                let _ = sender.send(paths.map(|paths| (d.scratch, paths)));
            })?;
        Ok(Self { stopped, result })
    }
    pub fn poll(&self) -> io::Result<Option<(Arc<Scratch>, Vec<PathBuf>)>> {
        match self.result.try_recv() {
            Ok(result) => result.map(Some),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(invalid()),
        }
    }
}
impl Drop for FileJob {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}
pub(crate) struct Offer {
    pub id: [u8; 16],
    pub nonce: u64,
    pub generation: u64,
    pub size: u64,
    pub kind: String,
    pub name: String,
    pub manifest: Option<usize>,
    pub digest: Option<String>,
}
impl Offer {
    pub fn parse(j: &serde_json::Value, nonce: u64) -> Option<Self> {
        let id = parse_uuid(j["id"].as_str()?)?;
        let name = j["name"].as_str()?;
        let kind = j["kind"].as_str()?;
        let size = j["size"].as_u64()?;
        let generation = j["generation"].as_u64()?;
        let manifest = j["manifestBytes"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok());
        let digest = j["manifestSHA256"].as_str().map(str::to_owned);
        if nonce == 0
            || j["nonce"].as_str()?.parse::<u64>().ok() != Some(nonce)
            || generation == 0
            || !valid_name(name)
            || size > MAX_TOTAL
            || !matches!(kind, "file" | "collection" | "clipboard-bundle" | "png")
        {
            return None;
        }
        if kind == "collection"
            && (!manifest.is_some_and(|n| (32..=MAX_MANIFEST).contains(&n) && n as u64 <= size)
                || !digest
                    .as_ref()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|v| v.is_ascii_hexdigit())))
        {
            return None;
        }
        if kind == "clipboard-bundle" && size > 128 << 20 || kind == "png" && size > 64 << 20 {
            return None;
        }
        Some(Self {
            id,
            nonce,
            generation,
            size,
            kind: kind.into(),
            name: name.into(),
            manifest,
            digest,
        })
    }
    pub fn json(&self) -> Vec<u8> {
        let mut v = serde_json::json!({"id":uuid(self.id),"name":self.name,"nonce":self.nonce.to_string(),"size":self.size,"kind":self.kind,"generation":self.generation});
        if let Some(n) = self.manifest {
            v["manifestBytes"] = n.into();
            v["manifestSHA256"] = self.digest.clone().into();
            v["clipboardBundle"] = true.into()
        }
        v.to_string().into_bytes()
    }
}
pub(crate) fn uuid(id: [u8; 16]) -> String {
    let s = hex(&id);
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    )
}
pub(crate) fn parse_uuid(s: &str) -> Option<[u8; 16]> {
    let mut out = [0; 16];
    let compact = s.replace('-', "");
    if compact.len() != 32 || !compact.is_ascii() {
        return None;
    }
    for (i, v) in out.iter_mut().enumerate() {
        *v = u8::from_str_radix(&compact[i * 2..i * 2 + 2], 16).ok()?
    }
    if uuid(out) != s {
        return None;
    }
    Some(out)
}
pub(crate) struct Source {
    pub data: Box<dyn Read + Send>,
    pub size: u64,
    pub manifest: Option<(usize, String)>,
}
impl Source {
    pub fn bytes(b: Vec<u8>) -> Self {
        Self {
            size: b.len() as u64,
            data: Box::new(Cursor::new(b)),
            manifest: None,
        }
    }
    pub fn tree(paths: &[PathBuf], cancel: &std::sync::atomic::AtomicBool) -> io::Result<Self> {
        if paths.is_empty() || paths.len() > MAX_ROOTS {
            return Err(invalid());
        }
        let mut plan = TreePlan {
            entries: vec![],
            files: VecDeque::new(),
            total: 0,
        };
        for p in paths {
            let name = p.file_name().and_then(|s| s.to_str()).ok_or_else(invalid)?;
            plan.visit(p, name.to_owned(), 1, cancel)?
        }
        let bytes = Manifest {
            entries: plan.entries,
            roots: paths.len() as u32,
            payload_size: plan.total,
        }
        .encode()
        .map_err(|_| invalid())?;
        let manifest = Some((bytes.len(), hex(&hash(&bytes))));
        let size = plan.total + bytes.len() as u64;
        Ok(Self {
            data: Box::new(Cursor::new(bytes).chain(FileReaders {
                files: plan.files,
                active: None,
            })),
            size,
            manifest,
        })
    }
}
struct TreePlan {
    entries: Vec<Entry>,
    files: VecDeque<(File, u64, SystemTime)>,
    total: u64,
}
impl TreePlan {
    fn visit(
        &mut self,
        path: &Path,
        name: String,
        depth: usize,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> io::Result<()> {
        if cancel.load(std::sync::atomic::Ordering::Acquire)
            || self.entries.len() >= MAX_ENTRIES
            || depth > MAX_DEPTH
            || !name.rsplit('/').next().is_some_and(valid_name)
        {
            return Err(invalid());
        }
        let md = fs::symlink_metadata(path)?;
        if reparse(&md) {
            return Err(invalid());
        }
        let dir = md.is_dir();
        if !dir && !md.is_file() {
            return Err(invalid());
        }
        let size = if dir { 0 } else { md.len() };
        self.entries.push(Entry {
            path: name.clone(),
            kind: if dir { Kind::Directory } else { Kind::File },
            size,
            offset: self.total,
        });
        self.total = self
            .total
            .checked_add(size)
            .filter(|&v| v <= MAX_TOTAL)
            .ok_or_else(invalid)?;
        if dir {
            #[cfg(windows)]
            let _guard = {
                use std::os::windows::fs::OpenOptionsExt;
                let f = OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .custom_flags(0x02200000)
                    .open(path)?;
                let meta = f.metadata()?;
                if !meta.is_dir() || reparse(&meta) {
                    return Err(invalid());
                }
                f
            };
            let mut children = vec![];
            for x in fs::read_dir(path)? {
                if cancel.load(std::sync::atomic::Ordering::Acquire)
                    || children.len() + self.entries.len() >= MAX_ENTRIES
                {
                    return Err(invalid());
                }
                children.push(x?)
            }
            children.sort_by_key(|e| e.file_name());
            for e in children {
                let n = e.file_name().into_string().map_err(|_| invalid())?;
                self.visit(&e.path(), format!("{name}/{n}"), depth + 1, cancel)?
            }
        } else {
            let mut opts = OpenOptions::new();
            opts.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                opts.share_mode(1).custom_flags(0x00200000);
            }
            let opened = opts.open(path)?;
            let pinned = opened.metadata()?;
            if reparse(&pinned)
                || !pinned.is_file()
                || pinned.len() != size
                || pinned.modified()? != md.modified()?
            {
                return Err(invalid());
            }
            self.files.push_back((opened, size, pinned.modified()?))
        }
        Ok(())
    }
}
fn reparse(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}
struct FileReaders {
    files: VecDeque<(File, u64, SystemTime)>,
    active: Option<(BufReader<File>, u64, SystemTime, u64)>,
}
impl Read for FileReaders {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some((r, left, changed, total)) = &mut self.active {
                if *left > 0 {
                    let max = buf.len().min(*left as usize);
                    let n = r.read(&mut buf[..max])?;
                    if n == 0 {
                        return Err(invalid());
                    }
                    *left -= n as u64;
                    return Ok(n);
                }
                let md = r.get_ref().metadata()?;
                if md.len() != *total || md.modified()? != *changed {
                    return Err(invalid());
                }
                self.active = None
            }
            match self.files.pop_front() {
                Some((file, n, t)) => self.active = Some((BufReader::new(file), n, t, n)),
                None => return Ok(0),
            }
        }
    }
}

#[cfg(windows)]
pub(crate) fn available_storage() -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            p: *const u16,
            avail: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let path: Vec<_> = std::env::temp_dir()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut n = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut n,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(n)
    }
}

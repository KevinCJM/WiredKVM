use super::*;
use serde_json::{json, Value};
use std::fs::{File, Permissions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::{atomic::AtomicUsize, Weak};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("tbclip-test-{:016x}", unique().unwrap()));
        stream::private_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn wait(pred: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(5);
    while !pred() {
        assert!(Instant::now() < limit, "timed out");
        thread::sleep(Duration::from_millis(5));
    }
}
fn fixture(root: &Path, name: &str) -> PathBuf {
    let p = root.join(name);
    stream::private_dir(&p).unwrap();
    let helper = p.join("pb");
    fs::write(&helper, include_bytes!("../tests/mock_pasteboard.py")).unwrap();
    fs::set_permissions(&helper, Permissions::from_mode(0o700)).unwrap();
    board(&p, 1, "window");
    helper
}
fn board(p: &Path, rev: i64, target: &str) {
    let tmp = p.join("test-tmp");
    fs::write(
        &tmp,
        json!({"revision":rev,"owned":false,"usable":true,"target":target}).to_string(),
    )
    .unwrap();
    fs::rename(tmp, p.join("info.json")).unwrap();
}
const PIXEL_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 104, 16, 248, 255, 31, 0, 5,
    50, 2, 143, 127, 43, 16, 60, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];
fn rich(p: &Path, txt: &str) {
    let r = p.join("0");
    fs::create_dir_all(&r).unwrap();
    fs::write(r.join("r0"), txt).unwrap();
    fs::write(r.join("r2"), PIXEL_PNG).unwrap();
    fs::write(r.join("r1"), format!("<b>{txt}</b>")).unwrap();
    fs::write(
        p.join("source.json"),
        json!({"items":[{"types":["public.utf8-plain-text","public.html","public.png"]}]})
            .to_string(),
    )
    .unwrap();
}
fn file_selection(p: &Path, src: &Path) {
    fs::write(
        p.join("source.json"),
        json!({"items":[{"file":src,"types":[]}]}).to_string(),
    )
    .unwrap();
}
type Endpoint = Arc<Mutex<Option<Weak<Clipboard>>>>;
struct Signals {
    route: Arc<AtomicBool>,
    replays: Receiver<u64>,
    bytes: Arc<AtomicUsize>,
    chunks: Arc<AtomicUsize>,
}
fn endpoint(
    helper: PathBuf,
    other: &Endpoint,
    delay: Arc<AtomicBool>,
) -> (Arc<Clipboard>, Signals) {
    let (tx, rx) = mpsc::channel();
    let route = Arc::new(AtomicBool::new(false));
    let rr = route.clone();
    let cc = other.clone();
    let bb = other.clone();
    let bytes = Arc::new(AtomicUsize::new(0));
    let count = bytes.clone();
    let chunks = Arc::new(AtomicUsize::new(0));
    let record_count = chunks.clone();
    let spool = helper.parent().unwrap().join("spool");
    let handle = Clipboard::start(
        helper,
        spool,
        move |c| {
            if let Some(o) = cc.lock().unwrap().as_ref().and_then(Weak::upgrade) {
                o.peer(c)
            }
        },
        move |b| {
            if delay.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(2));
            }
            assert!(b.len() <= stream::CHUNK + 41);
            if b[8] == 3 {
                record_count.fetch_add(1, Ordering::Relaxed);
            }
            count.fetch_add(b.len(), Ordering::Relaxed);
            let dest = bb.lock().unwrap().as_ref().and_then(Weak::upgrade);
            if let Some(o) = dest {
                o.bulk(b);
                true
            } else {
                false
            }
        },
        move |token| {
            let _ = tx.send(token);
        },
        move |remote| rr.store(remote, Ordering::Release),
    )
    .unwrap();
    (
        Arc::new(handle),
        Signals {
            route,
            replays: rx,
            bytes,
            chunks,
        },
    )
}
#[test]
fn roles_exercise_priority_cancel_reconnect_and_replay() {
    let tmp = Temp::new();
    let a = tmp.0.join("a");
    let b = tmp.0.join("b");
    let delay = Arc::new(AtomicBool::new(false));
    let (one, two): (Endpoint, Endpoint) = (Default::default(), Default::default());
    let (aa, sa) = endpoint(fixture(&tmp.0, "a"), &two, delay.clone());
    let (bb, sb) = endpoint(fixture(&tmp.0, "b"), &one, delay.clone());
    *one.lock().unwrap() = Some(Arc::downgrade(&aa));
    *two.lock().unwrap() = Some(Arc::downgrade(&bb));
    aa.online();
    bb.online();
    rich(&a, "A");
    aa.select(false);
    wait(|| sb.route.load(Ordering::Acquire));
    assert_eq!(
        sa.bytes.load(Ordering::Relaxed),
        0,
        "metadata should not fetch bytes"
    );
    bb.paste(11);
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(6)).unwrap(), 11);
    let get = |p: &Path| -> Value {
        serde_json::from_slice(&fs::read(p.join("received.json")).unwrap()).unwrap()
    };
    assert_eq!(get(&b)["rich"]["public.html"], "3c623e413c2f623e");
    assert_eq!(
        get(&b)["rich"]["public.png"],
        PIXEL_PNG
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert!(!sa.route.load(Ordering::Acquire));
    assert!(!sb.route.load(Ordering::Acquire));
    aa.select_at(true, Some(1));
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(12);
    assert!(
        sb.replays.recv_timeout(Duration::from_millis(500)).is_err(),
        "unchanged cut replayed stale content"
    );
    aa.select_at(true, Some(1));
    rich(&a, "cut");
    board(&a, 2, "window");
    thread::sleep(Duration::from_millis(220));
    bb.paste(120);
    assert_eq!(
        sb.replays.recv_timeout(Duration::from_secs(4)).unwrap(),
        120
    );
    assert_eq!(get(&b)["rich"]["public.utf8-plain-text"], "637574");
    // Rich clipboard change without a key event models menu Copy on the opposite Mac.
    rich(&b, "B");
    board(&b, 4, "window");
    wait(|| sa.route.load(Ordering::Acquire));
    aa.paste(13);
    assert_eq!(sa.replays.recv_timeout(Duration::from_secs(5)).unwrap(), 13);
    assert_eq!(get(&a)["rich"]["public.utf8-plain-text"], "42");
    bb.select_at(true, Some(4));
    rich(&b, "reverse cut");
    board(&b, 5, "window");
    wait(|| sa.route.load(Ordering::Acquire));
    aa.paste(131);
    assert_eq!(
        sa.replays.recv_timeout(Duration::from_secs(4)).unwrap(),
        131
    );
    assert_eq!(
        get(&a)["rich"]["public.utf8-plain-text"],
        "7265766572736520637574"
    );
    // A previous asynchronous file paste must never replay after a higher priority copy.
    let big = tmp.0.join("large.bin");
    File::create(&big)
        .unwrap()
        .set_len(128 * 1024 * 1024)
        .unwrap();
    file_selection(&a, &big);
    delay.store(true, Ordering::Relaxed);
    board(&a, 9, "window");
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(14);
    wait(|| sa.bytes.load(Ordering::Relaxed) > 512 * 1024);
    let now = Instant::now();
    bb.cancel();
    rich(&a, "new");
    board(&a, 10, "window");
    aa.select(false);
    thread::sleep(Duration::from_millis(220));
    bb.paste(15);
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(4)).unwrap(), 15);
    assert!(now.elapsed() < Duration::from_secs(3));
    assert!(sa.bytes.load(Ordering::Relaxed) < 32 * 1024 * 1024);
    assert_eq!(get(&b)["rich"]["public.utf8-plain-text"], "6e6577");
    aa.disconnect();
    bb.disconnect();
    aa.online();
    bb.online();
    thread::sleep(Duration::from_millis(180));
    assert!(!sb.route.load(Ordering::Acquire));
    let cached_bytes = sa.bytes.load(Ordering::Relaxed);
    bb.paste(16);
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(4)).unwrap(), 16);
    assert_eq!(sa.bytes.load(Ordering::Relaxed), cached_bytes);
    // Actual local URLs, including empty directories and same basenames on separate roots.
    let folder = tmp.0.join("tree");
    fs::create_dir_all(folder.join("empty")).unwrap();
    fs::write(folder.join("data"), b"file").unwrap();
    let same_name = tmp.0.join("other/tree");
    fs::create_dir_all(same_name.parent().unwrap()).unwrap();
    fs::write(&same_name, b"different root").unwrap();
    fs::write(
        a.join("source.json"),
        json!({"items":[{"file":folder,"types":[]},{"file":same_name,"types":[]}]}).to_string(),
    )
    .unwrap();
    board(&a, 11, "window");
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(17);
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(4)).unwrap(), 17);
    let result = get(&b);
    let root = PathBuf::from(result["files"][0].as_str().unwrap());
    assert_eq!(
        fs::read(result["files"][1].as_str().unwrap()).unwrap(),
        b"different root"
    );
    assert!(root.join("empty").is_dir());
    assert_eq!(fs::read(root.join("data")).unwrap(), b"file");
    // The receiver can cancel even after all bytes arrived, before the native commit.
    let _ = fs::remove_file(b.join("ready"));
    fs::write(b.join("hold"), []).unwrap();
    aa.select_at(false, Some(11));
    rich(&a, "pending");
    board(&a, 12, "window");
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(18);
    wait(|| b.join("ready").exists());
    bb.cancel_paste(18);
    fs::remove_file(b.join("hold")).unwrap();
    assert!(sb.replays.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(get(&b)["files"], result["files"]);
    // Immediate remote paste waits for the copy revision instead of exporting the old content.
    aa.select_at(false, Some(12));
    thread::sleep(Duration::from_millis(30));
    bb.paste(19);
    thread::sleep(Duration::from_millis(35));
    rich(&a, "fast");
    board(&a, 13, "window");
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(4)).unwrap(), 19);
    assert_eq!(get(&b)["rich"]["public.utf8-plain-text"], "66617374");
    drop(aa);
    drop(bb);
    thread::sleep(Duration::from_millis(120));
}
#[test]
fn stream_validation_rejects_unsafe_incomplete_and_corrupt_objects() {
    let tmp = Temp::new();
    let manifest = json!({"items":[{"file":"root","types":[]}],"bytes":3});
    let create = || {
        let p = stage(&tmp.0, "test").unwrap();
        let mut rx = Receive::new(p);
        rx.handle(1, manifest.to_string().as_bytes()).unwrap();
        rx
    };
    for path in [
        "0/../escape",
        "/tmp/escape",
        "0/root/../escape",
        "0/other",
        "00/root",
    ] {
        let mut rx = create();
        assert!(rx
            .handle(
                2,
                json!({"path":path,"size":3,"dir":false,"executable":false})
                    .to_string()
                    .as_bytes()
            )
            .is_err());
    }
    let mut rx = create();
    assert!(rx.handle(5, &[]).is_err());
    rx.handle(
        2,
        br#"{"path":"0/root","size":3,"dir":false,"executable":false}"#,
    )
    .unwrap();
    rx.handle(3, b"abc").unwrap();
    assert!(rx.handle(4, &[0; 32]).is_err());
    let source = tmp.0.join("symlink");
    symlink("/etc/hosts", &source).unwrap();
    fs::write(
        tmp.0.join("export.json"),
        json!({"items":[{"file":source,"types":[]}]}).to_string(),
    )
    .unwrap();
    assert!(stream::send(42, &tmp.0, || Ok(()), || Ok(()), None, |_| true).is_err());
}
#[test]
#[ignore = "writes and reads one GiB in a private temporary directory"]
fn one_gib_binary_roundtrip() {
    use sha2::{Digest, Sha256};
    let tmp = Temp::new();
    let src = tmp.0.join("one-gib.bin");
    let size = 1024 * 1024 * 1024;
    let mut f = File::create(&src).unwrap();
    f.set_len(size).unwrap();
    f.write_all(b"first").unwrap();
    f.seek(SeekFrom::End(-4)).unwrap();
    f.write_all(b"last").unwrap();
    drop(f);
    let (one, two): (Endpoint, Endpoint) = (Default::default(), Default::default());
    let delay = Arc::new(AtomicBool::new(false));
    let (book, source) = endpoint(fixture(&tmp.0, "book"), &two, delay.clone());
    let (mini, dest) = endpoint(fixture(&tmp.0, "mini"), &one, delay);
    *one.lock().unwrap() = Some(Arc::downgrade(&book));
    *two.lock().unwrap() = Some(Arc::downgrade(&mini));
    file_selection(&tmp.0.join("book"), &src);
    book.online();
    mini.online();
    book.select_at(false, Some(1));
    wait(|| dest.route.load(Ordering::Acquire));
    let time = Instant::now();
    mini.paste(71);
    assert_eq!(
        dest.replays.recv_timeout(Duration::from_secs(80)).unwrap(),
        71
    );
    let elapsed = time.elapsed();
    let received: Value =
        serde_json::from_slice(&fs::read(tmp.0.join("mini/received.json")).unwrap()).unwrap();
    let dst = PathBuf::from(received["files"][0].as_str().unwrap());
    assert_eq!(fs::metadata(&dst).unwrap().len(), size);
    let chunks = source.chunks.load(Ordering::Relaxed);
    assert_eq!(chunks, (size as usize).div_ceil(stream::CHUNK));
    fn hash(path: &Path) -> Vec<u8> {
        let mut f = File::open(path).unwrap();
        let mut h = Sha256::new();
        let mut buf = vec![0; 256 * 1024];
        loop {
            let n = f.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        h.finalize().to_vec()
    }
    assert_eq!(hash(&src), hash(&dst));
    drop(book);
    drop(mini);
    thread::sleep(Duration::from_millis(100));
    eprintln!(
        "roundtrip {} bytes, {} chunks, {:.3}s excluding final disk re-read",
        size,
        chunks,
        elapsed.as_secs_f64()
    );
}

fn use_finder(root: &Path) {
    let helper = root.join("tb-file-portal");
    fs::write(&helper, include_bytes!("../tests/mock_portal.py")).unwrap();
    fs::set_permissions(helper, Permissions::from_mode(0o700)).unwrap();
    fs::write(
        root.join("info.json"),
        json!({"revision":1,"owned":false,"usable":true,"target":"finder-window","finder":true})
            .to_string(),
    )
    .unwrap();
}
#[test]
fn finder_native_replay_precedes_body_and_reader_cancel_allows_retry() {
    let tmp = Temp::new();
    let a = tmp.0.join("source");
    let b = tmp.0.join("dest");
    let delay = Arc::new(AtomicBool::new(true));
    let (one, two): (Endpoint, Endpoint) = (Default::default(), Default::default());
    let ah = fixture(&tmp.0, "source");
    let bh = fixture(&tmp.0, "dest");
    use_finder(&b);
    let (aa, sa) = endpoint(ah, &two, delay.clone());
    let (bb, sb) = endpoint(bh, &one, delay.clone());
    *one.lock().unwrap() = Some(Arc::downgrade(&aa));
    *two.lock().unwrap() = Some(Arc::downgrade(&bb));
    let file = tmp.0.join("candidate.bin");
    let mut f = File::create(&file).unwrap();
    let size = 48 * 1024 * 1024;
    f.set_len(size).unwrap();
    f.write_all(b"verified-prefix").unwrap();
    f.seek(SeekFrom::End(-4)).unwrap();
    f.write_all(b"tail").unwrap();
    drop(f);
    file_selection(&a, &file);
    aa.online();
    bb.online();
    aa.select(false);
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(41);
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(5)).unwrap(), 41);
    assert!(
        sa.bytes.load(Ordering::Relaxed) < size as usize / 4,
        "waited for the entire file"
    );
    let from = fs::read_to_string(b.join("source_stage")).unwrap();
    wait(|| b.join("prefix").exists());
    let p = fs::read_to_string(b.join("prefix"))
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(p > 0 && p < size);
    let mut prefix = [0u8; 15];
    File::open(Path::new(&from).join("0/candidate.bin"))
        .unwrap()
        .read_exact(&mut prefix)
        .unwrap();
    assert_eq!(&prefix, b"verified-prefix");
    fs::write(b.join("drop-reader"), []).unwrap();
    wait(|| sb.route.load(Ordering::Acquire));
    assert!(!b.join("complete").exists());
    let first = fs::read_to_string(b.join("offer")).unwrap();
    bb.paste(42);
    assert_eq!(sb.replays.recv_timeout(Duration::from_secs(5)).unwrap(), 42);
    assert_ne!(first, fs::read_to_string(b.join("offer")).unwrap());
    // A focus-only cancel after Finder started its copy cannot cancel that background read.
    bb.cancel();
    delay.store(false, Ordering::Relaxed);
    wait(|| b.join("retire").exists());
    assert!(b.join("complete").exists());
    let result: Value =
        serde_json::from_slice(&fs::read(b.join("received.json")).unwrap()).unwrap();
    let dst = PathBuf::from(result["files"][0].as_str().unwrap());
    assert!(dst.starts_with(b.join("spool")));
    let mut actual = File::open(dst).unwrap();
    assert_eq!(actual.metadata().unwrap().len(), size);
    let mut tail = [0; 4];
    actual.seek(SeekFrom::End(-4)).unwrap();
    actual.read_exact(&mut tail).unwrap();
    assert_eq!(&tail, b"tail");
    assert!(sb.replays.recv_timeout(Duration::from_millis(200)).is_err());
    drop(aa);
    drop(bb);
    thread::sleep(Duration::from_millis(100));
}
#[test]
fn tampered_progressive_chunk_never_advances_prefix() {
    let tmp = Temp::new();
    let src = tmp.0.join("data");
    File::create(&src)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    fs::write(
        tmp.0.join("export.json"),
        json!({"items":[{"file":src,"types":[]}]}).to_string(),
    )
    .unwrap();
    let mut recv = Receive::new(stage(&tmp.0, "in").unwrap());
    let mut rejected = false;
    let e = stream::send(
        19,
        &tmp.0,
        || Ok(()),
        || Ok(()),
        Some(&|| Ok(())),
        |mut b| {
            let tag = b[8];
            if tag == 9 {
                b[41] ^= 1;
                rejected = recv.handle(tag, &b[9..]).is_err();
                return false;
            }
            recv.handle(tag, &b[9..]).unwrap();
            true
        },
    )
    .unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert!(rejected);
    assert_eq!(recv.written, 0);
}

#[test]
#[ignore = "compiles a mount-free Swift portal and serves one GiB on loopback"]
fn one_gib_finder_webdav_roundtrip() {
    use std::net::TcpStream;
    let tmp = Temp::new();
    let (a, b) = (tmp.0.join("book"), tmp.0.join("mini"));
    let ah = fixture(&tmp.0, "book");
    let bh = fixture(&tmp.0, "mini");
    use_finder(&b);
    let source_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let portal = source_dir.join("macos/portal");
    let built = Command::new("/usr/bin/swiftc")
        .arg("-O")
        .arg("-module-cache-path")
        .arg(tmp.0.join("modules"))
        .arg(portal.join("PortalStore.swift"))
        .arg(portal.join("PortalHTTP.swift"))
        .arg(portal.join("main.swift"))
        .arg(source_dir.join("tests/FixturePortalMount.swift"))
        .arg("-o")
        .arg(b.join("tb-file-portal"))
        .status()
        .unwrap();
    assert!(built.success());
    let file = tmp.0.join("large.bin");
    let size = 1_073_741_824u64;
    let mut f = File::create(&file).unwrap();
    f.set_len(size).unwrap();
    f.write_all(b"prefix-check").unwrap();
    f.seek(SeekFrom::End(-8)).unwrap();
    f.write_all(b"verified").unwrap();
    drop(f);
    let (one, two): (Endpoint, Endpoint) = (Default::default(), Default::default());
    let delay = Arc::new(AtomicBool::new(true));
    let (aa, sa) = endpoint(ah, &two, delay.clone());
    let (bb, sb) = endpoint(bh, &one, delay.clone());
    *one.lock().unwrap() = Some(Arc::downgrade(&aa));
    *two.lock().unwrap() = Some(Arc::downgrade(&bb));
    file_selection(&a, &file);
    aa.online();
    bb.online();
    aa.select(false);
    wait(|| sb.route.load(Ordering::Acquire));
    let start = Instant::now();
    bb.paste(1001);
    assert_eq!(
        sb.replays.recv_timeout(Duration::from_secs(45)).unwrap(),
        1001
    );
    let spool = b.join("spool/tb-clipboard-v1");
    let url = fs::read_to_string(spool.join("fixture-http"))
        .expect("loopback helper unavailable; run in a context which permits local sockets");
    let (host, cap) = url
        .strip_prefix("http://")
        .unwrap()
        .trim_end_matches('/')
        .split_once('/')
        .unwrap();
    assert!(host.starts_with("127.0.0.1:"));
    let observed: Value =
        serde_json::from_slice(&fs::read(b.join("received.json")).unwrap()).unwrap();
    let rel = Path::new(observed["files"][0].as_str().unwrap())
        .strip_prefix(spool.join("fixture-mount"))
        .expect("portal was not published");
    let mut client = TcpStream::connect(host).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(45)))
        .unwrap();
    write!(
        client,
        "GET /{cap}/{} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
        rel.display()
    )
    .unwrap();
    let mut reader = BufReader::new(client);
    let mut status = String::new();
    reader.read_line(&mut status).unwrap();
    assert!(status.contains("200 OK"), "{status}");
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
    }
    let mut prefix = [0; 12];
    reader.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"prefix-check");
    let first = start.elapsed();
    assert!(sa.bytes.load(Ordering::Acquire) < size as usize / 4);
    delay.store(false, Ordering::Release);
    let mut out = File::create(tmp.0.join("http-received.bin")).unwrap();
    out.write_all(&prefix).unwrap();
    let n = io::copy(&mut reader, &mut out).unwrap();
    assert_eq!(n + 12, size);
    drop(out);
    let end = start.elapsed();
    fn disk_sha(p: &Path) -> Vec<u8> {
        use sha2::Digest;
        let mut f = File::open(p).unwrap();
        let mut hash = sha2::Sha256::new();
        io::copy(&mut f, &mut hash).unwrap();
        hash.finalize().to_vec()
    }
    assert_eq!(disk_sha(&tmp.0.join("http-received.bin")), disk_sha(&file));
    assert!(sb.replays.recv_timeout(Duration::from_millis(150)).is_err());
    eprintln!("Finder adapter + real WebDAV {} bytes, first read {:.3}s, full GET {:.3}s; no mount or Finder",size,first.as_secs_f64(),end.as_secs_f64());
    drop(aa);
    drop(bb);
    thread::sleep(Duration::from_millis(150));
}

#[test]
fn delayed_portal_falls_back_without_an_extra_paste_and_later_offer_retries() {
    let tmp = Temp::new();
    let a = tmp.0.join("a");
    let b = tmp.0.join("b");
    let ah = fixture(&tmp.0, "a");
    let bh = fixture(&tmp.0, "b");
    use_finder(&b);
    fs::write(b.join("stall"), []).unwrap();
    let (one, two): (Endpoint, Endpoint) = (Default::default(), Default::default());
    let delay = Arc::new(AtomicBool::new(false));
    let (aa, _) = endpoint(ah, &two, delay.clone());
    let (bb, sb) = endpoint(bh, &one, delay);
    *one.lock().unwrap() = Some(Arc::downgrade(&aa));
    *two.lock().unwrap() = Some(Arc::downgrade(&bb));
    let file = tmp.0.join("timeout.bin");
    File::create(&file)
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    file_selection(&a, &file);
    aa.online();
    bb.online();
    aa.select(false);
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(906);
    assert_eq!(
        sb.replays
            .recv_timeout(FINDER_SETUP_TIMEOUT + Duration::from_secs(8))
            .unwrap(),
        906
    );
    assert!(!b.join("offer").exists());
    let result: Value =
        serde_json::from_slice(&fs::read(b.join("received.json")).unwrap()).unwrap();
    assert!(Path::new(result["files"][0].as_str().unwrap()).starts_with(b.join("spool")));
    fs::remove_file(b.join("stall")).unwrap();
    board(&a, 2, "window");
    wait(|| sb.route.load(Ordering::Acquire));
    bb.paste(907);
    assert_eq!(
        sb.replays.recv_timeout(Duration::from_secs(5)).unwrap(),
        907
    );
    wait(|| b.join("retire").exists());
    assert!(sb.replays.recv_timeout(Duration::from_millis(150)).is_err());
    drop(aa);
    drop(bb);
    thread::sleep(Duration::from_millis(100));
}

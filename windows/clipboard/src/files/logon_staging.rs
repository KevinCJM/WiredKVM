use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Once,
};

extern "C" {
    fn wk_logon_id() -> u64;
    fn wk_logon_ended(id: u64) -> bool;
}
fn plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
}
fn ensure_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && plain_dir(path) => Ok(()),
        Err(e) => Err(e),
    }
}
fn our_transfer(name: &str) -> bool {
    let Some((pid, tail)) = name
        .strip_prefix("WiredKVM-")
        .and_then(|s| s.split_once('-'))
    else {
        return false;
    };
    let Some((id, counter)) = tail.rsplit_once('-') else {
        return false;
    };
    pid.parse::<u32>().is_ok() && super::parse_uuid(id).is_some() && counter.parse::<u8>().is_ok()
}
fn prune_ended(root: PathBuf, current: u64) {
    let Ok(sessions) = fs::read_dir(&root) else {
        return;
    };
    for entry in sessions.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|s| s.len() == 16) else {
            continue;
        };
        let Ok(id) = u64::from_str_radix(name, 16) else {
            continue;
        };
        let dir = entry.path();
        if id == 0 || id == current || !plain_dir(&dir) || !unsafe { wk_logon_ended(id) } {
            continue;
        }
        if let Ok(files) = fs::read_dir(&dir) {
            for item in files.flatten() {
                if item.file_name().to_str().is_some_and(our_transfer) && plain_dir(&item.path()) {
                    let _ = fs::remove_dir_all(item.path());
                }
            }
        }
        let _ = fs::remove_dir(dir); // only if now empty
    }
}
pub(super) fn root() -> io::Result<PathBuf> {
    let root = std::env::temp_dir().join("WiredKVM-Clipboard-v1");
    ensure_dir(&root)?;
    let id = unsafe { wk_logon_id() };
    if id == 0 {
        return Err(io::Error::other("cannot identify clipboard logon"));
    }
    static CLEANUP: Once = Once::new();
    CLEANUP.call_once(|| {
        let dir = root.clone();
        let _ = std::thread::Builder::new()
            .name("clipboard-staging-cleanup".into())
            .spawn(move || prune_ended(dir, id));
    });
    let session = root.join(format!("{id:016x}"));
    ensure_dir(&session)?;
    Ok(session)
}

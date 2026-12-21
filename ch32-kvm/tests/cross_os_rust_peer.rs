//! Test-only adapter between a real Rust Engine and a real Swift WKCompanion.
//! JSON here wraps ONLY the local test ABI. USB frames are opaque 64/512-byte
//! arrays produced and decoded by the same engine implementations that ship.
use super::*;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use std::{
    cell::RefCell,
    ffi::{c_char, CStr, CString},
    rc::Rc,
};
#[derive(Clone, Default)]
struct Isolated(
    Rc<RefCell<os::MemoryBoard>>,
    Rc<std::cell::Cell<u64>>,
    Rc<std::cell::Cell<u64>>,
);
impl Board for Isolated {
    fn target_focus(&self) -> Option<u64> {
        Some(self.1.get())
    }
    fn replay(&self, focus: u64, rev: u64) -> bool {
        if focus == 0 || focus != self.1.get() || rev != self.revision() {
            return false;
        }
        self.2.set(self.2.get() + 1);
        true
    }
    fn revision(&self) -> u64 {
        self.0.borrow().revision()
    }
    fn capture(&self, r: u64) -> io::Result<Content> {
        self.0.borrow().capture(r)
    }
    fn apply(&mut self, r: u64, v: &Content) -> io::Result<u64> {
        self.0.borrow_mut().apply(r, v)
    }
}
pub struct Peer {
    engine: Engine,
    board: Isolated,
}
#[no_mangle]
pub extern "C" fn wk_interop_new(host: bool) -> *mut Peer {
    let board = Isolated::default();
    board.1.set(17);
    let role = if host { Role::Host } else { Role::Target };
    Box::into_raw(Box::new(Peer {
        engine: Engine::with_board(role, 0xaf912a, Box::new(board.clone())),
        board,
    }))
}
#[no_mangle]
pub unsafe extern "C" fn wk_interop_close(p: *mut Peer) {
    if !p.is_null() {
        drop(Box::from_raw(p));
    }
}
#[no_mangle]
pub unsafe extern "C" fn wk_interop_free(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}
fn step(peer: &mut Peer, v: Value) -> io::Result<Value> {
    let e = &mut peer.engine;
    if let Some(focus) = v["window"].as_u64() {
        peer.board.1.set(focus);
    }
    if let Some(s) = v["set"].as_object() {
        let mut items = Vec::new();
        let mut files = Vec::new();
        for item in s["items"].as_array().ok_or_else(invalid)? {
            let mut reps = Vec::new();
            for (kind, value) in item.as_object().ok_or_else(invalid)? {
                let value = value.as_str().ok_or_else(invalid)?;
                if kind == "file-url" {
                    reps.push(Rep::file(files.len()));
                    files.push(value.into());
                } else {
                    reps.push(Rep::new(kind, B64.decode(value).map_err(|_| invalid())?));
                }
            }
            items.push(reps);
        }
        peer.board
            .apply(peer.board.revision(), &Content { items, files })?;
    }
    if let Some(cmd) = v["command"].as_str() {
        e.command(cmd);
    }
    if let Some(now) = v["tick"].as_u64() {
        e.tick(now);
    }
    if let Some(cells) = v["controls"].as_array() {
        for c in cells {
            e.control(
                &B64.decode(c.as_str().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?
                    .try_into()
                    .map_err(|_| invalid())?,
            );
        }
    }
    if let Some(cells) = v["bulk"].as_array() {
        for c in cells {
            e.bulk(
                &B64.decode(c.as_str().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?
                    .try_into()
                    .map_err(|_| invalid())?,
            );
        }
    }
    let mut controls = Vec::new();
    let mut bulk = Vec::new();
    let mut events = Vec::new();
    while let Some(c) = e.pop_control() {
        controls.push(B64.encode(c));
    }
    for _ in 0..256 {
        if let Some(c) = e.pop_bulk() {
            bulk.push(B64.encode(c));
        } else {
            break;
        }
    }
    while let Some(ev) = e.pop_event() {
        events.push(ev);
    }
    let mut result = json!({"controls":controls,"bulk":bulk,"events":events,"compatible":e.compatible,"rev":peer.board.revision(),"replays":peer.board.2.get()});
    if v["inspect"] == true {
        let content = peer.board.capture(peer.board.revision())?;
        let mut all = Vec::new();
        for item in content.items {
            let mut reps = serde_json::Map::new();
            for r in item {
                let value = if let Some(i) = r.reference {
                    content.files[i].to_str().ok_or_else(invalid)?.to_owned()
                } else {
                    B64.encode(r.body)
                };
                reps.insert(r.kind, json!(value));
            }
            all.push(reps);
        }
        result["items"] = json!(all);
    }
    Ok(result)
}
#[no_mangle]
pub unsafe extern "C" fn wk_interop_step(p: *mut Peer, msg: *const c_char) -> *mut c_char {
    if p.is_null() || msg.is_null() {
        return std::ptr::null_mut();
    }
    let value = serde_json::from_slice(CStr::from_ptr(msg).to_bytes())
        .map_err(io::Error::from)
        .and_then(|v| step(&mut *p, v))
        .unwrap_or_else(|e| json!({"error":e.to_string()}));
    CString::new(value.to_string()).unwrap().into_raw()
}

use super::*;
use std::{
    ffi::{c_void, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    ptr::{null, null_mut},
};
type Handle = *mut c_void;
#[link(name = "user32")]
extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
    fn OpenClipboard(hwnd: Handle) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(fmt: u32) -> Handle;
    fn SetClipboardData(fmt: u32, data: Handle) -> Handle;
    fn IsClipboardFormatAvailable(fmt: u32) -> i32;
    fn RegisterClipboardFormatW(n: *const u16) -> u32;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        param: Handle,
    ) -> Handle;
    fn DestroyWindow(h: Handle) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, size: usize) -> Handle;
    fn GlobalFree(h: Handle) -> Handle;
    fn GlobalLock(h: Handle) -> Handle;
    fn GlobalUnlock(h: Handle) -> i32;
    fn GlobalSize(h: Handle) -> usize;
}
#[link(name = "shell32")]
extern "system" {
    fn DragQueryFileW(h: Handle, index: u32, path: *mut u16, n: u32) -> u32;
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
struct Owned(Handle);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}
fn available(fmt: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(fmt) != 0 }
}
fn get(fmt: u32, limit: usize) -> io::Result<Vec<u8>> {
    unsafe {
        let h = GetClipboardData(fmt);
        let n = GlobalSize(h);
        if h.is_null() || n == 0 || n > limit {
            return Err(invalid());
        }
        let p = GlobalLock(h);
        if p.is_null() {
            return Err(io::Error::last_os_error());
        }
        let out = std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec();
        GlobalUnlock(h);
        Ok(out)
    }
}
fn owned(b: &[u8]) -> io::Result<Owned> {
    unsafe {
        let h = Owned(GlobalAlloc(2, b.len().max(1)));
        if h.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        let p = GlobalLock(h.0);
        if p.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(b.as_ptr(), p.cast(), b.len());
        GlobalUnlock(h.0);
        Ok(h)
    }
}
pub(crate) struct SystemBoard {
    hwnd: Handle,
    html: u32,
    rtf: u32,
    png: u32,
}
impl SystemBoard {
    pub fn new() -> Self {
        unsafe {
            Self {
                hwnd: CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    -3isize as Handle,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                ),
                html: RegisterClipboardFormatW(wide("HTML Format").as_ptr()),
                rtf: RegisterClipboardFormatW(wide("Rich Text Format").as_ptr()),
                png: RegisterClipboardFormatW(wide("PNG").as_ptr()),
            }
        }
    }
    fn open(&self) -> io::Result<Open> {
        if self.hwnd.is_null() || unsafe { OpenClipboard(self.hwnd) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Open)
    }
}
impl Drop for SystemBoard {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                DestroyWindow(self.hwnd);
            }
        }
    }
}
extern "C" {
    fn wk_target_focus() -> u64;
    fn wk_target_paste(token: u64, revision: u32) -> bool;
}
impl Board for SystemBoard {
    fn target_focus(&self) -> Option<u64> {
        Some(unsafe { wk_target_focus() })
    }
    fn replay(&self, focus: u64, revision: u64) -> bool {
        u32::try_from(revision).is_ok_and(|r| unsafe { wk_target_paste(focus, r) })
    }
    fn progressive(&self) -> bool {
        true
    }
    fn publish(&mut self, rev: u64, s: &crate::progressive::Selection) -> io::Result<u64> {
        crate::progressive::win::publish(rev, s)
    }
    fn revision(&self) -> u64 {
        u64::from(unsafe { GetClipboardSequenceNumber() })
    }
    fn capture(&self, rev: u64) -> io::Result<Content> {
        let _opened = self.open()?;
        if self.revision() != rev {
            return Err(invalid());
        }
        let mut c = Content::default();
        if available(15) {
            let h = unsafe { GetClipboardData(15) };
            if h.is_null() {
                return Err(invalid());
            }
            let n = unsafe { DragQueryFileW(h, u32::MAX, null_mut(), 0) };
            if !(1..=128).contains(&n) {
                return Err(invalid());
            }
            for i in 0..n {
                let len = unsafe { DragQueryFileW(h, i, null_mut(), 0) };
                if len == 0 || len > 32767 {
                    return Err(invalid());
                }
                let mut b = vec![0; len as usize + 1];
                if unsafe { DragQueryFileW(h, i, b.as_mut_ptr(), len + 1) } != len {
                    return Err(invalid());
                }
                let p = PathBuf::from(OsString::from_wide(&b[..len as usize]));
                if !p.is_absolute() {
                    return Err(invalid());
                }
                c.files.push(p);
                c.items.push(vec![Rep::file(i as usize)]);
            }
        }
        let mut reps = Vec::new();
        if available(13) {
            if let Ok(data) = get(13, 2 * (1 << 20) + 16).and_then(|v| captured_unicode(&v)) {
                reps.push(Rep::new("text", data));
            }
        }
        if available(self.html) {
            if let Ok(data) = get(self.html, (1 << 20) + 4096).and_then(|v| html_from_windows(&v)) {
                if data.len() <= 1 << 20 && !data.contains(&0) {
                    reps.push(Rep::new("html", data));
                }
            }
        }
        if available(self.rtf) {
            if let Ok(data) = get(self.rtf, (1 << 20) + 16).and_then(captured_rtf) {
                reps.push(Rep::new("rtf", data));
            }
        }
        let png = available(self.png)
            .then(|| get(self.png, (64 << 20) + 16).and_then(captured_png).ok())
            .flatten()
            .or_else(|| {
                [17, 8].into_iter().filter(|&f| available(f)).find_map(|f| {
                    get(f, 128 << 20)
                        .and_then(|v| dib_to_png(&v))
                        .ok()
                        .filter(|p| p.len() <= 64 << 20)
                })
            });
        if let Some(bytes) = png {
            reps.push(Rep::new("png", bytes));
        }
        if let Some(first) = c.items.first_mut() {
            // Public alternate formats belong to the whole CF_HDROP selection.
            // Associate them once, on the first file item.
            first.extend(reps);
        } else if reps.is_empty() {
            return Err(invalid());
        } else {
            c.items.push(reps);
        }
        if self.revision() != rev {
            return Err(invalid());
        }
        Ok(c)
    }
    fn apply(&mut self, rev: u64, value: &Content) -> io::Result<u64> {
        let mut formats = Vec::new();
        let file_order = value.file_order(value.files.len())?;
        if !file_order.is_empty() {
            let mut bytes = vec![0; 20];
            bytes[0] = 20;
            bytes[16] = 1;
            for index in file_order {
                let path = &value.files[index];
                if !path.is_absolute() || path.as_os_str().encode_wide().any(|u| u == 0) {
                    return Err(invalid());
                }
                for ch in path.as_os_str().encode_wide().chain([0]) {
                    bytes.extend(ch.to_le_bytes())
                }
            }
            bytes.extend([0, 0]);
            formats.push((15, owned(&bytes)?));
        }
        let public = PublicFormats::from_content(value);
        // Place the native file/image data and rich text before text fallback.
        if let Some((png, dib)) = public.image {
            if self.png != 0 {
                formats.push((self.png, owned(png)?));
            }
            formats.push((17, owned(&dib)?));
        }
        for (id, bytes) in [
            (self.html, public.html),
            (self.rtf, public.rtf),
            (13, public.unicode),
        ] {
            if let Some(data) = bytes.filter(|_| id != 0) {
                formats.push((id, owned(&data)?));
            }
        }
        if formats.is_empty() {
            return Err(invalid());
        }
        let _opened = self.open()?;
        if self.revision() != rev {
            return Err(invalid());
        }
        if unsafe { EmptyClipboard() } == 0 {
            return Err(io::Error::last_os_error());
        }
        for (fmt, mut allocation) in formats {
            if unsafe { SetClipboardData(fmt, allocation.0) }.is_null() {
                let failure = io::Error::last_os_error();
                unsafe {
                    EmptyClipboard();
                }
                return Err(failure);
            }
            allocation.0 = null_mut()
        }
        Ok(self.revision()) // Read while this OpenClipboard guard still owns the lock.
    }
}

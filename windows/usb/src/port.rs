use std::{
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Devices::{Communication::*, HumanInterfaceDevice::*},
    Foundation::*,
    Storage::FileSystem::*,
    System::{
        Threading::{CreateEventW, ResetEvent},
        IO::*,
    },
};

const MAX_IO: usize = 64 * 1024;
fn blocked() -> io::Error {
    io::ErrorKind::WouldBlock.into()
}
fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// One request per direction. Both allocations must remain alive and stationary
/// until GetOverlappedResult acknowledges completion, including on disconnect.
struct Request {
    event: OwnedHandle,
    ov: Box<OVERLAPPED>,
    buf: Vec<u8>,
    pending: bool,
}
// Moving this owner moves only boxes/handles. No operation borrows caller buffers.
unsafe impl Send for Request {}
impl Request {
    fn new() -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            event: unsafe { OwnedHandle::from_raw_handle(event) },
            ov: Box::default(),
            buf: Vec::new(),
            pending: false,
        })
    }
    fn submit(&mut self, handle: HANDLE, writing: bool) -> io::Result<()> {
        debug_assert!(!self.pending);
        *self.ov = OVERLAPPED::default();
        self.ov.hEvent = self.event.as_raw_handle();
        check(unsafe { ResetEvent(self.ov.hEvent) })?;
        let len = self.buf.len() as u32;
        let ok = unsafe {
            if writing {
                WriteFile(handle, self.buf.as_ptr(), len, null_mut(), &mut *self.ov)
            } else {
                ReadFile(
                    handle,
                    self.buf.as_mut_ptr(),
                    len,
                    null_mut(),
                    &mut *self.ov,
                )
            }
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(err);
            }
        }
        self.pending = true;
        Ok(())
    }
    fn complete(&mut self, handle: HANDLE) -> io::Result<usize> {
        let mut count = 0;
        let ok = unsafe { GetOverlappedResult(handle, &*self.ov, &mut count, 0) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32) {
                return Err(blocked());
            }
            self.pending = false;
            return Err(err);
        }
        self.pending = false;
        if count as usize > self.buf.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(count as usize)
    }
    fn cancel_and_wait(&mut self, handle: HANDLE) {
        if self.pending {
            unsafe {
                CancelIoEx(handle, &*self.ov);
                let mut count = 0;
                GetOverlappedResult(handle, &*self.ov, &mut count, 1);
            }
        }
    }
}

pub struct Port {
    handle: OwnedHandle,
    rx: Request,
    tx: Request,
    read_start: usize,
    read_end: usize,
}
impl Port {
    pub(super) fn open(path: &[u16], hid: bool) -> io::Result<Self> {
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                if hid {
                    FILE_SHARE_READ | FILE_SHARE_WRITE
                } else {
                    0
                },
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
        if !hid {
            let mut dcb = DCB {
                DCBlength: size_of::<DCB>() as u32,
                ..Default::default()
            };
            check(unsafe { GetCommState(handle, &mut dcb) })?;
            // Binary 8N1, DTR enabled, no XON/XOFF, CTS/DSR or RTS handshake.
            dcb.BaudRate = 115200;
            dcb.ByteSize = 8;
            dcb.StopBits = ONESTOPBIT;
            dcb.Parity = NOPARITY;
            dcb._bitfield = 1 | (1 << 4);
            check(unsafe { SetCommState(handle, &dcb) })?;
            let limits = COMMTIMEOUTS {
                ReadIntervalTimeout: u32::MAX,
                ReadTotalTimeoutMultiplier: u32::MAX,
                ReadTotalTimeoutConstant: 50,
                WriteTotalTimeoutConstant: 500,
                ..Default::default()
            };
            check(unsafe { SetCommTimeouts(handle, &limits) })?;
        }
        Ok(Self {
            handle: owned,
            tx: Request::new()?,
            rx: Request::new()?,
            read_start: 0,
            read_end: 0,
        })
    }
    fn drain_write(&mut self) -> io::Result<()> {
        if self.tx.pending && self.tx.complete(self.handle.as_raw_handle())? != self.tx.buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "incomplete asynchronous USB write",
            ));
        }
        Ok(())
    }
}
impl Drop for Port {
    fn drop(&mut self) {
        let handle = self.handle.as_raw_handle();
        self.rx.cancel_and_wait(handle);
        self.tx.cancel_and_wait(handle);
    }
}
impl Read for Port {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        // Surface a completed write error even when the peer will never send an ACK.
        match self.drain_write() {
            Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
            _ => {}
        }
        if self.read_start == self.read_end {
            if !self.rx.pending {
                self.rx.buf.resize(dst.len().min(MAX_IO), 0);
                self.rx.submit(self.handle.as_raw_handle(), false)?;
            }
            self.read_end = self.rx.complete(self.handle.as_raw_handle())?;
            self.read_start = 0;
            if self.read_end == 0 {
                return Err(blocked());
            }
        }
        let n = dst.len().min(self.read_end - self.read_start);
        dst[..n].copy_from_slice(&self.rx.buf[self.read_start..self.read_start + n]);
        self.read_start += n;
        Ok(n)
    }
}
impl Write for Port {
    /// Successful writes are in this bounded queue. The wire protocol ACK
    /// signals delivery; flush returns WouldBlock until the USB write completes.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        self.drain_write()?;
        let n = data.len().min(MAX_IO);
        self.tx.buf.clear();
        self.tx.buf.extend_from_slice(&data[..n]);
        self.tx.submit(self.handle.as_raw_handle(), true)?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.drain_write()
    }
}

pub struct ClipboardHid(Port);
impl ClipboardHid {
    pub(super) fn checked(port: Port) -> io::Result<Self> {
        let mut pp = 0;
        let mut caps = HIDP_CAPS::default();
        if !unsafe { HidD_GetPreparsedData(port.handle.as_raw_handle(), &mut pp) } {
            return Err(io::Error::last_os_error());
        }
        let status = unsafe { HidP_GetCaps(pp, &mut caps) };
        unsafe { HidD_FreePreparsedData(pp) };
        if status != HIDP_STATUS_SUCCESS
            || (
                caps.UsagePage,
                caps.Usage,
                caps.InputReportByteLength,
                caps.OutputReportByteLength,
            ) != (0xff60, 0x61, 65, 65)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "wrong clipboard HID collection",
            ));
        }
        Ok(Self(port))
    }
    pub fn read_frame(&mut self) -> io::Result<[u8; 64]> {
        let mut data = [0u8; 65];
        let n = self.0.read(&mut data)?;
        if n != 65 || data[0] != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected clipboard HID report",
            ));
        }
        Ok(data[1..].try_into().unwrap())
    }
    pub fn write_frame(&mut self, frame: &[u8; 64]) -> io::Result<()> {
        let mut data = [0; 65];
        data[1..].copy_from_slice(frame);
        self.0.write_all(&data)
    }
}

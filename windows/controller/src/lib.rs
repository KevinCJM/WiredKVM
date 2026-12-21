//! The Win32 shell owns the input desktop. Only the USB worker owns the command port.
#[cfg(any(test, windows))]
mod route;
#[cfg(windows)]
mod runtime;
#[cfg(any(test, windows))]
mod wire;

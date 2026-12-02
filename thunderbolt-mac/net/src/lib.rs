//! Thunderbolt-only sockets, local discovery, pairing and encrypted records.
mod channel;
mod installer;
mod link;
mod trust;
pub use channel::{Channel, Reader, Writer, MAX_MESSAGE};
pub use installer::serve_installer;
pub use link::{discover_direct, Link, V6Link};
pub use trust::Trust;

use std::io;
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

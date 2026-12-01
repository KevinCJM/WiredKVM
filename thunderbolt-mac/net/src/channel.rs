use crate::invalid;
use snow::TransportState;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

pub const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const MAX_CIPHER: usize = u16::MAX as usize;
const PLAIN_CHUNK: usize = MAX_CIPHER - 16;
type State = Arc<Mutex<TransportState>>;

pub(crate) fn noise_error(error: snow::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

fn state_lock(state: &State) -> io::Result<MutexGuard<'_, TransportState>> {
    state
        .lock()
        .map_err(|_| io::Error::other("cipher state unavailable"))
}

fn fill(stream: &mut TcpStream, mut bytes: &mut [u8], deadline: Option<Instant>) -> io::Result<()> {
    while !bytes.is_empty() {
        if let Some(end) = deadline {
            let left = end
                .checked_duration_since(Instant::now())
                .filter(|v| !v.is_zero())
                .ok_or(io::ErrorKind::TimedOut)?;
            stream.set_read_timeout(Some(left))?;
        }
        match stream.read(bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => bytes = &mut bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
pub(crate) fn read_record(
    stream: &mut TcpStream,
    max: usize,
    deadline: Option<Instant>,
    buffer: &mut Vec<u8>,
) -> io::Result<()> {
    let mut header = [0; 2];
    fill(stream, &mut header, deadline)?;
    let n = usize::from(u16::from_be_bytes(header));
    if n == 0 || n > max {
        return Err(invalid("bad record length"));
    }
    buffer.resize(n, 0);
    fill(stream, buffer, deadline)
}
pub(crate) fn write_record(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    let len = u16::try_from(bytes.len()).map_err(|_| invalid("record too large"))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(bytes)
}

pub struct Channel {
    pub(crate) reader: Reader,
    pub(crate) writer: Writer,
}
pub struct Reader {
    stream: TcpStream,
    state: State,
    cipher: Vec<u8>,
    plain: Vec<u8>,
}
pub struct Writer {
    stream: TcpStream,
    state: State,
    cipher: Vec<u8>,
}
impl Channel {
    pub(crate) fn new(stream: TcpStream, state: TransportState) -> io::Result<Self> {
        let state = Arc::new(Mutex::new(state));
        Ok(Self {
            reader: Reader {
                stream: stream.try_clone()?,
                state: state.clone(),
                cipher: Vec::new(),
                plain: Vec::new(),
            },
            writer: Writer {
                stream,
                state,
                cipher: Vec::new(),
            },
        })
    }
    pub fn split(self) -> (Reader, Writer) {
        (self.reader, self.writer)
    }
    pub fn recv(&mut self) -> io::Result<Vec<u8>> {
        self.reader.recv()
    }
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.send(bytes)
    }
    pub(crate) fn finish_handshake(&self) -> io::Result<()> {
        self.reader.stream.set_read_timeout(None)
    }
}

impl Reader {
    fn next(&mut self, deadline: Option<Instant>) -> io::Result<&[u8]> {
        read_record(&mut self.stream, MAX_CIPHER, deadline, &mut self.cipher)?;
        self.plain.resize(self.cipher.len(), 0);
        let n = state_lock(&self.state)?
            .read_message(&self.cipher, &mut self.plain)
            .map_err(noise_error)?;
        Ok(&self.plain[..n])
    }
    pub(crate) fn recv_with_limit(
        &mut self,
        limit: usize,
        deadline: Option<Instant>,
    ) -> io::Result<Vec<u8>> {
        let first = self.next(deadline)?;
        if first.len() < 4 {
            return Err(invalid("missing message length"));
        }
        let n = u32::from_be_bytes(first[..4].try_into().unwrap()) as usize;
        if n > limit || first.len() - 4 != n.min(PLAIN_CHUNK - 4) {
            return Err(invalid("invalid encrypted message length"));
        }
        let mut data = Vec::with_capacity(n);
        data.extend_from_slice(&first[4..]);
        while data.len() < n {
            let bytes = self.next(deadline)?;
            if bytes.len() != (n - data.len()).min(PLAIN_CHUNK) {
                return Err(invalid("invalid message fragment"));
            }
            data.extend_from_slice(bytes);
        }
        Ok(data)
    }
    pub fn recv(&mut self) -> io::Result<Vec<u8>> {
        let result = self.recv_with_limit(MAX_MESSAGE, None);
        if result.is_err() {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
        result
    }
}
impl Writer {
    fn chunk(&mut self, data: &[u8]) -> io::Result<()> {
        self.cipher.resize(data.len() + 16, 0);
        let n = state_lock(&self.state)?
            .write_message(data, &mut self.cipher)
            .map_err(noise_error)?;
        write_record(&mut self.stream, &self.cipher[..n])
    }
    pub fn send(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() > MAX_MESSAGE {
            return Err(invalid("message exceeds size limit"));
        }
        let first_len = data.len().min(PLAIN_CHUNK - 4);
        let mut first = Vec::with_capacity(first_len + 4);
        first.extend_from_slice(&(data.len() as u32).to_be_bytes());
        first.extend_from_slice(&data[..first_len]);
        let result = self.chunk(&first).and_then(|()| {
            for part in data[first_len..].chunks(PLAIN_CHUNK) {
                self.chunk(part)?;
            }
            Ok(())
        });
        if result.is_err() {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
        result
    }
}

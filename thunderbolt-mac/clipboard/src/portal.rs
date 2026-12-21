use super::{Event, Queue};
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::thread;

#[derive(Deserialize, Debug)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum Message {
    Ready { mount: PathBuf },
    Offered { id: String, paths: Vec<PathBuf> },
    Cancel { id: String },
    Failed { id: String },
    Unavailable,
}
pub(super) struct Portal {
    pub mount: Option<PathBuf>,
    pub process: u32,
    tx: SyncSender<Value>,
}
impl Portal {
    pub fn start(binary: &Path, spool: &Path, queue: Queue) -> io::Result<Self> {
        let mut child = Command::new(binary)
            .arg(spool)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let process = child.id();
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel::<Value>(256);
        thread::spawn(move || {
            for command in rx {
                if serde_json::to_writer(&mut input, &command).is_err()
                    || input.write_all(b"\n").is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                match serde_json::from_str(&line) {
                    Ok(m) => queue.push(Event::Portal(process, m)),
                    Err(_) => break,
                }
            }
            // Release the command pipe even if a malformed helper reply left
            // the child waiting for more input.
            queue.push(Event::Portal(process, Message::Unavailable));
            let _ = child.wait();
        });
        Ok(Self {
            mount: None,
            process,
            tx,
        })
    }
    pub fn send(&self, msg: Value) -> bool {
        self.tx.try_send(msg).is_ok()
    }
}

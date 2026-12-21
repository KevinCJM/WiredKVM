//! One worker and a replaceable slot keep directory enumeration and bundle
//! hashing away from the WKC3 heartbeat. Superseded jobs can never publish.
use super::{
    files::Source,
    payload::{invalid, Content},
};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};
pub(crate) struct Prepared {
    pub bundle: Vec<u8>,
    pub files: Option<Source>,
    pub references_only: bool,
}
impl Prepared {
    pub fn build(value: Content, cancel: &AtomicBool) -> io::Result<Self> {
        if cancel.load(Ordering::Acquire) {
            return Err(invalid());
        }
        let bundle = value.encode()?;
        let files = if value.files.is_empty() {
            None
        } else {
            Some(Source::tree(&value.files, cancel)?)
        };
        if cancel.load(Ordering::Acquire) {
            return Err(invalid());
        }
        let references_only =
            files.is_some() && value.items.iter().flatten().all(|r| r.kind == "file-url");
        Ok(Self {
            bundle,
            files,
            references_only,
        })
    }
}
#[cfg(windows)]
mod worker {
    use super::*;
    use std::{
        sync::{mpsc, Arc, Condvar, Mutex},
        thread,
    };
    struct Job {
        nonce: u64,
        revision: u64,
        value: Content,
        cancel: Arc<AtomicBool>,
    }
    #[derive(Default)]
    struct Slot {
        job: Option<Job>,
        stop: bool,
    }
    pub(crate) struct Worker {
        slot: Arc<(Mutex<Slot>, Condvar)>,
        cancel: Option<Arc<AtomicBool>>,
        pub result: mpsc::Receiver<(u64, u64, io::Result<Prepared>)>,
    }
    impl Worker {
        pub fn new() -> Self {
            let slot = Arc::new((Mutex::new(Slot::default()), Condvar::new()));
            let (send, result) = mpsc::channel();
            let shared = slot.clone();
            thread::spawn(move || loop {
                let (lock, wake) = &*shared;
                let mut state = lock.lock().unwrap();
                while !state.stop && state.job.is_none() {
                    state = wake.wait(state).unwrap()
                }
                if state.stop {
                    break;
                }
                let job = state.job.take().unwrap();
                drop(state);
                let r = Prepared::build(job.value, &job.cancel);
                if !job.cancel.load(Ordering::Acquire)
                    && send.send((job.nonce, job.revision, r)).is_err()
                {
                    break;
                }
            });
            Self {
                slot,
                cancel: None,
                result,
            }
        }
        pub fn submit(&mut self, n: u64, r: u64, v: Content) {
            self.stop_job();
            let c = Arc::new(AtomicBool::new(false));
            let (lock, wake) = &*self.slot;
            lock.lock().unwrap().job = Some(Job {
                nonce: n,
                revision: r,
                value: v,
                cancel: c.clone(),
            });
            self.cancel = Some(c);
            wake.notify_one()
        }
        pub fn stop_job(&mut self) {
            if let Some(c) = self.cancel.take() {
                c.store(true, Ordering::Release)
            }
            self.slot.0.lock().unwrap().job = None
        }
    }
    impl Drop for Worker {
        fn drop(&mut self) {
            self.stop_job();
            self.slot.0.lock().unwrap().stop = true;
            self.slot.1.notify_one()
        }
    }
}
#[cfg(windows)]
pub(crate) use worker::Worker;

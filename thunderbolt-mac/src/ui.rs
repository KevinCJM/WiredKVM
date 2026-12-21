use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

pub fn emit(value: Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}
pub fn status(s: impl AsRef<str>) {
    emit(json!({"event":"status","text":s.as_ref()}))
}
pub fn desktop_gestures(text: Option<&str>) {
    emit(json!({"event":"desktopGestures","text":text}))
}
type Pending = Option<(String, mpsc::SyncSender<bool>)>;
#[derive(Default)]
pub struct Ui {
    pending: Mutex<Pending>,
    pub installer: AtomicBool,
    pub awaiting_first_peer: AtomicBool,
}
impl Ui {
    pub fn start() -> Arc<Self> {
        let ui = Arc::new(Self::default());
        let handle = ui.clone();
        thread::spawn(move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match v["action"].as_str() {
                    Some("confirm") => {
                        let mut p = handle.pending.lock().unwrap();
                        if p.as_ref()
                            .is_some_and(|(id, _)| v["id"].as_str() == Some(id))
                        {
                            if let Some((_, tx)) = p.take() {
                                let _ = tx.try_send(v["allow"] == true);
                            }
                        }
                    }
                    Some("installer") => handle.installer.store(true, Ordering::Release),
                    _ => {}
                }
            }
            // The app owns this daemon. Closing its pipe also closes all helper pipes and sockets.
            std::process::exit(0);
        });
        ui
    }
    pub fn confirm(&self, code: &str) -> bool {
        let Ok(id) = crate::session_id() else {
            return false;
        };
        let (tx, rx) = mpsc::sync_channel(1);
        *self.pending.lock().unwrap() = Some((id.clone(), tx));
        emit(json!({"event":"pair","id":id,"code":code}));
        let confirmed = rx.recv_timeout(Duration::from_secs(90)).unwrap_or(false);
        self.pending.lock().unwrap().take();
        confirmed
    }
}

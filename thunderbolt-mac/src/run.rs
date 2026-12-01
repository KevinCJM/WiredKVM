use super::{err, ui, Lanes};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tb_clipboard::Clipboard;
use tb_net::Link;

const PING: Duration = Duration::from_millis(250);
const LOST: Duration = Duration::from_secs(2);
const CONTROL_MAX: usize = 32 * 1024;
enum Event {
    Local(Value),
    Peer(Value),
}
#[derive(Clone)]
struct Alive(Arc<AtomicBool>);
impl Alive {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
    fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    fn stop(&self) {
        self.0.store(false, Ordering::Release);
    }
    fn offer<T>(&self, tx: &SyncSender<T>, msg: T) {
        if matches!(
            tx.try_send(msg),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_))
        ) {
            // Losing an input transition can leave a key down. Close this session instead.
            self.stop();
        }
    }
}
struct InputProcess(std::process::Child);
impl Drop for InputProcess {
    fn drop(&mut self) {
        // Pipe EOF normally releases held inputs and restores the local cursor.
        for _ in 0..40 {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub(crate) fn session(role: &str, bin: &Path, link: Link, lanes: Lanes) -> io::Result<()> {
    let dir = env::var_os("HOME").ok_or_else(|| err("home directory unavailable"))?;
    let spool = Path::new(&dir)
        .join("Library/Caches/io.github.wiredkvm.thunderbolt")
        .join(role);
    fs::create_dir_all(&spool)?;
    drive(role, bin, &spool, lanes, || link.validate())
}
fn drive(
    role: &str,
    bin: &Path,
    spool: &Path,
    lanes: Lanes,
    validate: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    let mine = if role == "book" { "book" } else { "mini" };
    let other = if mine == "book" { "mini" } else { "book" };
    let Lanes { ctl, bulk, sockets } = lanes;
    let (mut cr, mut cw) = ctl.split();
    let (mut br, bw) = bulk.split();
    let alive = Alive::new();
    let (events, rx) = mpsc::sync_channel(512);
    let (network, wire) = mpsc::sync_channel::<Value>(512);
    let (commands, stdin) = mpsc::sync_channel::<Value>(512);
    let mut child = InputProcess(
        Command::new(bin.join("tb-input"))
            .arg(mine)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut child_in = child.0.stdin.take().ok_or_else(|| err("no input pipe"))?;
    let child_out = child.0.stdout.take().ok_or_else(|| err("no output pipe"))?;
    let clip = Arc::new(Clipboard::start(
        bin.join("tb-pasteboard"),
        spool.to_owned(),
        {
            let tx = network.clone();
            let a = alive.clone();
            move |control| a.offer(&tx, json!({"kind":"clipboard","body":control}))
        },
        {
            let a = alive.clone();
            let out = std::sync::Mutex::new(bw);
            move |frame| {
                if !a.get() {
                    return false;
                }
                let ok = out.lock().is_ok_and(|mut w| w.send(&frame).is_ok());
                if !ok {
                    a.stop()
                }
                ok
            }
        },
        {
            let tx = commands.clone();
            let a = alive.clone();
            move |token| a.offer(&tx, json!({"kind":"replay","side":mine,"token":token}))
        },
        {
            let tx = commands.clone();
            let a = alive.clone();
            move |remote| {
                a.offer(
                    &tx,
                    json!({"kind":"route","source":if remote {other} else {mine}}),
                )
            }
        },
    )?);
    let input_writer = thread::spawn({
        let a = alive.clone();
        move || {
            while a.get() {
                match stdin.recv_timeout(Duration::from_millis(50)) {
                    Ok(v) => {
                        if writeln!(child_in, "{v}")
                            .and_then(|_| child_in.flush())
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
            let _ = writeln!(child_in, "{}", json!({"kind":"online","value":false}));
            a.stop()
        }
    });
    let input_reader = thread::spawn({
        let a = alive.clone();
        let tx = events.clone();
        move || {
            for row in BufReader::new(child_out).lines().map_while(Result::ok) {
                if !a.get() || row.len() > CONTROL_MAX {
                    break;
                }
                match serde_json::from_str(&row) {
                    Ok(v) => a.offer(&tx, Event::Local(v)),
                    Err(_) => break,
                }
            }
            a.stop()
        }
    });
    let peer_reader = thread::spawn({
        let a = alive.clone();
        let tx = events.clone();
        move || {
            while a.get() {
                let Ok(bytes) = cr.recv() else { break };
                if bytes.len() > CONTROL_MAX {
                    break;
                }
                if let Ok(v) = serde_json::from_slice(&bytes) {
                    a.offer(&tx, Event::Peer(v))
                } else {
                    break;
                }
            }
            a.stop()
        }
    });
    let peer_writer = thread::spawn({
        let a = alive.clone();
        move || {
            while a.get() {
                match wire.recv_timeout(Duration::from_millis(50)) {
                    Ok(v) => {
                        if cw.send(v.to_string().as_bytes()).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => break,
                }
            }
            a.stop()
        }
    });
    let data_reader = thread::spawn({
        let a = alive.clone();
        let c = clip.clone();
        move || {
            while a.get() {
                match br.recv() {
                    Ok(frame) => c.bulk(frame),
                    Err(_) => break,
                }
            }
            a.stop()
        }
    });
    clip.online();
    let mut last_peer = Instant::now();
    let mut tick = Instant::now();
    let mut verified = Instant::now();
    let mut peer_ready = false;
    let mut local_ready = false;
    let result = (|| -> io::Result<()> {
        while alive.get() {
            if tick.elapsed() >= PING {
                if last_peer.elapsed() > LOST {
                    return Err(err("对端心跳超时"));
                }
                alive.offer(&network, json!({"kind":"ping"}));
                tick = Instant::now();
            }
            if verified.elapsed() >= Duration::from_secs(3) {
                validate()?;
                verified = Instant::now()
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Local(v)) => match v["kind"].as_str() {
                    Some("ready") => {
                        local_ready = v["ready"] == true;
                        ui::status(format!(
                            "本机输入{} · 对端输入{} · 手势 {}",
                            if local_ready {
                                "就绪"
                            } else {
                                v["reason"].as_str().unwrap_or("等待授权")
                            },
                            if peer_ready { "就绪" } else { "等待" },
                            v["gesture"].as_str().unwrap_or("待验证")
                        ));
                        alive.offer(&network, json!({"kind":"ready","ready":local_ready}));
                        alive.offer(
                            &commands,
                            json!({"kind":"online","value":peer_ready&&local_ready}),
                        );
                    }
                    Some("input" | "focus") if mine == "book" => alive.offer(&network, v),
                    Some("return") if mine == "mini" => alive.offer(&network, v),
                    Some("select") if v["side"] == mine => {
                        clip.select_at(v["op"] == "cut", v["baseline"].as_i64())
                    }
                    Some("paste") if v["side"] == mine => {
                        if let Some(token) = v["token"].as_u64() {
                            clip.paste(token)
                        }
                    }
                    Some("cancel") => {
                        if let Some(token) = v["token"].as_u64() {
                            clip.cancel_paste(token)
                        }
                    }
                    _ => {}
                },
                Ok(Event::Peer(v)) => {
                    last_peer = Instant::now();
                    match v["kind"].as_str() {
                        Some("ping") => {}
                        Some("ready") => {
                            peer_ready = v["ready"] == true;
                            alive.offer(
                                &commands,
                                json!({"kind":"online","value":local_ready&&peer_ready}),
                            );
                            if !peer_ready {
                                clip.cancel()
                            }
                            ui::status(if peer_ready && local_ready {
                                "已连接 · 键鼠与有线剪贴板就绪"
                            } else {
                                "已连接 · 正在等待输入权限或解锁"
                            });
                        }
                        Some("input" | "focus") if mine == "mini" => alive.offer(&commands, v),
                        Some("return") if mine == "book" => alive.offer(&commands, v),
                        Some("clipboard") => clip.peer(
                            serde_json::from_value(v["body"].clone()).map_err(io::Error::other)?,
                        ),
                        _ => return Err(err("unexpected peer control message")),
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
        Err(err("连接或输入进程已结束"))
    })();
    alive.stop();
    for s in sockets {
        let _ = s.shutdown(Shutdown::Both);
    }
    clip.disconnect();
    drop(commands);
    drop(network);
    drop(events);
    // Do not wait for a blocked helper pipe before reaping the child.
    drop(child);
    let _ = input_writer.join();
    let _ = input_reader.join();
    let _ = peer_reader.join();
    let _ = peer_writer.join();
    let _ = data_reader.join();
    result
}
#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;

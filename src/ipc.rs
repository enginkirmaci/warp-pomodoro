//! The door Warp Station (and a second launch) talks to: a token-authenticated
//! NDJSON server on `127.0.0.1`, exactly the family's framing. `ping` is
//! answered by the door thread itself; every state command relays to the UI
//! tick through `std::sync::mpsc` and is answered after the tick applies it, so
//! the wire never reports a state the UI has not taken.
//!
//! ```text
//! client → {"auth": "<token>"}        server → {"ok": true}
//! client → {"id": 7, "cmd": "start"}  server → {"id": 7, "ok": true, …snapshot}
//! ```

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read as _, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use warpui_kit_platform::door::{self, ANSWER_TIMEOUT, MAX_LINE, token_matches};

use crate::paths::AppPaths;

/// The pomodoro door's own protocol number. `door::PROTOCOL` stays warp-agent's
/// (and is a different number on purpose: the two vocabularies must not be
/// confused).
pub const PROTOCOL: u32 = 1;

/// How many door connections may be in flight at once.
///
/// Every accepted connection used to get its own detached thread, and each of
/// those can sit in a read for the kit's [`ANSWER_TIMEOUT`] (60 s) before it
/// gives up, so any same-user process could open sockets in a loop and walk the
/// app out of threads and file descriptors — a door is a feature, not a way to
/// take the timer down. The real clients are tiny and short-lived: Warp
/// Station's 1 Hz `status` poll and a second launch's `focus`, so eight leaves
/// room for a burst (a poll, a launch, their reconnects) with nothing near the
/// process's limits.
///
/// A connection over the cap is refused on the wire rather than queued: the
/// accept loop still owns the socket, so it sends the refusal frame itself and
/// closes, which is cheaper than a thread that would only have answered the
/// same way.
///
/// The throwaway connect `Drop` uses to wake a blocked accept is not exempt
/// either — with every slot taken it gets the refusal — which is why a clean
/// shutdown sends more than one.
pub const MAX_CONNECTIONS: usize = 8;

/// The largest unauthenticated line the door will read.
///
/// The handshake is `{"auth": "<64 hex chars>"}`, about 80 bytes; the kit's
/// 8 MiB [`MAX_LINE`] exists for prompts carried by warp-agent's door, and
/// honoring it before the token has been checked lets an unauthenticated peer
/// make the door buffer 8 MiB per connection — multiplied by the connection
/// cap. A frame that cannot hold a token is refused before a byte is trusted;
/// the authenticated path keeps [`MAX_LINE`] untouched.
pub const MAX_AUTH_LINE: usize = 4 * 1024;

/// The command vocabulary: the app owns it, Warp Station is the client.
pub mod cmd {
    pub const PING: &str = "ping";
    pub const STATUS: &str = "status";
    pub const START: &str = "start";
    pub const PAUSE: &str = "pause";
    pub const RESET: &str = "reset";
    pub const SKIP: &str = "skip";
    pub const FOCUS: &str = "focus";
}

/// The UI's answer to one door command.
pub type Reply = Sender<Result<Value, String>>;

/// The state the door answers `status` from without waking the UI.
///
/// `status` used to relay to the tick like the four verbs do, so its answer
/// waited for the next 250 ms frame. Warp Station gives up after 400 ms and
/// then reads the deliberately-stale `state.json`, so one slow frame made a
/// running timer read as "not running" — and Station's Start then launched
/// `--start`, which the live instance turns into `focus`, so the session
/// silently never began. The tick publishes here on every state edge, and the
/// door answers a poll from this snapshot, which is the same state it last
/// wrote: a poll costs the UI nothing and cannot be late.
pub type StatusSnapshot = Arc<Mutex<Option<Value>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    Status,
    Start,
    Pause,
    Reset,
    Skip,
    Focus,
}

impl CommandKind {
    /// Whether the command moves the timer, or only reports it. A door client
    /// polls `status` once a second while it looks at the timer, so a poll must
    /// not count as a change: it neither writes the snapshot nor repaints.
    pub fn changes_state(self) -> bool {
        matches!(
            self,
            CommandKind::Start | CommandKind::Pause | CommandKind::Reset | CommandKind::Skip
        )
    }
}

/// One command waiting for the UI tick. `ping` never gets here.
pub struct DoorCommand {
    pub kind: CommandKind,
    pub reply: Reply,
}

/// The bound door. Dropping it stops the accept loop and removes the endpoint
/// files this instance published (a newer instance's files are left alone).
pub struct Door {
    port: u16,
    token: String,
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    accept: Option<std::thread::JoinHandle<()>>,
    status: StatusSnapshot,
}

impl Door {
    /// Binds a loopback port and publishes port + token under `~/.warp/pomodoro`.
    pub fn start(commands: Sender<DoorCommand>, status: StatusSnapshot) -> anyhow::Result<Self> {
        Self::start_in(AppPaths::config_dir(), commands, status)
    }

    /// Test seam for [`Door::start`]: the door publishes into `dir` instead.
    pub fn start_in(
        dir: PathBuf,
        commands: Sender<DoorCommand>,
        status: StatusSnapshot,
    ) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let token = door::random_token();
        std::fs::create_dir_all(&dir)?;
        // token first: a reader that sees a port is entitled to its token. Both
        // files are written 0o600 on the temp file and renamed into place, so
        // a concurrent poll reads the old endpoint or the whole new one, never
        // a truncated number.
        let token_path = door::token_file_in(&dir);
        publish_endpoint(&token_path, &token)?;
        let port_path = door::port_file_in(&dir);
        publish_endpoint(&port_path, &format!("{port}\n"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let accept = std::thread::Builder::new()
            .name("pomodoro-door".into())
            .spawn({
                let stop = stop.clone();
                let token = token.clone();
                let status = status.clone();
                move || accept_loop(listener, token, commands, status, stop)
            })?;
        Ok(Self {
            port,
            token,
            dir,
            stop,
            accept: Some(accept),
            status,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// The handle the UI tick publishes its snapshot into: the door answers
    /// `status` from it, so a poll never waits for a frame.
    pub fn status_handle(&self) -> StatusSnapshot {
        self.status.clone()
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept with a throwaway connection, then join. The
        // connection is closed immediately, so its slot frees up straight away;
        // a second try covers the moment every slot is taken, where the first
        // one is answered with the busy frame at the top of the loop. A failed
        // connect leaves the accept parked, and the join then waits for the
        // listener to end with the process — the door's stop flag is checked
        // after each accept, not while one is blocked.
        let address = SocketAddr::from(([127, 0, 0, 1], self.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_millis(200));
        let _ = TcpStream::connect_timeout(&address, Duration::from_millis(200));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        unpublish(self);
    }
}

/// Publishes one endpoint file atomically: the 1 Hz `status` poll reads these
/// files while they are being replaced, and a truncate-then-write let it read
/// `"12"` from `"12345"` — a valid but wrong port. Temp + rename in the same
/// directory gives the reader either the old file or the whole new one.
///
/// The mode stays 0600 on the temp file, so neither the token nor the port
/// file is ever world-readable, not even between the write and a chmod.
fn publish_endpoint(path: &Path, value: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "endpoint".into());
    let tmp = dir.join(format!("{file_name}.{}.tmp", unique_suffix()));
    door::write_private(&tmp, value)?;
    door::restrict_perms(&tmp);
    if std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    // Windows refuses to rename over an existing file a reader holds open;
    // the old endpoint is worth less than the new one, so drop and retry once
    // (the same fallback the kit's `write_atomically` takes)
    if std::fs::remove_file(path).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    Err(std::io::Error::other(format!(
        "could not publish {}",
        path.display()
    )))
}

/// A suffix unique within the process: the door is one per process in the app,
/// but a probe binary runs several doors at once, and a shared temp name would
/// let two of them rename each other's bytes into place.
fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos:x}-{serial}", std::process::id())
}

/// The published endpoint, or None until this (or a newer) instance binds.
pub fn read_endpoint() -> Option<(u16, String)> {
    read_endpoint_in(&AppPaths::config_dir())
}

pub fn read_endpoint_in(dir: &Path) -> Option<(u16, String)> {
    door::read_endpoint_in(dir)
}

/// Clears the published endpoint when the files still point at this door.
pub fn unpublish(door: &Door) {
    let ours = |file: &Path, value: &str| {
        std::fs::read_to_string(file).is_ok_and(|current| current.trim() == value)
    };
    if ours(&door::port_file_in(&door.dir), &door.port.to_string()) {
        let _ = std::fs::remove_file(door::port_file_in(&door.dir));
    }
    if ours(&door::token_file_in(&door.dir), &door.token) {
        let _ = std::fs::remove_file(door::token_file_in(&door.dir));
    }
}

/// When a live instance owns the door, tell it to come forward and report true
/// so this launch can exit. Runs before logging and the kit bootstrap; stale
/// files simply fail to connect.
pub fn try_forward() -> bool {
    let Some((port, token)) = read_endpoint() else {
        return false;
    };
    let Ok(mut client) = Client::connect(port, Duration::from_secs(2)) else {
        return false;
    };
    if client.authenticate(&token).is_err() {
        return false;
    }
    // ping: the port could belong to some other loopback listener
    if client.request(cmd::PING).is_err() {
        return false;
    }
    client.request(cmd::FOCUS).is_ok()
}

/// A blocking door client: the handshake and one request line at a time.
pub struct Client {
    reader: BufReader<TcpStream>,
    next_id: u64,
}

impl Client {
    pub fn connect(port: u16, timeout: Duration) -> std::io::Result<Self> {
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self {
            reader: BufReader::new(stream),
            next_id: 1,
        })
    }

    /// Sends the token and waits for the welcome (or the refusal, and the
    /// connection is closed by the door).
    pub fn authenticate(&mut self, token: &str) -> Result<(), String> {
        self.send(&json!({"auth": token}))?;
        let answer = self.receive()?;
        if answer.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        Err(answer
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("auth refused")
            .to_string())
    }

    /// One request line; the answer frame comes back whole.
    pub fn request(&mut self, command: &str) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"id": id, "cmd": command}))?;
        let answer = self.receive()?;
        if answer.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(answer);
        }
        Err(answer
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the door refused the command")
            .to_string())
    }

    fn send(&mut self, value: &Value) -> Result<(), String> {
        let stream = self.reader.get_mut();
        stream
            .write_all(format!("{value}\n").as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|err| format!("write: {err}"))
    }

    fn receive(&mut self) -> Result<Value, String> {
        // the client reads answers (snapshots, ping replies): the kit's cap is
        // the one the server writes under
        let line = read_line(&mut self.reader, MAX_LINE)
            .map_err(|err| format!("read: {err}"))?
            .ok_or_else(|| "the door closed the connection".to_string())?;
        serde_json::from_str(&line).map_err(|err| format!("bad answer frame: {err}"))
    }
}

fn accept_loop(
    listener: TcpListener,
    token: String,
    commands: Sender<DoorCommand>,
    status: StatusSnapshot,
    stop: Arc<AtomicBool>,
) {
    let live = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else {
            break;
        };

        // Over the cap the accept loop still owns this socket, so it answers
        // the refusal here and never spawns: a thread that would only send the
        // same frame is exactly what the cap exists to stop paying for. The
        // `try_update` is the reservation itself, so two accepts racing for
        // the last slot cannot both win it.
        let reserved = live
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |live| {
                (live < MAX_CONNECTIONS).then_some(live + 1)
            })
            .is_ok();
        if !reserved {
            let _ = refuse_busy(stream);
            continue;
        }

        let token = token.clone();
        let commands = commands.clone();
        let status = status.clone();
        let stop = stop.clone();
        // the connection's own handle on the counter, released when it ends
        let held = live.clone();
        let spawned = std::thread::Builder::new()
            .name("pomodoro-door-conn".into())
            .spawn(move || {
                let answer = serve_connection(stream, &token, &commands, &status, &stop);
                // the slot is released before the log line, so a failure to
                // spawn later cannot leave the count short
                held.fetch_sub(1, Ordering::SeqCst);
                if let Err(err) = answer {
                    tracing::debug!("door connection ended: {err}");
                }
            });
        if spawned.is_err() {
            // the thread never ran, so it never released its slot
            live.fetch_sub(1, Ordering::SeqCst);
            tracing::debug!("door connection refused: the process cannot spawn another thread");
        }
    }
}

/// Answers a connection refused for load: one frame, then the socket closes.
/// A failure to write is not news — the peer may already be gone — so the
/// result is dropped.
fn refuse_busy(stream: TcpStream) -> std::io::Result<()> {
    let _ = stream.set_write_timeout(Some(ANSWER_TIMEOUT));
    let mut stream = stream;
    stream.write_all(format!("{}\n", json!({"ok": false, "error": "busy"})).as_bytes())?;
    stream.flush()
}

fn serve_connection(
    stream: TcpStream,
    token: &str,
    commands: &Sender<DoorCommand>,
    status: &StatusSnapshot,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    stream.set_write_timeout(Some(ANSWER_TIMEOUT))?;
    let mut reader = BufReader::new(stream);

    // auth handshake: one line, then the door stays NDJSON. This read runs
    // before the token is checked, so it takes the small cap, not the kit's.
    let Some(line) = read_line(&mut reader, MAX_AUTH_LINE)? else {
        return Ok(());
    };
    let authed = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|value| {
            value
                .get("auth")
                .and_then(Value::as_str)
                .map(|auth| token_matches(auth, token))
        })
        .unwrap_or(false);
    if !authed {
        return write_line(
            &mut reader,
            &json!({"ok": false, "error": "auth"}).to_string(),
        );
    }
    write_line(&mut reader, &json!({"ok": true}).to_string())?;

    while !stop.load(Ordering::SeqCst) {
        // authenticated from here on: the kit's frame cap applies, unchanged
        let Some(line) = read_line(&mut reader, MAX_LINE)? else {
            return Ok(());
        };
        if line.trim().is_empty() {
            continue;
        }
        let request = match serde_json::from_str::<Value>(&line) {
            Ok(value) => value,
            Err(err) => {
                write_line(
                    &mut reader,
                    &door::answer_frame(0, Err(format!("bad frame: {err}"))).to_string(),
                )?;
                continue;
            }
        };
        let Some(id) = request.get("id").and_then(Value::as_u64) else {
            write_line(
                &mut reader,
                &door::answer_frame(0, Err("missing id".into())).to_string(),
            )?;
            continue;
        };
        let name = request
            .get("cmd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let result = match name.as_str() {
            // ping is answered here, so liveness costs the UI tick nothing
            cmd::PING => Ok(json!({
                "protocol": PROTOCOL,
                "app": "warp-pomodoro",
                "version": crate::VERSION,
                "pid": std::process::id(),
            })),
            // answered here, from the tick's last published snapshot: a poll
            // must not wait for a frame, or Station's 400 ms budget turns one
            // slow frame into "the timer is not running"
            cmd::STATUS => Ok(status
                .lock()
                .ok()
                .and_then(|snapshot| snapshot.clone())
                .unwrap_or_else(|| json!({}))),
            cmd::START => relay(CommandKind::Start, commands),
            cmd::PAUSE => relay(CommandKind::Pause, commands),
            cmd::RESET => relay(CommandKind::Reset, commands),
            cmd::SKIP => relay(CommandKind::Skip, commands),
            cmd::FOCUS => relay(CommandKind::Focus, commands),
            other => Err(format!("unknown command: {other}")),
        };
        write_line(&mut reader, &door::answer_frame(id, result).to_string())?;
    }
    Ok(())
}

/// Hands one command to the UI tick and waits for its answer.
fn relay(kind: CommandKind, commands: &Sender<DoorCommand>) -> Result<Value, String> {
    let (reply, answer) = mpsc::channel();
    commands
        .send(DoorCommand { kind, reply })
        .map_err(|_| "the app is shutting down".to_string())?;
    match answer.recv_timeout(ANSWER_TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err("the app did not answer".into()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("the app is shutting down".into()),
    }
}

/// Reads one NDJSON line under `cap` bytes. None drops the connection (EOF, or
/// a line over the cap — a frame that big is a protocol error, not a command).
/// The cap is a parameter because the pre-auth read must not honor the kit's
/// 8 MiB [`MAX_LINE`]; see [`MAX_AUTH_LINE`].
fn read_line(reader: &mut BufReader<TcpStream>, cap: usize) -> std::io::Result<Option<String>> {
    let mut line = String::new();
    let read = reader.by_ref().take(cap as u64 + 1).read_line(&mut line)?;
    if read == 0 || line.len() > cap {
        return Ok(None);
    }
    Ok(Some(line))
}

fn write_line(reader: &mut BufReader<TcpStream>, line: &str) -> std::io::Result<()> {
    let stream = reader.get_mut();
    stream.write_all(format!("{line}\n").as_bytes())?;
    stream.flush()
}

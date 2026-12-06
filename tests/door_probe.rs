//! The door: auth is refused with a wrong token, `ping` is answered by the
//! door thread itself, and status/start/pause round-trip against the real
//! server with a fake UI tick applying each command to the timer. Each test
//! publishes into its own temp dir.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::Local;
use serde_json::{Value, json};
use warp_pomodoro::ipc::{self, Client, CommandKind, Door, DoorCommand};
use warp_pomodoro::settings::Settings;
use warp_pomodoro::timer::Timer;

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("warp-pomodoro-door-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn connect(door: &Door) -> Client {
    Client::connect(door.port(), Duration::from_secs(2)).expect("the door is listening")
}

/// The snapshot slot the window's tick publishes into. A test that drives the
/// fake tick fills it exactly as the real tick does, so `status` answers from
/// the same place it does in the app.
fn status_slot() -> ipc::StatusSnapshot {
    Arc::new(Mutex::new(None))
}

/// The state a poll sees before any edge has been written: the door answers
/// `status` from the slot, so a room with no snapshot answers `{}` rather than
/// waiting for the tick.
fn publish(timer: &Timer, status: &ipc::StatusSnapshot) {
    let snapshot = timer.snapshot(&[], Local::now());
    let value = serde_json::to_value(snapshot).expect("the snapshot serializes");
    if let Ok(mut slot) = status.lock() {
        *slot = Some(value);
    }
}

/// The window's between-edges publish: the running countdown's remainder moves
/// in the slot, and nothing else does. This is [`MainWindow::publish_remaining`]
/// at the wire's seam, without a window.
fn publish_remaining(timer: &Timer, status: &ipc::StatusSnapshot) {
    if let Ok(mut slot) = status.lock()
        && let Some(value) = slot.as_mut()
    {
        value["remaining_seconds"] = serde_json::json!(timer.remaining_seconds());
    }
}

/// A fake UI tick: owns the timer and answers each command with the snapshot,
/// exactly like the window's tick does.
fn fake_tick(
    commands: mpsc::Receiver<DoorCommand>,
    status: ipc::StatusSnapshot,
) -> JoinHandle<Timer> {
    // The first publish happens before this call returns, so a test that
    // starts the tick and then opens the door cannot lose the race with the
    // client: `Door::start_in` publishes `ipc.port` before spawning its accept
    // loop, and any `status` poll that beats the first publish reads the empty
    // `{}` a fresh slot answers.
    let ready = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let signal = ready.clone();
    let handle = std::thread::spawn(move || {
        let mut timer = Timer::new(&Settings::default());
        // the app publishes on every edge; a fresh tick has one edge already
        // behind it (the launch snapshot), so publish before serving
        publish(&timer, &status);
        {
            let (lock, condvar) = &*signal;
            if let Ok(mut done) = lock.lock() {
                *done = true;
                condvar.notify_all();
            }
        }
        while let Ok(command) = commands.recv() {
            match command.kind {
                CommandKind::Status => {}
                CommandKind::Start => timer.start(),
                CommandKind::Pause => timer.pause(),
                CommandKind::Reset => timer.reset(),
                CommandKind::Skip => timer.skip(),
                CommandKind::Focus => {
                    let _ = command.reply.send(Ok(json!({})));
                    continue;
                }
            }
            let snapshot = timer.snapshot(&[], Local::now());
            publish(&timer, &status);
            let _ = command.reply.send(Ok(
                serde_json::to_value(snapshot).expect("the snapshot serializes")
            ));
        }
        timer
    });
    // wait for the first publish, bounded so a broken tick fails the test
    // rather than hanging it
    let (lock, condvar) = &*ready;
    if let Ok(done) = lock.lock() {
        let _ = condvar.wait_timeout_while(done, std::time::Duration::from_secs(5), |published| {
            !*published
        });
    }
    handle
}

#[test]
fn a_wrong_token_is_refused_while_ping_is_answered_locally() {
    let dir = scratch_dir("auth");
    let (sender, _commands) = mpsc::channel();
    let status = status_slot();
    let door = Door::start_in(dir.clone(), sender, status).expect("the door binds");

    // the endpoint is published as the contract's pair
    assert_eq!(
        ipc::read_endpoint_in(&dir).map(|(port, _)| port),
        Some(door.port())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("ipc.token"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the token file is private");
    }

    // wrong token: refused, and the door closes the connection
    let mut refused = connect(&door);
    assert!(refused.authenticate("not-the-token").is_err());
    assert!(refused.request("ping").is_err());

    // right token: ping comes back from the door thread without the UI tick
    let mut client = connect(&door);
    client.authenticate(door.token()).expect("auth accepted");
    let pong = client.request("ping").expect("ping answered");
    assert_eq!(pong["protocol"], 1);
    assert_eq!(pong["app"], "warp-pomodoro");
    assert_eq!(pong["version"], env!("CARGO_PKG_VERSION"));
    assert!(pong["pid"].as_u64().unwrap() > 0);

    // an unknown command is refused by the door thread itself
    let err = client.request("dance").unwrap_err();
    assert!(err.contains("unknown command: dance"), "{err}");

    // dropping the door removes the endpoint it published
    drop(client);
    drop(door);
    assert!(ipc::read_endpoint_in(&dir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `status` must not wait for the UI tick. Warp Station gives up after 400 ms;
/// a poll that relayed to the 250 ms frame made one slow frame read as "the
/// timer is not running", and Station's Start then turned into a bare
/// `--start` that the live instance answers with `focus`, so the session
/// silently never began. Here there is no tick at all: the door must still
/// answer the state it last published, and it must answer it immediately.
#[test]
fn status_is_answered_without_waking_the_ui_tick() {
    let dir = scratch_dir("status-fast");
    // no fake tick: nothing is draining the command channel, so a relayed
    // `status` would block for ANSWER_TIMEOUT (60 s) and this test would hang
    let (sender, _commands) = mpsc::channel();
    let status = status_slot();
    let door = Door::start_in(dir.clone(), sender, status.clone()).expect("the door binds");

    let mut client = connect(&door);
    client.authenticate(door.token()).expect("auth accepted");

    // before any edge: an empty answer, not a block. The window publishes its
    // launch snapshot, so this only covers the seam where a door exists with
    // no publisher yet.
    let began = std::time::Instant::now();
    let empty: Value = client.request("status").expect("status answered");
    assert!(
        empty.get("phase").is_none(),
        "no snapshot yet means no state, got {empty}"
    );
    assert!(
        began.elapsed() < Duration::from_millis(200),
        "a poll must not wait for a frame: took {:?}",
        began.elapsed()
    );

    // once the tick has published an edge, the poll reads exactly that
    let mut timer = Timer::new(&Settings::default());
    timer.start();
    publish(&timer, &status);
    let began = std::time::Instant::now();
    let fresh: Value = client.request("status").expect("status answered");
    assert_eq!(fresh["phase"], "work");
    assert_eq!(fresh["remaining_seconds"], 1500);
    assert!(
        began.elapsed() < Duration::from_millis(200),
        "a published poll must answer from the slot: took {:?}",
        began.elapsed()
    );

    // The countdown running between two edges is exactly what made this slot
    // stale: the poll used to answer the edge's 1500 for the whole phase, so
    // Warp Station's live countdown never moved. A running timer moves the
    // remainder in the slot, and the answer must follow it — while the edge's
    // `updated_at` stays where it was, because the state file has not changed.
    let edge_stamp = fresh["updated_at"].clone();
    timer.advance(1, Local::now());
    publish_remaining(&timer, &status);
    let ticking: Value = client.request("status").expect("status answered");
    assert_eq!(
        ticking["remaining_seconds"], 1499,
        "the poll between two edges reports the live countdown, not the edge's frozen one"
    );
    assert!(
        ticking["remaining_seconds"].as_u64() < fresh["remaining_seconds"].as_u64(),
        "a second of running time is a smaller remainder on the wire"
    );
    assert_eq!(
        ticking["updated_at"], edge_stamp,
        "the live remainder is not a state change: `updated_at` stays the edge's stamp"
    );

    drop(client);
    drop(door);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn status_start_and_pause_round_trip_through_the_ui_tick() {
    let dir = scratch_dir("roundtrip");
    let (sender, commands) = mpsc::channel();
    let status = status_slot();
    // The tick starts BEFORE the door. `Door::start_in` publishes `ipc.port`
    // before it spawns its accept loop, so a client that connects the instant
    // the port appears can beat the first publish and read the empty `{}` a
    // fresh slot answers. Held here, one `status` read is enough to know the
    // first snapshot landed; after that the ordering is the app's own.
    let tick = fake_tick(commands, status.clone());
    let door = Door::start_in(dir.clone(), sender, status.clone()).expect("the door binds");

    let mut client = connect(&door);
    client.authenticate(door.token()).expect("auth accepted");

    let status: Value = client.request("status").expect("status answered");
    assert_eq!(status["phase"], "work");
    assert_eq!(status["running"], false);
    assert_eq!(status["remaining_seconds"], 1500);
    assert_eq!(status["phase_seconds"], 1500);
    assert_eq!(status["long_break_every"], 4);
    assert_eq!(status["completed_in_cycle"], 0);
    assert_eq!(status["today_work"], 0);
    assert_eq!(status["week_work"], 0);

    let started: Value = client.request("start").expect("start answered");
    assert_eq!(started["running"], true);
    let paused: Value = client.request("pause").expect("pause answered");
    assert_eq!(paused["running"], false);

    // focus is the second launch's verb: it answers an empty payload
    let focused: Value = client.request("focus").expect("focus answered");
    assert_eq!(focused["ok"], true);
    assert!(focused.get("phase").is_none());

    let skipped = client.request("skip").expect("skip answered");
    assert_eq!(skipped["phase"], "short_break");

    drop(client);
    drop(door);
    // the fake tick ends with the last sender gone
    let _ = tick.join();
    assert!(ipc::read_endpoint_in(&dir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits until the door can authenticate a connection again, i.e. until the
/// connection dropped above has actually released its slot. Closing a socket
/// is not the same event as the server thread leaving `serve_connection`, and
/// with other probe tests running in parallel the freed slot can stay taken
/// for a moment after its client is gone — so the retry is bounded by the
/// door's own answer timeout rather than by a fixed sleep.
fn wait_for_slot(door: &Door) -> Client {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(mut client) = Client::connect(door.port(), Duration::from_millis(200))
            && client.authenticate(door.token()).is_ok()
        {
            return client;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the door took a released slot back within ten seconds"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The door's connection cap: sockets parked past `MAX_CONNECTIONS` are refused
/// on the wire instead of each getting a thread that waits out the 60 s answer
/// timeout. Without the cap this test would hang the door on the ninth
/// connection and never answer at all.
#[test]
fn a_flood_of_connections_is_refused_rather_than_threaded() {
    let dir = scratch_dir("flood");
    let (sender, _commands) = mpsc::channel();
    let status = status_slot();
    let door = Door::start_in(dir.clone(), sender, status).expect("the door binds");

    // Park exactly the cap's worth of authenticated-but-idle connections: each
    // is one live slot, since a served connection holds its thread until the
    // socket closes.
    let mut parked = Vec::new();
    for _ in 0..ipc::MAX_CONNECTIONS {
        let mut client = connect(&door);
        client.authenticate(door.token()).expect("auth accepted");
        parked.push(client);
    }

    // The next connection is over the cap: it must be told so, promptly, and
    // closed — not left waiting for a thread that will not come.
    let began = std::time::Instant::now();
    let mut over = connect(&door);
    let answer = over
        .request("ping")
        .expect_err("a connection over the cap is refused, not served");
    assert!(
        answer.contains("busy") || answer.contains("closed"),
        "the refusal names the reason or the close: {answer}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "a refusal is prompt, not a 60 s park: took {:?}",
        began.elapsed()
    );

    // Releasing one slot lets the door serve again: the cap is a bound, not a
    // one-way fuse. The freed slot is the server's to give back, so wait for it
    // rather than assuming `drop` closed it in time.
    parked.pop();
    let mut after = wait_for_slot(&door);
    let pong = after.request("ping").expect("a freed slot is served");
    assert_eq!(pong["app"], "warp-pomodoro");

    drop(after);
    drop(parked);
    drop(door);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `Door::drop` must wake a blocked `accept` and join, even with the connection
/// cap saturated: the throwaway connect that wakes it can itself be refused,
/// and a join that never returns would hang every clean shutdown. The door is
/// dropped on a helper thread so a hang is a failed assert, not a hung suite.
#[test]
fn a_saturated_door_still_shuts_down_and_joins() {
    let dir = scratch_dir("shutdown");
    let (sender, _commands) = mpsc::channel();
    let status = status_slot();
    let door = Door::start_in(dir.clone(), sender, status).expect("the door binds");

    // fill every slot with a connection that authenticates and then sits idle
    let mut parked = Vec::new();
    for _ in 0..ipc::MAX_CONNECTIONS {
        let mut client = connect(&door);
        client.authenticate(door.token()).expect("auth accepted");
        parked.push(client);
    }

    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        drop(door);
        let _ = done.send(());
    });
    finished
        .recv_timeout(Duration::from_secs(10))
        .expect("a saturated door still wakes its accept and joins");

    drop(parked);
    assert!(
        ipc::read_endpoint_in(&dir).is_none(),
        "the endpoint is unpublished on the way out"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

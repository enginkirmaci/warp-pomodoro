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
    std::thread::spawn(move || {
        let mut timer = Timer::new(&Settings::default());
        // the app publishes on every edge; a fresh tick has one edge already
        // behind it (the launch snapshot), so publish before serving
        publish(&timer, &status);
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
    })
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
    let door = Door::start_in(dir.clone(), sender, status.clone()).expect("the door binds");
    let tick = fake_tick(commands, status.clone());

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

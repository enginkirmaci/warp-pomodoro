//! The door's live countdown: a `status` poll between two edges must report the
//! remainder the window is showing, not the one frozen at the last edge.
//!
//! This is the regression the app shipped with. The window published its
//! snapshot only inside `if mutations`, so for the whole length of a phase a
//! poll answered the start value; Warp Station formats `remaining_seconds`
//! verbatim, so its countdown never moved and the app's own README was wrong
//! about what the door answers. The probe drives the real window's tick (on the
//! test scheduler's clock, so a second is free) and reads the door over the
//! wire, which is the path Station takes.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Local;
use gpui::{Entity, Modifiers, Point, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;
use warp_pomodoro::ipc::{self, Client};
use warp_pomodoro::ui::window::{Launch, MainWindow};

/// One scratch HOME per binary: `HOME` is process-wide, so every probe in this
/// file takes turns and each starts from its own empty folder.
fn scratch_home() -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    let turn = LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let home = HOME.get_or_init(|| {
        std::env::temp_dir().join(format!("warp-pomodoro-edge-probe-{}", std::process::id()))
    });
    let _ = std::fs::remove_dir_all(home);
    std::fs::create_dir_all(home.join(".warp/pomodoro")).unwrap();
    // SAFETY: set under the lock, before this probe opens a window or door
    unsafe {
        std::env::set_var("HOME", home);
        std::env::set_var("USERPROFILE", home);
    }
    (home.clone(), turn)
}

fn config_dir(home: &std::path::Path) -> PathBuf {
    home.join(".warp/pomodoro")
}

/// Writes the settings file before the window opens, so a probe runs a short
/// phase instead of clicking the steppers down from 25 minutes.
fn write_settings(home: &std::path::Path, work_minutes: u32) {
    let settings = warp_pomodoro::settings::Settings {
        work_minutes,
        // a probe crosses a phase end on purpose: no toast and no chime
        desktop_notifications: false,
        sound_enabled: false,
        ..Default::default()
    };
    let mut value = serde_json::to_value(&settings).unwrap();
    value["schema_version"] = serde_json::json!(1);
    std::fs::write(
        config_dir(home).join("settings.json"),
        serde_json::to_string_pretty(&value).unwrap(),
    )
    .unwrap();
}

/// The door the open window published, connected and authenticated: exactly the
/// route Warp Station takes.
fn client(home: &std::path::Path) -> Client {
    let (port, token) =
        ipc::read_endpoint_in(&config_dir(home)).expect("the window publishes its door");
    let mut client = Client::connect(port, Duration::from_secs(2)).expect("the door is listening");
    client.authenticate(&token).expect("auth accepted");
    client
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| drop(window.draw(cx)));
    cx.run_until_parked();
}

/// Opens the real window and returns its context beside the entity, so a probe
/// can read the window's own state as well as the door's answer.
fn open_window(cx: &mut TestAppContext) -> (VisualTestContext, Entity<MainWindow>) {
    cx.update(gpui_kit::init);
    cx.update(warp_pomodoro::theme::apply_kit_theme);
    let handle = cx.open_window(size(px(760.), px(720.)), |window, cx| {
        MainWindow::new(Launch::default(), window, cx)
    });
    let view = handle
        .root(cx)
        .expect("the window's root is the app's window");
    let mut cx = VisualTestContext::from_window(handle.into(), cx);
    cx.run_until_parked();
    draw(&mut cx);
    (cx, view)
}

fn open_started_window(cx: &mut TestAppContext) -> (VisualTestContext, Entity<MainWindow>) {
    cx.update(gpui_kit::init);
    cx.update(warp_pomodoro::theme::apply_kit_theme);
    let handle = cx.open_window(size(px(760.), px(720.)), |window, cx| {
        MainWindow::new(Launch { start: true }, window, cx)
    });
    let view = handle
        .root(cx)
        .expect("the window's root is the app's window");
    let mut cx = VisualTestContext::from_window(handle.into(), cx);
    cx.run_until_parked();
    draw(&mut cx);
    (cx, view)
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} missing from the frame"));
    let center = Point {
        x: bounds.origin.x + bounds.size.width / 2.,
        y: bounds.origin.y + bounds.size.height / 2.,
    };
    cx.simulate_click(center, Modifiers::default());
    cx.run_until_parked();
    draw(cx);
}

/// The window's tick parks on a background timer, and the test scheduler only
/// delivers it when its clock is advanced: this is the "wait a second" of the
/// real app, without the wait.
fn tick(cx: &mut VisualTestContext, by: Duration) {
    cx.cx.executor().advance_clock(by);
    cx.run_until_parked();
    draw(cx);
}

fn status(client: &mut Client) -> Value {
    client.request("status").expect("status answered")
}

/// Finding A: a poll between two edges must move with the countdown, and the
/// snapshot's `updated_at` must stay the edge's stamp rather than becoming a
/// heartbeat.
#[gpui::test]
fn a_status_poll_between_edges_reports_the_live_countdown(cx: &mut TestAppContext) {
    let (home, _turn) = scratch_home();
    let (mut cx, _view) = open_window(cx);
    let mut client = client(&home);

    // Start is a real edge: it writes the snapshot and republishes the slot
    click(&mut cx, "timer-start");
    let edge = status(&mut client);
    assert_eq!(
        edge["running"], true,
        "a click is an edge the poll must see"
    );
    let started_at: String = edge["updated_at"].as_str().expect("the edge stamp").into();

    tick(&mut cx, Duration::from_millis(1500));
    let after = status(&mut client);
    assert_eq!(after["running"], true, "the timer is still running");
    assert!(
        after["remaining_seconds"].as_u64().unwrap() < edge["remaining_seconds"].as_u64().unwrap(),
        "a poll after a second must report a smaller remainder, not the edge's frozen one: \
         edge {} -> poll {}",
        edge["remaining_seconds"],
        after["remaining_seconds"]
    );
    assert_eq!(
        after["updated_at"], started_at,
        "the live remainder is the field's own heartbeat: `updated_at` stamps the edge, and \
         moving it on every poll would report a state change the state file never saw"
    );

    // nothing else moved: the phase, the cycle and the counts stay the edge's
    for field in [
        "phase",
        "phase_seconds",
        "long_break_every",
        "completed_in_cycle",
        "today_work",
        "week_work",
    ] {
        assert_eq!(after[field], edge[field], "{field} belongs to the edge");
    }

    // and a poll is still the slot's answer, never a wait for a frame
    let began = std::time::Instant::now();
    let _ = status(&mut client);
    assert!(
        began.elapsed() < Duration::from_millis(200),
        "a poll must answer from the slot: took {:?}",
        began.elapsed()
    );
}

/// Finding E(1): no probe ever drove a phase end. A one-minute phase, a start
/// and a simulated minute must cross the boundary for real — the door's answer
/// moves on, a history row lands with its own instants, and the break that
/// follows obeys the auto-start switch.
#[gpui::test]
fn a_started_phase_runs_out_and_leaves_a_history_row(cx: &mut TestAppContext) {
    let (home, _turn) = scratch_home();
    write_settings(&home, 1);
    let (mut cx, _view) = open_window(cx);
    let mut client = client(&home);

    click(&mut cx, "timer-start");
    let started = status(&mut client);
    assert_eq!(started["running"], true);
    assert_eq!(started["phase"], "work");
    assert_eq!(started["phase_seconds"], 60, "the one-minute work phase");

    // cross the boundary the tick reaches a minute later
    tick(&mut cx, Duration::from_secs(61));
    let after = status(&mut client);
    assert_eq!(
        after["phase"], "short_break",
        "the work phase completed and the break began"
    );
    assert_eq!(after["completed_in_cycle"], 1);
    assert_eq!(
        after["running"], true,
        "auto_start_breaks is on by default, so the break runs by itself"
    );
    // `updated_at` is the wall clock, second precision: the simulated minute
    // moved the stub's monotonic clock and not the real one, so the two edges
    // here can share a stamp. The edge itself is the phase moving on, asserted
    // above; that a *poll* leaves the stamp alone is finding A's probe.

    // the history row landed on disk, spanning the whole work phase
    let history: Value = serde_json::from_str(
        &std::fs::read_to_string(config_dir(&home).join("history.json")).unwrap(),
    )
    .unwrap();
    let sessions = history["sessions"].as_array().expect("the sessions array");
    assert_eq!(sessions.len(), 1, "one completed phase, one row");
    assert_eq!(sessions[0]["kind"], "work");
    assert_eq!(sessions[0]["seconds"], 60);
    let ended_at: chrono::DateTime<Local> =
        sessions[0]["ended_at"].as_str().unwrap().parse().unwrap();
    let row_started_at: chrono::DateTime<Local> =
        sessions[0]["started_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        ended_at - row_started_at,
        chrono::Duration::seconds(60),
        "the row spans the phase's full length, not the tick that noticed it"
    );
    assert_eq!(
        &sessions[0]["ended_at"].as_str().unwrap()[..10],
        &Local::now().date_naive().to_string()[..],
        "the row is dated the day it ended on"
    );
    assert_eq!(
        after["today_work"], 1,
        "the edge recount credits the day with the session"
    );

    // a pause is an edge again: the countdown stops moving in the answer
    click(&mut cx, "timer-pause");
    let paused = status(&mut client);
    assert_eq!(paused["running"], false);
    tick(&mut cx, Duration::from_secs(2));
    assert_eq!(
        status(&mut client)["remaining_seconds"],
        paused["remaining_seconds"],
        "a paused timer's remainder is the edge's, and the tick must not move it"
    );
}

/// Finding E(2): `--start` is the launch Warp Station uses when the app is
/// down, and nothing tested it. The window must open on a running session —
/// and the bare launch must still open paused.
#[gpui::test]
fn a_start_launch_opens_on_a_running_session(cx: &mut TestAppContext) {
    let (home, _turn) = scratch_home();
    // the bare launch is the control, and the probe above starts its window by
    // hand: `--start` is the one launch that opens a session already running
    let (bare_cx, _bare_view) = open_window(cx);
    let mut bare_client = client(&home);
    assert_eq!(
        status(&mut bare_client)["running"],
        false,
        "a bare launch opens paused"
    );
    drop(bare_client);
    drop(bare_cx);

    // the same folder, opened with the flag
    std::fs::remove_dir_all(config_dir(&home)).unwrap();
    std::fs::create_dir_all(config_dir(&home)).unwrap();
    let (_started_cx, _started_view) = open_started_window(cx);
    let mut started_client = client(&home);
    let started = status(&mut started_client);
    assert_eq!(
        started["running"], true,
        "--start is an edge the door answers"
    );
    assert_eq!(started["phase"], "work", "a work session, not a break");
    assert!(
        started["remaining_seconds"].as_u64().unwrap() <= 1500,
        "--start does not restart the phase's length"
    );
}

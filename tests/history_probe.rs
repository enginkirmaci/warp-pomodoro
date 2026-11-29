//! The history cap, through the public surface and the real file: 500
//! completed work sessions are kept, the oldest are the ones dropped, and the
//! cap is enforced when the file is read as well as when a session is recorded
//! — an over-long file (an older build, a hand edit) cannot survive a launch.
//!
//! Its own process, like the other probes: one scratch HOME for the binary.

use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::Local;
use warp_pomodoro::history::{History, MAX_WORK_SESSIONS, Session};
use warp_pomodoro::timer::Phase;

fn scratch_home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = std::env::temp_dir().join(format!(
            "warp-pomodoro-history-probe-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".warp/pomodoro")).unwrap();
        // SAFETY: set once, before the history file is read or written
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
        }
        home
    })
}

fn history_path(home: &std::path::Path) -> PathBuf {
    home.join(".warp/pomodoro/history.json")
}

/// `count` completed work sessions, oldest first, a day apart so the oldest is
/// identifiable by its date.
fn work_sessions(count: usize) -> Vec<Session> {
    let start = Local::now() - chrono::Duration::days(count as i64);
    (0..count)
        .map(|index| {
            Session::completed(
                Phase::Work,
                start + chrono::Duration::days(index as i64),
                1500,
            )
        })
        .collect()
}

fn work_count(history: &History) -> usize {
    history
        .sessions
        .iter()
        .filter(|session| session.kind == Phase::Work)
        .count()
}

#[test]
fn the_last_five_hundred_work_sessions_are_kept_oldest_dropped() {
    let home = scratch_home();
    let path = history_path(home);

    // an over-long file, as an older build (or a hand edit) would leave it
    let over_long = MAX_WORK_SESSIONS + 25;
    let sessions = work_sessions(over_long);
    let document = serde_json::json!({
        "schema_version": 1,
        "sessions": sessions,
    });
    std::fs::write(&path, serde_json::to_string_pretty(&document).unwrap()).unwrap();

    // read: the cap is enforced on load, not only on the next record
    let loaded = History::load();
    assert_eq!(
        work_count(&loaded),
        MAX_WORK_SESSIONS,
        "an over-long history file is capped when it is read"
    );
    let oldest_kept = &sessions[over_long - MAX_WORK_SESSIONS];
    assert_eq!(
        loaded.sessions.first().map(|session| &session.ended_at),
        Some(&oldest_kept.ended_at),
        "the sessions dropped are the oldest ones"
    );
    assert_eq!(
        loaded.sessions.last().map(|session| &session.ended_at),
        sessions.last().map(|session| &session.ended_at),
        "the newest session is never the one dropped"
    );

    // write: the next completion keeps the cap and still drops the oldest
    let mut history = loaded;
    history.record(Phase::Work, Local::now(), 1500);
    assert_eq!(
        work_count(&history),
        MAX_WORK_SESSIONS,
        "recording one more session keeps the cap at 500"
    );
    history.save();

    // and the file on disk is the capped one when it is read back
    let reread = History::load();
    assert_eq!(work_count(&reread), MAX_WORK_SESSIONS);
    assert_eq!(
        reread.sessions.first().map(|session| &session.ended_at),
        Some(&sessions[over_long - MAX_WORK_SESSIONS + 1].ended_at),
        "the second-oldest session went when the newest arrived"
    );

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["schema_version"], 1);
    assert_eq!(
        saved["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|session| session["kind"] == "work")
            .count(),
        MAX_WORK_SESSIONS
    );
}

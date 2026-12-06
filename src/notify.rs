//! Desktop notifications for a phase end: the family's one entry point, with
//! this app's words.
//!
//! The platform half lives in `warpui_kit_platform::desktop_notify` — the
//! `notify-send` spawner, the WinRT toast and the missing-daemon handling
//! existed here as a second copy of it, which is the shape the suite keeps
//! collapsing. What stays in this app is [`phase_summary`]: the one line a
//! finished phase says.
//!
//! There is no focus gate here, deliberately. A Pomodoro's whole point is that
//! the phase end reaches a person who is working in another window, and the
//! app's own `desktop_notifications` switch is the only gate it asks for — so
//! this module builds the notice directly instead of asking
//! `desktop_notify::wants_desktop`, whose "only when unfocused" default would
//! silently drop every notice this timer exists to send.

use warpui_kit_platform::desktop_notify::{self, DesktopNotice, Severity};

use crate::timer::Phase;

/// The app's name on the daemon's history line.
const APP_NAME: &str = "Warp Pomodoro";

/// The one-line title and body of a phase-end notice.
pub fn phase_summary(ended: Phase, next: Phase) -> (&'static str, String) {
    match ended {
        Phase::Work => (
            "Work session complete",
            match next {
                Phase::LongBreak => "A long break is next.".to_string(),
                _ => "A short break is next.".to_string(),
            },
        ),
        Phase::ShortBreak | Phase::LongBreak => ("Break over", "Back to work.".to_string()),
    }
}

/// Relays one phase end to the desktop; the settings gate is the caller's.
pub fn phase_ended(ended: Phase, next: Phase) {
    let (summary, body) = phase_summary(ended, next);
    let notice = DesktopNotice {
        severity: Severity::Info,
        summary: format!("{APP_NAME}: {summary}"),
        body,
    };
    if let Err(err) = desktop_notify::publish(&notice) {
        tracing::warn!("desktop notification failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_work_session_names_the_break_that_follows() {
        assert_eq!(
            phase_summary(Phase::Work, Phase::ShortBreak),
            ("Work session complete", "A short break is next.".into())
        );
        assert_eq!(
            phase_summary(Phase::Work, Phase::LongBreak),
            ("Work session complete", "A long break is next.".into())
        );
    }

    #[test]
    fn a_finished_break_sends_the_user_back_to_work() {
        assert_eq!(
            phase_summary(Phase::ShortBreak, Phase::Work),
            ("Break over", "Back to work.".into())
        );
        assert_eq!(
            phase_summary(Phase::LongBreak, Phase::Work),
            ("Break over", "Back to work.".into())
        );
    }
}

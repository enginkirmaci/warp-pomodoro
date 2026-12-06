//! Always-on-top for the mini card, best effort per platform.
//!
//! Wayland has no protocol through which a normal window can ask to stay above
//! others, so the intent is applied where the platform allows it:
//!
//! - **Windows:** `SetWindowPos(HWND_TOPMOST)` on the window's own HWND, a real
//!   topmost window; the call is a single in-process message, so it stays on
//!   the UI thread.
//! - **Linux/Hyprland:** the compositor's own IPC. The mini card is asked to
//!   float (so the layout cannot tile it) and then, when the pin is on, to
//!   pin (visible on every workspace, above the tiled ones). The address comes
//!   from `hyprctl -j clients` matched by this process id and window class, so
//!   no other window is ever touched. On a Hyprland too old for the Lua
//!   dispatchers, the classic `setfloating`/`settiled` take no target at all;
//!   the fallback therefore reads `activewindow` and refuses unless the focused
//!   window is the one this app asked about. A float that did not happen is
//!   recoverable; a window the app floated by mistake is not.
//! - **macOS / other compositors:** the intent is stored in the settings and
//!   reported unsupported; the card still works, it just cannot stay above.
//!
//! Nothing here aborts the app: every failure is a `false` answer and a log
//! line. On Linux the whole exchange — one `clients` read, the float/pin
//! dispatches and the mode's box — runs on a worker thread: up to six spawned
//! `hyprctl` processes per mode switch used to sit inside the frame (and inside
//! the door's 400 ms answer budget), so the UI now only posts an [`Intent`]
//! and reads the platform's last [`Answer`] on the tick. One request covers a
//! whole switch, so the worker needs one `clients` read for it.

use std::sync::{Arc, Mutex};

use gpui::Window;

/// The window class the compositor sees (the GPUI `app_id`).
pub const APP_ID: &str = "warp-pomodoro";

/// One user action's platform intent: the mode's float/pin state and, after a
/// mode switch, the box the window should have. Both halves share the one
/// `clients` read, so a switch is a single compositor round trip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Intent {
    pub mini: bool,
    pub on_top: bool,
    pub resize: Option<(f32, f32)>,
}

impl Intent {
    /// Whether this intent asks the card to stay above the others.
    fn wants_pin(self) -> bool {
        self.mini && self.on_top
    }
}

/// What the platform last said about always-on-top.
///
/// `honoured` is `None` until the first intent has been answered (or the
/// window is not listed yet); `Some(false)` means the pin was asked for and
/// the platform refused it — the one value the Settings hint and the card's
/// pin both read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub honoured: Option<bool>,
}

/// The window's route to the platform: a worker thread on Hyprland, direct
/// calls where the answer is in-process.
pub struct Shell {
    answer: Arc<Mutex<Answer>>,
    #[cfg(target_os = "linux")]
    tx: std::sync::mpsc::Sender<Intent>,
}

impl Shell {
    /// Starts the platform worker (one per window; it exits when the window
    /// drops the shell).
    pub fn start() -> Self {
        let answer = Arc::new(Mutex::new(Answer::default()));
        #[cfg(target_os = "linux")]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let worker_answer = answer.clone();
            if let Err(err) = std::thread::Builder::new()
                .name("pomodoro-topmost".into())
                .spawn(move || hyprland::work(rx, worker_answer))
            {
                // no worker means no answer ever arrives: the intent is still
                // stored in the settings, and no surface claims the pin held
                tracing::warn!("the compositor worker could not start: {err}");
            }
            Self { answer, tx }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self { answer }
        }
    }

    /// Hands one intent to the platform. On Linux this is an enqueue: the UI
    /// thread never spawns `hyprctl`, so a mode switch cannot stall the frame.
    pub fn apply(&self, window: &Window, intent: Intent) {
        #[cfg(target_os = "linux")]
        {
            let _ = window;
            if self.tx.send(intent).is_err() {
                tracing::debug!("the compositor worker is gone; the pin is only stored");
            }
        }

        #[cfg(windows)]
        {
            // the full window has no pin intent: `wants_pin` is false there and
            // this drops the topmost flag, so a full window is never left above
            // the others by a setting that belongs to the card. The capability
            // is intrinsic here, so the answer stands in either mode.
            let topmost_ok = if intent.wants_pin() {
                windows_topmost(window, true)
            } else {
                windows_topmost(window, false);
                true
            };
            if let Some((width, height)) = intent.resize {
                windows_resize(window, width, height);
            }
            self.record(Answer {
                honoured: Some(topmost_ok),
            });
        }

        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = window;
            // the intent is storage only: no platform here can pin a normal
            // window, so a pin the user wants is never honoured — in either
            // mode, because the capability does not depend on the mode. With
            // the pin switched off there is nothing to refuse.
            self.record(Answer {
                honoured: Some(!intent.on_top),
            });
        }
    }

    /// The platform's last answer; the caller compares it with what it showed
    /// last and repaints only on a change.
    pub fn answer(&self) -> Answer {
        self.answer.lock().map(|answer| *answer).unwrap_or_default()
    }

    #[cfg(not(target_os = "linux"))]
    fn record(&self, next: Answer) {
        record(&self.answer, next);
    }
}

/// Stores an answer, logging only when it moves: the worker answers a switch
/// at a time and the tick reads the slot far more often.
fn record(slot: &Mutex<Answer>, next: Answer) {
    let Ok(mut current) = slot.lock() else {
        return;
    };
    if *current == next {
        return;
    }
    tracing::debug!("always-on-top is {:?} on this compositor", next.honoured);
    *current = next;
}

#[cfg(windows)]
fn windows_resize(window: &Window, width: f32, height: f32) {
    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
    };

    let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);
    // `SetWindowPos` takes physical pixels; the app works in logical ones
    let scale = window.scale_factor();
    let (cx, cy) = (
        (width * scale).round() as i32,
        (height * scale).round() as i32,
    );
    // SAFETY: the HWND comes from GPUI's own window handle and stays valid for
    // the window's lifetime; the size is the mode's own box and no message is
    // pumped by this call.
    match unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            cx,
            cy,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } {
        Ok(()) => {}
        Err(err) => {
            tracing::info!("the window could not be sized for the mode: {err}");
        }
    }
}

#[cfg(windows)]
fn windows_topmost(window: &Window, on_top: bool) -> bool {
    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };

    // `Window` has an inherent `window_handle()` of GPUI's own; the native one
    // comes from the trait, called explicitly.
    let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return false;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);
    let insert_after = if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
    // SAFETY: the HWND comes from GPUI's own window handle and stays valid for
    // the window's lifetime; no message is pumped by this call.
    match unsafe {
        SetWindowPos(
            hwnd,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    } {
        Ok(()) => true,
        Err(err) => {
            tracing::info!("always-on-top could not be set: {err}");
            false
        }
    }
}

#[cfg(target_os = "linux")]
mod hyprland {
    use serde_json::Value;
    use std::process::Command;
    use std::sync::mpsc::Receiver;
    use std::sync::{Arc, Mutex};

    use super::{Answer, Intent, record};

    /// The worker: one intent at a time, one `clients` read per intent. Two
    /// enqueues that are already waiting are folded into one, so a toggle
    /// followed by a switch does not pay for two reads.
    pub fn work(rx: Receiver<Intent>, answer: Arc<Mutex<Answer>>) {
        while let Ok(first) = rx.recv() {
            let mut intent = first;
            while let Ok(next) = rx.try_recv() {
                intent = merged(intent, next);
            }
            run(intent, &answer);
        }
    }

    /// A newer intent wins both states; a box it does not carry keeps the one
    /// already waiting, since a toggle and a switch can land back to back.
    fn merged(older: Intent, newer: Intent) -> Intent {
        Intent {
            mini: newer.mini,
            on_top: newer.on_top,
            resize: newer.resize.or(older.resize),
        }
    }

    /// Applies one intent with the fewest compositor calls it needs.
    fn run(intent: Intent, answer: &Mutex<Answer>) {
        let Some(clients) = run_cmd(&["-j", "clients"]) else {
            // `hyprctl` missing or failing is proof this session cannot pin a
            // normal window — but only the card asks for a pin, so only the
            // card's intent publishes a verdict. The full window has no pin
            // intent, and answering "held" there was the lie this fixes.
            if intent.mini {
                record(
                    answer,
                    Answer {
                        honoured: Some(false),
                    },
                );
            }
            return;
        };
        let Some((address, floating, pinned)) = own_window(&clients) else {
            // not listed yet: no news. Keeping the last answer is what stops a
            // surface from claiming a refusal before the compositor has seen
            // the window at all.
            return;
        };

        let mut ok = true;
        if intent.mini != floating {
            ok &= set_float(&address, intent.mini);
        }
        if intent.wants_pin() != pinned {
            ok &= toggle_pin(&address);
        }
        if let Some((width, height)) = intent.resize {
            resize_window(&address, width, height);
        }
        // Only the card asks for a pin; leaving it (or any full-window intent)
        // keeps the last real verdict, so the Settings hint cannot flip to
        // "supported" just because the window is not a card at the moment.
        if intent.mini {
            record(
                answer,
                Answer {
                    honoured: Some(!intent.wants_pin() || ok),
                },
            );
        }
    }

    /// Asks Hyprland to size this window exactly. The dispatcher takes the
    /// target size; the address keeps it on this process's window only.
    fn resize_window(address: &str, width: f32, height: f32) {
        let lua = format!(
            "hl.dispatch(hl.dsp.window.resize({{ x = {:.0}, y = {:.0}, window = \"address:{address}\" }}))",
            width.max(1.),
            height.max(1.)
        );
        let ok = run_cmd(&["eval", &lua]).is_some();
        tracing::debug!("compositor resize to {width}x{height} on {address}: {ok}");
    }

    /// This process's window as the compositor sees it: its address and the
    /// two states the intent depends on.
    fn own_window(json: &str) -> Option<(String, bool, bool)> {
        let pid = i64::from(std::process::id());
        let clients: Value = serde_json::from_str(json).ok()?;
        let window = clients.as_array()?.iter().find(|window| {
            window.get("pid").and_then(Value::as_i64) == Some(pid)
                && window.get("class").and_then(Value::as_str) == Some(super::APP_ID)
        })?;
        Some((
            window.get("address")?.as_str()?.to_string(),
            window
                .get("floating")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            window
                .get("pinned")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ))
    }

    /// Floats exactly this window, or returns it to the layout. The Hyprland
    /// builds here speak the Lua dispatchers (`hl.dsp.window.float`); a stock
    /// build rejects that and the classic `setfloating`/`settiled` takes over.
    /// Those take no target: they act on whatever is focused, so the fallback
    /// reads `activewindow` and refuses unless the focused window is the one
    /// asked for. Refusing costs a float that did not happen — recoverable and
    /// visible — while acting on the wrong window floats a surface the caller
    /// never named, which the user has no reason to connect to this app.
    fn set_float(address: &str, float: bool) -> bool {
        let action = if float { "set" } else { "unset" };
        let lua = format!(
            "hl.dispatch(hl.dsp.window.float({{ action = \"{action}\", window = \"address:{address}\" }}))"
        );
        if run_cmd(&["eval", &lua]).is_some() {
            return true;
        }
        tracing::debug!("Lua float dispatcher unavailable; trying the classic one");
        let Some(focused) = focused_address() else {
            tracing::debug!("the focused window is unknown; refusing a classic float on {address}");
            return false;
        };
        if focused != address {
            tracing::debug!(
                "the focused window is {focused}, not {address}; refusing a classic float that would move the wrong one"
            );
            return false;
        }
        let classic = if float { "setfloating" } else { "settiled" };
        run_cmd(&["dispatch", classic]).is_some()
    }

    /// The focused window's address, from `hyprctl -j activewindow`. `None` when
    /// `hyprctl` is missing or fails, when no window has focus (an empty
    /// workspace answers `{}`), or when the answer carries no address — every
    /// one of which means "not provably this window", and so no classic float.
    fn focused_address() -> Option<String> {
        let json = run_cmd(&["-j", "activewindow"])?;
        active_address(&json)
    }

    /// The address inside one `activewindow` answer. Split out so the rule is a
    /// value a test can read: an empty object and an addressless one are both
    /// "no focused window", not an empty string to compare against.
    fn active_address(json: &str) -> Option<String> {
        let window: Value = serde_json::from_str(json).ok()?;
        let address = window.get("address")?.as_str()?;
        (!address.is_empty()).then(|| address.to_string())
    }

    fn toggle_pin(address: &str) -> bool {
        let lua = format!("hl.dispatch(hl.dsp.window.pin({{ window = \"address:{address}\" }}))");
        run_cmd(&["eval", &lua]).is_some() || {
            tracing::debug!("Lua pin dispatcher unavailable; trying the classic one");
            run_cmd(&["dispatch", "pin"]).is_some()
        }
    }

    /// One `hyprctl` call; `None` when the binary is missing or the compositor
    /// refused (both mean "not available here", never an error path).
    fn run_cmd(args: &[&str]) -> Option<String> {
        let output = Command::new("hyprctl").args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_window_is_matched_by_pid_and_class() {
            let pid = std::process::id();
            let json = format!(
                r#"[{{"pid": 1, "class": "warp-pomodoro", "address": "0xother", "floating": true, "pinned": false}},
                    {{"pid": {pid}, "class": "warp-pomodoro", "address": "0xours", "floating": false, "pinned": true}},
                    {{"pid": {pid}, "class": "zen", "address": "0xnotours", "floating": true, "pinned": false}}]"#
            );
            assert_eq!(
                own_window(&json),
                Some(("0xours".to_string(), false, true)),
                "the pid alone is not enough; the class gates it too"
            );
        }

        #[test]
        fn another_pid_is_not_this_window() {
            let json = r#"[{"pid": 1, "class": "warp-pomodoro", "address": "0xother", "floating": false, "pinned": false}]"#;
            assert_eq!(own_window(json), None);
        }

        #[test]
        fn the_focused_address_is_read_only_when_there_is_a_window() {
            assert_eq!(
                active_address(r#"{"address": "0xabc", "class": "warp-pomodoro"}"#),
                Some("0xabc".to_string())
            );
            assert_eq!(
                active_address("{}"),
                None,
                "an empty workspace has no focused window to compare against"
            );
            assert_eq!(
                active_address(r#"{"address": "", "class": "warp-pomodoro"}"#),
                None,
                "an empty address is not a window, and must not compare equal to anything"
            );
            assert_eq!(active_address("not json"), None);
        }

        #[test]
        fn a_switch_and_a_toggle_merge_into_one_intent() {
            let switch = Intent {
                mini: true,
                on_top: false,
                resize: Some((360., 108.)),
            };
            let toggle = Intent {
                mini: true,
                on_top: true,
                resize: None,
            };
            assert_eq!(
                merged(switch, toggle),
                Intent {
                    mini: true,
                    on_top: true,
                    resize: Some((360., 108.)),
                },
                "the newer state wins and the waiting box is not lost"
            );
        }

        #[test]
        fn only_a_mini_card_with_the_pin_on_asks_for_the_pin() {
            let mini = |on_top| Intent {
                mini: true,
                on_top,
                resize: None,
            };
            assert!(mini(true).wants_pin());
            assert!(!mini(false).wants_pin());
            assert!(
                !Intent {
                    mini: false,
                    on_top: true,
                    resize: None,
                }
                .wants_pin(),
                "the full window has no pin intent: the layout owns its stacking"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Shell {
        // no intent is posted here, so nothing is spawned beyond the worker
        Shell::start()
    }

    #[test]
    fn an_unanswered_shell_claims_nothing() {
        assert_eq!(shell().answer().honoured, None);
    }
}

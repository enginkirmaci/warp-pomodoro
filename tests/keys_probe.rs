//! The window's keys, its settings writes and its OS title: the plain keys
//! (`Space`, `m`, `p`, `esc`) work on a page, a field with the keyboard keeps
//! them as typing (the sound path is the one text field the window's plain keys
//! reach), a path is written to the settings file on the tick after the typing
//! rather than on every keystroke, and a window that has never run titles
//! itself with the idle form instead of claiming a paused session.
//!
//! Its own process, like the other window probes: one scratch HOME per binary.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use gpui::{
    Modifiers, Point, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TouchPhase,
    VisualTestContext, px, size,
};
use warp_pomodoro::ui::window::{Launch, MainWindow};

fn scratch_home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let home =
            std::env::temp_dir().join(format!("warp-pomodoro-keys-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".warp/pomodoro")).unwrap();
        // SAFETY: set once, before any window or door thread exists
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
        }
        home
    })
}

fn settings_file(home: &std::path::Path) -> PathBuf {
    home.join(".warp/pomodoro/settings.json")
}

fn settings_value(home: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(settings_file(home)).unwrap()).unwrap()
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| drop(window.draw(cx)));
    cx.run_until_parked();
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

/// One wheel step over the page, so a row below the fold is on screen.
fn scroll(cx: &mut VisualTestContext, dy: f32) {
    cx.simulate_event(ScrollEvent {
        position: Point {
            x: px(400.),
            y: px(400.),
        },
        delta: ScrollDelta::Pixels(Point {
            x: px(0.),
            y: px(dy),
        }),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    draw(cx);
}

fn open_window(cx: &mut TestAppContext) -> VisualTestContext {
    cx.update(gpui_kit::init);
    cx.update(warp_pomodoro::theme::apply_kit_theme);
    let handle = cx.open_window(size(px(760.), px(720.)), |window, cx| {
        MainWindow::new(Launch::default(), window, cx)
    });
    let mut cx = VisualTestContext::from_window(handle.into(), cx);
    cx.run_until_parked();
    draw(&mut cx);
    cx
}

/// The Settings page scrolled to the sound-path field, with the field focused.
fn focus_sound_path(cx: &mut VisualTestContext) {
    click(cx, "rail-settings");
    scroll(cx, -560.);
    let field = cx
        .debug_bounds("settings-sound-path")
        .expect("the sound-path field scrolled into view");
    cx.simulate_click(field.center(), Modifiers::default());
    cx.run_until_parked();
    draw(cx);
}

#[gpui::test]
fn a_field_with_the_keyboard_keeps_the_plain_keys(cx: &mut TestAppContext) {
    let _home = scratch_home();
    let mut cx = open_window(cx);

    // the control: with no field focused, Space is the window's shortcut and
    // the OS title states the pass it started
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    draw(&mut cx);
    assert_eq!(
        cx.window_title().as_deref(),
        Some("Work 25:00 — Warp Pomodoro"),
        "Space on the page starts the countdown"
    );
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    draw(&mut cx);
    assert_eq!(
        cx.window_title().as_deref(),
        Some("Paused 25:00 — Warp Pomodoro"),
        "Space again pauses it"
    );

    // now a field has the keyboard: every plain key is typing
    focus_sound_path(&mut cx);
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    draw(&mut cx);
    assert_eq!(
        cx.window_title().as_deref(),
        Some("Paused 25:00 — Warp Pomodoro"),
        "a space typed in the sound path must not toggle the timer"
    );
    assert!(
        cx.debug_bounds("settings-page").is_some(),
        "typing never navigated away from Settings"
    );

    // and `m` types instead of collapsing the window into the card
    cx.simulate_input("m");
    cx.run_until_parked();
    draw(&mut cx);
    assert!(
        cx.debug_bounds("mini-card").is_none(),
        "`m` in the field is a character, not the mode switch"
    );
}

#[gpui::test]
fn a_sound_path_is_written_once_the_typing_settles(cx: &mut TestAppContext) {
    let home = scratch_home();
    let mut cx = open_window(cx);
    focus_sound_path(&mut cx);

    // a fresh home has no settings file at all
    assert!(!settings_file(home).exists());

    // six characters, a space among them, are not six writes: the field changes
    // at once, the file waits for the tick
    cx.simulate_input("a b.wav");
    cx.run_until_parked();
    draw(&mut cx);
    assert!(
        !settings_file(home).exists(),
        "typing a path must not write the settings file per keystroke"
    );

    // the tick (a quarter second) flushes it, spaces and all
    cx.cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    draw(&mut cx);
    assert_eq!(
        settings_value(home)["sound_path"],
        "a b.wav",
        "the tick wrote the path the field finished typing"
    );
}

#[gpui::test]
fn a_fresh_window_titles_itself_as_idle(cx: &mut TestAppContext) {
    let _home = scratch_home();
    let mut cx = open_window(cx);

    // never started: the launch default on the clock is not a paused session
    assert_eq!(
        cx.window_title().as_deref(),
        Some("Warp Pomodoro"),
        "a window that never ran invents no paused session in its OS title"
    );

    // starting then pausing keeps the paused form, because this session really
    // did start
    click(&mut cx, "timer-start");
    click(&mut cx, "timer-pause");
    assert_eq!(
        cx.window_title().as_deref(),
        Some("Paused 25:00 — Warp Pomodoro"),
        "a session the user stopped keeps the paused title"
    );
}

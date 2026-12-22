//! The Pomodoro window: the family's custom titlebar over the rail and one
//! detail pane, or the mini card when the window is collapsed. A timer is a
//! glance rather than a workspace, so the window stays compact and there is no
//! list pane: the rail picks the page and the detail pane draws it. The 250 ms
//! tick is the runtime — it runs the countdown, drains the door, persists the
//! snapshot and fires the phase-end notifications and chime. The ring asks for
//! animation frames only while a phase-end bloom plays: the countdown itself
//! steps once a second with the tick, so a running timer draws a frame a second
//! instead of one per display refresh. The titlebar's chip is the one exception,
//! and it is a capped one: its glyph turns on [`motion::spinner_at`] at
//! [`CHIP_SPINNER_FPS`], twelve frames a second rather than the display's sixty.

use chrono::Local;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, FocusHandle, FontWeight, MouseButton, SharedString, Window,
    WindowControlArea, div, px,
};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};
use warpui_kit_core::about;
use warpui_kit_core::motion;
use warpui_kit_core::shell;

use crate::history::History;
use crate::ipc::{self, CommandKind, DoorCommand};
use crate::settings::{SOUND_VOLUME_MAX, Settings, WindowBox, WindowMode};
use crate::state::{self, Writer};
use crate::theme;
use crate::timer::{Phase, Timer, Transition, WorkCounts};
use crate::ui::ring::RingState;
use crate::ui::{icon, tooltip_text};

/// The countdown's tick: four times a second keeps a displayed second within a
/// quarter second of the clock without a per-frame wall-clock read.
const TICK: Duration = Duration::from_millis(250);

/// How far the wall clock must run ahead of the monotonic one before a tick
/// reads the difference as sleep rather than as clock drift. A tick that is
/// merely late delays both readings by the same amount, and the wall clock's
/// ordinary corrections (NTP, a person fixing the clock) are small or
/// backwards; a suspend long enough to swallow a phase has seconds of gap.
const SUSPEND_GAP: Duration = Duration::from_secs(2);

/// The titlebar spinner's frame cap.
///
/// The glyph turns once per `motion::SPIN` (800 ms), so a frame advances 360°
/// over that span. At 12 fps one frame is ~83 ms and the glyph moves ~37°,
/// which still reads as a turn; at 1 fps it would jump 270° and read as a
/// flicker. Twelve is the floor that keeps the turn legible while costing the
/// window 12 repaints a second instead of the display's 60.
const CHIP_SPINNER_FPS: f32 = 12.;

pub(crate) const SHOW_TOOLTIPS: bool = true;

/// The window's minimum size, asked for when the window is created: the
/// platform fixes it then and cannot be told a smaller one later, so it is the
/// card's own box rather than a floor below it — otherwise a window opened in
/// full mode can never shrink into the card, and a card-sized window can be
/// dragged smaller than the fixed card it draws, whose nowrap lines then spill
/// over the rounded edge.
pub fn min_window_size() -> (f32, f32) {
    theme::card_size()
}

/// The tick's clock: the monotonic reading is authoritative while the machine
/// is awake, and the wall reading covers the sleep the monotonic clock cannot
/// see. `Instant` is `CLOCK_MONOTONIC` on Linux and the performance counter on
/// Windows, and neither advances across a system suspend, so a phase that ended
/// while the laptop slept would wake frozen: no chime, no history entry, and a
/// countdown still showing the phase the sleep already outlived.
struct TickClock {
    monotonic: Instant,
    wall: SystemTime,
}

impl TickClock {
    /// The clock with both readings given. The window seeds it from the
    /// executor's monotonic reading and the wall clock; the unit tests and the
    /// probes set the pair a suspend — or a whole phase — would produce
    /// instead of waiting it out.
    fn at(monotonic: Instant, wall: SystemTime) -> Self {
        Self { monotonic, wall }
    }

    /// The countdown's time since the last sample: the monotonic delta, unless
    /// the wall delta is larger by more than [`SUSPEND_GAP`], which only a
    /// suspend produces. While the machine is awake the two advance together
    /// and the monotonic reading stays authoritative, so a clock change cannot
    /// skip a phase; a backwards wall clock (or one that moved less than the
    /// gap) contributes nothing, so it cannot stall the countdown either.
    fn elapsed(&mut self, monotonic: Instant, wall: SystemTime) -> Duration {
        let monotonic_elapsed = monotonic.saturating_duration_since(self.monotonic);
        let wall_elapsed = wall.duration_since(self.wall).unwrap_or(Duration::ZERO);
        self.monotonic = monotonic;
        self.wall = wall;
        if wall_elapsed > monotonic_elapsed + SUSPEND_GAP {
            wall_elapsed
        } else {
            monotonic_elapsed
        }
    }
}

/// The mode this launch opens in: the `WARP_POMODORO_MODE=full|mini` capture
/// hook when set, else the mode the last session left in the settings.
pub fn launch_mode() -> WindowMode {
    match std::env::var("WARP_POMODORO_MODE").ok().as_deref() {
        Some("mini") => WindowMode::Mini,
        Some("full") => WindowMode::Full,
        _ => Settings::load().window_mode,
    }
}

/// The launch contract: `warp-pomodoro [--start] [--version|-V]`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Launch {
    /// `--start` starts (or resumes) a work session as soon as the window opens.
    pub start: bool,
}

/// The rail's sections, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Timer,
    History,
    About,
    Settings,
}

impl Section {
    fn label(self) -> &'static str {
        match self {
            Section::Timer => "Timer",
            Section::History => "History",
            Section::About => "About",
            Section::Settings => "Settings",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::Timer => "icons/icon-timer.svg",
            Section::History => "icons/icon-history.svg",
            Section::About => "icons/icon-about.svg",
            Section::Settings => "icons/icon-cog.svg",
        }
    }

    /// The capture hook's values and the element-id stems.
    fn key(self) -> &'static str {
        match self {
            Section::Timer => "timer",
            Section::History => "history",
            Section::About => "about",
            Section::Settings => "settings",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key {
            "timer" => Some(Section::Timer),
            "history" => Some(Section::History),
            "about" => Some(Section::About),
            "settings" => Some(Section::Settings),
            _ => None,
        }
    }
}

pub struct MainWindow {
    pub(crate) settings: Settings,
    pub(crate) history: History,
    pub(crate) timer: Timer,
    pub(crate) section: Section,
    pub(crate) about_selected: about::AppId,
    /// The installed members the About list renders: the running app from the
    /// build facts, then the siblings the one background scan finds.
    pub(crate) about_members: Vec<about::Member>,
    /// The one background sibling scan has been started; a second About open
    /// keeps the list it found.
    pub(crate) about_scan_started: bool,
    /// The GPL card is up over the About section.
    pub(crate) about_license_open: bool,
    /// The license document, built the first time the card opens: read-only
    /// markdown, so the GPL reads as prose and its text is selectable.
    pub(crate) about_license: Option<Entity<warpui_kit_markdown::LiveEditorState>>,
    /// The window's layout: the full dashboard or the mini card.
    pub(crate) mode: WindowMode,
    /// The keyboard sheet is up and owns the keys.
    shortcut_open: bool,
    shortcut_focus: FocusHandle,
    /// The alert-sound path field, shown on the Settings page.
    pub(crate) sound_path: Entity<InputState>,
    /// The alert volume's slider, shown on the Settings page.
    pub(crate) volume_slider: Entity<SliderState>,
    /// The slider moved and the settings file has not caught up: the tick
    /// writes it, so a drag is not one write per pixel.
    volume_dirty: bool,
    /// The sound-path field was typed into and the settings file has not
    /// caught up: the tick writes it, so typing a path is not one write per
    /// keystroke.
    sound_path_dirty: bool,
    /// The Test button's last failure, cleared by a successful play.
    pub(crate) sound_test: Option<String>,
    writer: Writer,
    /// The door this window publishes; dropping it removes the endpoint files.
    door: Option<ipc::Door>,
    /// Where the tick publishes the snapshot the door answers `status` from.
    /// Held beside the door so a poll costs the UI nothing: see
    /// [`ipc::StatusSnapshot`].
    status: ipc::StatusSnapshot,
    /// Today's and the week's completed focus sessions, recounted on the
    /// timer's edges rather than in a render path: [`Timer::snapshot`] walks
    /// the whole history, and the Timer page used to run it on every frame.
    pub(crate) counts: WorkCounts,
    commands: Receiver<DoorCommand>,
    page_focus: FocusHandle,
    /// The tick's clock: whole seconds are handed to the timer so a busy window
    /// reports every phase it crossed, and the reconciled monotonic/wall
    /// reading is what makes a suspended one report them too.
    clock: TickClock,
    fractional: Duration,
    /// The exit snapshot is writing: a last tick must not overwrite it.
    quitting: bool,
    /// A left press landed on the titlebar background; the first move turns it
    /// into a window drag (Linux/macOS — Windows uses the HTCAPTION path).
    titlebar_should_move: bool,
    /// A left press landed on the mini card's face and where it landed: the
    /// card starts a window move once the pointer has actually travelled, so
    /// a click and the second click of a double click stay clicks.
    pub(crate) card_press: Option<gpui::Point<gpui::Pixels>>,
    /// The OS title the last frame set, so an unchanged activity string does
    /// not touch the window again.
    window_title: String,
    /// When the last phase end started its ring bloom.
    bloom: Option<Instant>,
    /// The window's route to the compositor: every float/pin/resize intent is
    /// posted here, and the tick reads its answer. On Hyprland the work runs
    /// on a worker thread, so a mode switch never spawns `hyprctl` in a frame.
    shell: crate::topmost::Shell,
    /// Whether the platform accepted the always-on-top intent; `None` until
    /// the first application, `Some(false)` when the compositor has no such
    /// control (the Settings page shows the hint then, and the card's pin
    /// reads as not honoured). It is the platform's answer — the one source
    /// both surfaces read — never the stored setting.
    pub(crate) topmost_taken: Option<bool>,
    /// The startup intent still has to be applied once the window is mapped
    /// (the compositor may not list it yet at construction).
    pending_topmost: bool,
    /// A retry frame was asked for while the compositor had not listed this
    /// window yet.
    zoom_retry: bool,
    /// The timer has run at least once since launch: until it has, the OS
    /// title is the idle one and never claims a paused session that was only
    /// ever the launch default.
    has_run: bool,
}

impl MainWindow {
    pub fn new(launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let history = History::load();
        let mut timer = Timer::new(&settings);
        if launch.start {
            timer.start();
        }
        // the mode the window was opened in (the launcher read the same hook);
        // a saved mini opens the card, and the card always floats
        let mode = launch_mode();
        let sound_path = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder("Empty plays the bundled chime");
            state.set_value(settings.sound_path.clone(), window, cx);
            state
        });
        let volume_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(f32::from(SOUND_VOLUME_MAX))
                .step(5.)
                .default_value(f32::from(settings.sound_volume))
        });
        // E2E hook: WARP_POMODORO_PAGE=timer|history|about|settings opens that
        // rail section on launch (a hidden window takes no pointer, so a
        // capture needs the page to open itself). Read once, here.
        let section = std::env::var("WARP_POMODORO_PAGE")
            .ok()
            .and_then(|value| Section::from_key(value.trim()))
            .unwrap_or(Section::Timer);
        let (sender, commands) = std::sync::mpsc::channel();
        let status: ipc::StatusSnapshot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let door = match ipc::Door::start(sender, status.clone()) {
            Ok(door) => Some(door),
            Err(err) => {
                tracing::warn!("the door is unavailable, so station cannot drive the timer: {err}");
                None
            }
        };
        let snapshot = timer.snapshot(&history.sessions, Local::now());
        let counts = crate::timer::work_counts(&history.sessions, Local::now().date_naive());
        // the launch state is an edge too: the door must be able to answer a
        // poll from the first frame, before the tick has run once. Station's
        // page is the client, and it opens by asking.
        if let Ok(mut slot) = status.lock() {
            *slot = Some(crate::state::snapshot_value(&snapshot));
        }
        let mut this = Self {
            settings,
            history,
            timer,
            section,
            about_selected: about::AppId::Pomodoro,
            about_members: vec![about::current_member(
                about::AppId::Pomodoro,
                &warpui_kit_core::build_info!(),
            )],
            about_scan_started: false,
            about_license_open: false,
            about_license: None,
            mode,
            // E2E hook: WARP_POMODORO_SHORTCUTS=1 opens the keyboard sheet on
            // launch, the family's capture hook for that card.
            shortcut_open: matches!(std::env::var("WARP_POMODORO_SHORTCUTS").as_deref(), Ok("1")),
            shortcut_focus: cx.focus_handle(),
            sound_path: sound_path.clone(),
            volume_slider: volume_slider.clone(),
            volume_dirty: false,
            sound_path_dirty: false,
            sound_test: None,
            writer: Writer::new(),
            door,
            status,
            counts,
            commands,
            page_focus: cx.focus_handle(),
            // the executor's clock, not `Instant::now()`: it is the same
            // monotonic reading the tick is scheduled on (the platform clock
            // delegates to the dispatcher), and a probe can move it forward
            // instead of waiting out a phase
            clock: TickClock::at(cx.background_executor().now(), SystemTime::now()),
            fractional: Duration::ZERO,
            quitting: false,
            titlebar_should_move: false,
            card_press: None,
            window_title: String::new(),
            bloom: None,
            shell: crate::topmost::Shell::start(),
            topmost_taken: None,
            pending_topmost: mode == WindowMode::Mini,
            zoom_retry: false,
            has_run: launch.start,
        };
        // typing in the sound path applies at once to the live setting, but
        // the file waits for the tick (or the field losing focus): a path is
        // typed a character at a time, and one write per keystroke is the cost
        // the volume slider's flag above exists to avoid.
        cx.subscribe(&sound_path, |this, field, event: &InputEvent, cx| {
            match event {
                InputEvent::Change => {
                    this.settings.sound_path = field.read(cx).value().to_string();
                    this.sound_path_dirty = true;
                    this.sound_test = None;
                    cx.notify();
                }
                // a field that closes with a pending write flushes it, so the
                // last character is never lost to a closed Settings page
                InputEvent::Blur => this.flush_sound_path(),
                _ => {}
            }
        })
        .detach();
        // the slider is the shown volume: whatever moves it — the pointer, or
        // an assistive client stepping it — the setting and the page follow
        cx.observe(&volume_slider, |this, slider, cx| {
            let value = slider.read(cx).value().end().round() as u8;
            if value != this.settings.sound_volume {
                this.settings.set_sound_volume(value);
                this.volume_dirty = true;
                cx.notify();
            }
        })
        .detach();
        // a drag writes the file when it ends; the tick is the fallback for a
        // value an assistive client stepped, which has no release event
        cx.subscribe(&volume_slider, |this, _, event: &SliderEvent, _| {
            if matches!(event, SliderEvent::Release(_)) && this.volume_dirty {
                this.volume_dirty = false;
                this.settings.save();
            }
        })
        .detach();
        // the live snapshot lands with the first frame
        this.writer.write_now(&snapshot);
        // a clean quit leaves a paused snapshot and removes the endpoint
        cx.on_app_quit(|this, _cx| {
            this.flush_exit();
            async {}
        })
        .detach();
        // the compositor's close is a save point too: the paused snapshot and
        // the endpoint cleanup land before the window goes
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = weak.update(cx, |this, _cx| this.flush_exit());
            true
        });
        window.focus(&this.page_focus, cx);
        // the capture hook can open the About section on launch; its sibling
        // scan starts with it, so a capture shows the installed members
        if section == Section::About {
            this.refresh_about_members(cx);
        }
        // the tick parks on a background timer; the entity's update fails once
        // the window is gone, which ends the loop
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this
                    .update_in(cx, |this, window, cx| this.tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        this
    }

    /// The rail's open section.
    pub(crate) fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section != section {
            self.section = section;
            if section == Section::About {
                // the first About open starts the one sibling scan; the list
                // already shows this app, and the scan fills in the rest
                self.refresh_about_members(cx);
            }
            cx.notify();
        }
    }

    /// One user action: persist the moment and repaint.
    fn commit(&mut self, cx: &mut Context<Self>) {
        // a pause on the same tick as its start must still count as "has run":
        // the title only drops the paused form while nothing ever started
        self.has_run |= self.timer.running();
        let snapshot = self.timer.snapshot(&self.history.sessions, Local::now());
        self.writer.write_now(&snapshot);
        // a click is an edge as much as a door verb is: the poll must see it
        // at once, or Warp Station reads the launch state while the window
        // shows a running timer
        self.publish_status(&snapshot);
        self.recount();
        cx.notify();
    }

    /// Recounts today's and the week's completed focus sessions from the
    /// history, which only an edge moves. The Timer page renders the answer.
    fn recount(&mut self) {
        self.counts = crate::timer::work_counts(&self.history.sessions, Local::now().date_naive());
    }

    pub(crate) fn toggle_timer(&mut self, cx: &mut Context<Self>) {
        self.timer.toggle();
        self.commit(cx);
    }

    pub(crate) fn reset_phase(&mut self, cx: &mut Context<Self>) {
        self.timer.reset();
        self.commit(cx);
    }

    pub(crate) fn skip_phase(&mut self, cx: &mut Context<Self>) {
        self.timer.skip();
        self.commit(cx);
    }

    /// Every settings page change applies at once: the file, the timer's
    /// lengths and the published snapshot move together.
    pub(crate) fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.settings.save();
        self.timer.apply_settings(&self.settings);
        self.commit(cx);
    }

    /// Writes a sound path the field finished typing and the file has not
    /// caught up; a no-op when nothing is pending.
    fn flush_sound_path(&mut self) {
        if self.sound_path_dirty {
            self.sound_path_dirty = false;
            self.settings.save();
        }
    }

    /// Switches between the full dashboard and the mini card: save where the
    /// old layout sat, resize, and let the compositor know the new intent (the
    /// card floats; the pin follows the setting).
    pub(crate) fn set_mode(
        &mut self,
        mode: WindowMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode == mode {
            return;
        }
        self.track_bounds(window);
        self.mode = mode;
        self.settings.window_mode = mode;
        self.settings.save();
        // Linux: a tiled window ignores its own size, so float it before the
        // resize, and leaving the card drops the float so the layout can own
        // the full window again. The resize runs in both directions: the float
        // only decides who re-tiles, and a compositor without its own IPC would
        // otherwise keep the card's box around the dashboard.
        //
        // The intent carries the float, the pin and the box in one request, so
        // the compositor needs a single `clients` read for the whole switch —
        // and on Linux that read runs on the worker, never in this frame.
        let (width, height) = self.mode_size(mode);
        self.apply_topmost(window, Some((width, height)));
        // the tick re-reads the floating state, so nothing to invalidate here
        window.resize(gpui::size(px(width), px(height)));
        cx.notify();
    }

    /// `M` and the titlebar's collapse button: the other mode.
    pub(crate) fn toggle_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.mode {
            WindowMode::Full => WindowMode::Mini,
            WindowMode::Mini => WindowMode::Full,
        };
        self.set_mode(next, window, cx);
    }

    /// The pin in the mini card and the Settings switch: the intent is stored
    /// even where the compositor cannot honor it.
    pub(crate) fn toggle_topmost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.always_on_top = !self.settings.always_on_top;
        self.settings.save();
        self.apply_topmost(window, None);
        cx.notify();
    }

    /// The Settings switch wrote the setting; hand the intent to the platform
    /// and repaint the page's hint. Only the card asks for the pin itself — in
    /// the full window the layout owns the size and the stacking — but the
    /// switch still has to reach the platform, because Windows has to drop a
    /// topmost flag the card had set, and only the platform's answer may end
    /// up under the switch.
    pub(crate) fn reapply_topmost(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Even in the full window the switch has to be answered: `topmost_taken`
        // is the platform's word, and the Settings hint under the switch must
        // not turn on the pin the full window never asked for.
        self.apply_topmost(window, None);
        cx.notify();
    }

    /// Hands the intent to the platform; the card floats in mini mode on
    /// Linux whether or not the pin is on.
    ///
    /// The answer is not this call's return value: on Linux the work is
    /// queued, and the tick copies the compositor's verdict into
    /// `topmost_taken` when it arrives.
    fn apply_topmost(&mut self, window: &Window, resize: Option<(f32, f32)>) {
        self.shell.apply(
            window,
            crate::topmost::Intent {
                mini: self.mode == WindowMode::Mini,
                on_top: self.settings.always_on_top,
                resize,
            },
        );
    }

    /// The saved size for a mode, or its design size when the session has
    /// never used it. The card has no size of its own: it is a fixed design, so
    /// a box remembered from a bigger window (or a compositor that tiled it)
    /// cannot stretch the layout over empty space.
    fn mode_size(&self, mode: WindowMode) -> (f32, f32) {
        match mode {
            WindowMode::Mini => theme::card_size(),
            WindowMode::Full => match self.settings.bounds_full {
                Some(boxed) => (boxed.w as f32, boxed.h as f32),
                None => (theme::scaled(theme::FULL_W), theme::scaled(theme::FULL_H)),
            },
        }
    }

    /// Remembers where the current mode sits, so the next launch reopens it
    /// there. The tick calls this every quarter second; a drag or a resize is
    /// therefore never lost, with no bounds-change hook to miss.
    fn track_bounds(&mut self, window: &Window) {
        if self.pending_topmost {
            // the window still has the compositor's first size; the claim
            // below is what gives the card its box
            return;
        }
        let bounds = window.bounds();
        let boxed = WindowBox {
            x: bounds.origin.x.to_i32(),
            y: bounds.origin.y.to_i32(),
            w: bounds.size.width.to_i32(),
            h: bounds.size.height.to_i32(),
        }
        .sane();
        match self.mode {
            WindowMode::Full => self.settings.bounds_full = boxed,
            // Only a box that *is* the card is worth remembering: a sample
            // taken before the mode's resize landed carries the full window's
            // size, and on Windows that sample used to be saved as the card's
            // box, so every later launch opened a card the size of the old
            // window.
            WindowMode::Mini => {
                let (w, h) = self.mode_size(WindowMode::Mini);
                if let Some(b) =
                    boxed.filter(|b| (b.w as f32 - w).abs() <= 2. && (b.h as f32 - h).abs() <= 2.)
                {
                    // a sample that is not the card leaves the remembered card
                    // alone rather than erasing where it sat
                    self.settings.bounds_mini = Some(WindowBox {
                        w: w as i32,
                        h: h as i32,
                        ..b
                    })
                    .and_then(WindowBox::sane_card);
                }
            }
        }
    }

    /// The ring's state: the share of the phase left and the bloom after a
    /// phase end.
    ///
    /// The countdown steps with the clock instead of interpolating between
    /// ticks. A 25-minute phase turns the arc 0.24° a second — no frame budget
    /// can draw that smoother than one step a second, and interpolating it
    /// would repaint the whole window at the display's refresh rate for the
    /// length of every session.
    pub(crate) fn ring_state(&self, now: Instant) -> RingState {
        let total = self.timer.phase_seconds() as f32;
        let remaining = self.timer.remaining_seconds() as f32;
        // reduced motion keeps the ring still: no phase-end bloom
        let bloom = if motion::reduced() {
            None
        } else {
            self.bloom.and_then(|started| {
                let t = now.saturating_duration_since(started).as_secs_f32()
                    / (theme::BLOOM_MS as f32 / 1000.);
                (t < 1.).then_some(t)
            })
        };
        RingState {
            progress: crate::ui::ring::progress(remaining, total),
            bloom,
        }
    }

    /// Whether the window needs a new frame right now: only the phase-end bloom
    /// moves faster than the tick. A running countdown is stepped by the tick
    /// itself, so it earns no extra frames, and neither a paused timer nor a
    /// reduced-motion ring asks for any.
    fn blooming(&self, now: Instant) -> bool {
        !motion::reduced()
            && self.bloom.is_some_and(|started| {
                now.saturating_duration_since(started) < Duration::from_millis(theme::BLOOM_MS)
            })
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        // the executor's clock is the monotonic reading this tick is scheduled
        // on, so the countdown's own arithmetic and the timer that wakes it can
        // never disagree (and a probe moves it forward for free)
        let now = cx.background_executor().now();
        // the reconciled reading: a suspend that ended a phase while the
        // laptop slept shows up here as several seconds at once
        let elapsed = self.clock.elapsed(now, SystemTime::now());
        let mut mutations = false;
        // a bloom that has run out draws nothing past its own length, so it is
        // dropped here rather than repainted away
        if self.bloom.is_some_and(|started| {
            now.saturating_duration_since(started) >= Duration::from_millis(theme::BLOOM_MS)
        }) {
            self.bloom = None;
        }
        // what the window is showing right now: only a change in here earns a
        // repaint, so a 250 ms tick that lands inside the same second stays
        // free
        let shown = self.shown_state();

        // the door's commands first: a Start from Warp Station applies to the
        // state the user is looking at, then its answer goes back on the wire
        while let Ok(command) = self.commands.try_recv() {
            let result = self.apply_command(command.kind, window);
            // a `status` poll answers and moves on; only the four verbs and the
            // phase ends below are edges worth a write or a repaint
            mutations |= command.kind.changes_state();
            let _ = command.reply.send(result);
        }

        if self.timer.running() {
            self.has_run = true;
            self.fractional += elapsed;
            let whole = self.fractional.as_secs();
            if whole > 0 {
                self.fractional -= Duration::from_secs(whole);
                // the tick's own sample is what the countdown reached: the
                // timer replays each crossed boundary back from it, so a
                // suspend that outlived two phases stamps each row at the
                // instant its own phase ended
                let transitions = self.timer.advance(whole, Local::now());
                if !transitions.is_empty() {
                    self.record_transitions(&transitions);
                    mutations = true;
                }
            }
        } else {
            self.fractional = Duration::ZERO;
        }

        // a drag or resize is remembered continuously; the close saves the file
        self.track_bounds(window);
        // the volume is written when the tick catches up rather than on every
        // pointer step, and the same path persists an assistive client's step
        if self.volume_dirty {
            self.volume_dirty = false;
            self.settings.save();
        }
        // and the sound path a keystroke at a time is written the same way
        self.flush_sound_path();
        // the startup intent waits for the window to be mapped, so the
        // compositor lists it when the card asks to float and stay on top.
        // Nothing here asks the compositor whether this window floats: the
        // only surface that draws on that answer is the zoom control, and it
        // reads the kit's probe from the render path, where the kit caches it
        // for two seconds — a per-tick `hyprctl` was four spawns a second for
        // an answer no widget read.
        if self.pending_topmost && window.is_visible() {
            self.pending_topmost = false;
            // a saved mini opens the card, and the compositor's first frame
            // may have given it the tiled or default size: claim the box
            let resize = (self.mode == WindowMode::Mini).then(|| self.mode_size(self.mode));
            self.apply_topmost(window, resize);
            if let Some((width, height)) = resize {
                window.resize(gpui::size(px(width), px(height)));
            }
        }

        // the compositor's verdict on the pin feeds both surfaces that show
        // it: the Settings hint and the card's pin. A change repaints; the
        // worker answers once per intent, so this is not a per-frame read.
        let honoured = self.shell.answer().honoured;
        if let Some(honoured) = honoured
            && self.topmost_taken != Some(honoured)
        {
            self.topmost_taken = Some(honoured);
            cx.notify();
            window.refresh();
        }

        let shown_moved = self.shown_state() != shown;
        // the state file records edges, not the ticking: a mutation is a start,
        // a pause, a reset, a skip, a phase end or a settings change, and the
        // second-by-second countdown writes nothing between them
        if mutations {
            let snapshot = self.timer.snapshot(&self.history.sessions, Local::now());
            self.writer.maybe_write(&snapshot);
            // the door answers a `status` poll from this, so the poll cannot
            // be late and cannot disagree with the file the edge wrote
            self.publish_status(&snapshot);
            // the day's and the week's counts moved with the edge (a phase
            // end, or a settings change) and a render path reads the cache
            self.recount();
        } else if shown_moved {
            // the countdown moved and nothing else did: a poll must see the
            // live remainder, not the one frozen at the last edge. Only that
            // field moves — `updated_at` is the edge's stamp, not a heartbeat
            self.publish_remaining(self.timer.remaining_seconds());
        }
        if mutations || shown_moved {
            cx.notify();
        }
    }

    /// The part of the timer the window draws: a repaint is needed exactly when
    /// this changes (the countdown's second, the phase, the cycle's count).
    fn shown_state(&self) -> (Phase, u32, u32) {
        (
            self.timer.phase(),
            self.timer.remaining_seconds(),
            self.timer.completed_in_cycle(),
        )
    }

    /// What the OS title and the titlebar chip say: the phase and the clock
    /// while a pass runs, `Paused mm:ss` while time sits on a clock the user
    /// actually stopped, nothing before the first start — an idle title
    /// invents no work, and a window that has only ever shown the launch
    /// default has no paused session to claim. The chip shows its words only
    /// while a pass runs (paused is not running work, so the chip drops); the
    /// OS title keeps the paused state for the glance from another window,
    /// which is exactly when the card is not there to say it.
    fn activity_word(&self) -> Option<String> {
        activity_word(
            self.timer.running(),
            self.has_run,
            self.timer.phase(),
            self.timer.remaining_seconds(),
        )
    }

    /// Publishes the snapshot the door answers a `status` poll from. Called on
    /// every edge, i.e. exactly when the state file is written, so a poll and
    /// the file can never disagree; the running countdown's remainder is moved
    /// into it between the edges by [`Self::publish_remaining`].
    fn publish_status(&self, snapshot: &crate::timer::Snapshot) {
        if let Ok(mut slot) = self.status.lock() {
            *slot = Some(crate::state::snapshot_value(snapshot));
        }
    }

    /// Moves the running countdown's remainder into the published snapshot,
    /// and nothing else: the slot otherwise holds the last edge whole, so
    /// `updated_at` keeps saying when the state last moved. Warp Station
    /// formats `remaining_seconds` verbatim, and a `status` poll between two
    /// edges is the only way it can see the countdown run; republishing the
    /// whole snapshot here would put a fresh `updated_at` on a state that had
    /// not moved.
    fn publish_remaining(&self, remaining: u32) {
        if let Ok(mut slot) = self.status.lock()
            && let Some(snapshot) = slot.as_mut()
        {
            snapshot["remaining_seconds"] = serde_json::Value::from(remaining);
        }
    }

    /// Applies one door command to the live state and returns its answer
    /// payload. `focus` only raises the window and answers `{}`.
    fn apply_command(
        &mut self,
        kind: CommandKind,
        window: &mut Window,
    ) -> Result<serde_json::Value, String> {
        match kind {
            CommandKind::Status => {}
            CommandKind::Start => {
                if !self.timer.running() {
                    self.timer.start();
                }
            }
            CommandKind::Pause => self.timer.pause(),
            CommandKind::Reset => self.timer.reset(),
            CommandKind::Skip => self.timer.skip(),
            CommandKind::Focus => {
                window.activate_window();
                return Ok(serde_json::json!({}));
            }
        }
        // a door-driven start is a run like any other; the tick's own running
        // branch would catch it, but a start-then-pause inside one tick would
        // not, and the title must not fall back to the idle form after it
        self.has_run |= self.timer.running();
        Ok(state::snapshot_value(
            &self.timer.snapshot(&self.history.sessions, Local::now()),
        ))
    }

    fn record_transitions(&mut self, transitions: &[Transition]) {
        for transition in transitions {
            // each row carries the instant its own phase ended, replayed by
            // the timer: one `now` for the whole tick would overlap the rows
            // of a suspend and date a pre-midnight phase to the wake-up day
            self.history
                .record(transition.ended, transition.ended_at, transition.seconds);
            if self.settings.desktop_notifications {
                crate::notify::phase_ended(transition.ended, transition.next);
            }
        }
        self.history.save();
        // one bloom and one chime per tick, even when a suspended window
        // walked several phases at once; reduced motion drops the bloom and
        // keeps the chime
        if !motion::reduced() {
            self.bloom = Some(Instant::now());
        }
        if self.settings.sound_enabled {
            crate::sound::play(&self.settings);
        }
    }

    /// The clean-exit half of the contract: a paused snapshot, the window box
    /// and no endpoint files. Runs on app quit and on the close buttons.
    pub(crate) fn flush_exit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        let snapshot = state::exit_snapshot(&self.timer, &self.history);
        self.writer.write_now(&snapshot);
        self.settings.save();
        self.door.take();
    }

    fn render_rail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut rail = shell::rail().debug_selector(|| "pomodoro-rail".into());
        for item in [Section::Timer, Section::History] {
            rail = rail.child(self.rail_item(item, cx));
        }
        rail.child(div().flex_1())
            .child(self.rail_item(Section::About, cx))
            .child(self.rail_item(Section::Settings, cx))
            .into_any_element()
    }

    fn rail_item(&self, item: Section, cx: &mut Context<Self>) -> impl IntoElement {
        let id = SharedString::from(format!("rail-{}", item.key()));
        let selector = id.to_string();
        shell::rail_item(id, item.icon(), item.label(), self.section == item)
            .debug_selector(move || selector.clone())
            .on_click(cx.listener(move |this, _, _, cx| this.set_section(item, cx)))
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.section {
            Section::Timer => self.render_timer(cx),
            Section::History => self.render_history(cx),
            Section::About => self.render_about(window, cx),
            Section::Settings => self.render_settings(window, cx),
        }
    }

    /// The band every page opens with: the page's name and one line of
    /// context. `About` draws the kit's own head instead.
    pub(crate) fn page_head(
        &self,
        title: &'static str,
        subtitle: impl Into<SharedString>,
    ) -> gpui::Div {
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_0p5()
            .px(px(shell::DETAIL_PADDING))
            .py_4()
            .border_b_1()
            .border_color(theme::hairline())
            .child(
                div()
                    .text_size(px(theme::font_screen_title()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(subtitle.into()),
            )
    }

    fn render_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // the platform's flag is not enough on Wayland — see the kit helper
        let maximized = shell::is_window_maximized(window, cx);
        // a floating Wayland surface has no maximize state, so the control is
        // not drawn where it could not act — see the kit helper. The mini card
        // is always floating, so it never shows one.
        let zoom_available = shell::zoom_control_in_render(window, &mut self.zoom_retry);
        shell::title_bar()
            // the whole bar drags; the window buttons occlude it from the
            // Windows hit test and stop the press so they stay clickable
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    gpui_kit::base::GlobalState::suppress_text_selection(cx);
                    this.titlebar_should_move = true;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.titlebar_should_move = false;
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, _| {
                    if this.titlebar_should_move {
                        this.titlebar_should_move = false;
                        // a missed mouse-up (the OS move loop swallowed it)
                        // must not turn a later hover into a drag
                        if event.pressed_button == Some(MouseButton::Left) {
                            window.start_window_move();
                        }
                    }
                }),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, _| {
                this.titlebar_should_move = false;
            }))
            // the left column: the app's mark and name, then the family's
            // links. One flexible column, balanced by the spacer before the
            // window controls, so the bar reads centred at any width.
            //
            // The mini card never reaches this function: `render` sends it to
            // `mini::render_mini`, which draws its own compact bar. That is why
            // the mini card is exempt from the family shape by construction
            // rather than by a flag here.
            .child(
                shell::title_bar_left()
                    .debug_selector(|| "pomodoro-titlebar-left".into())
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(about::glyph(
                                about::AppId::Pomodoro,
                                px(theme::icon_large()),
                                theme::accent_ink(),
                            ))
                            .child(shell::wordmark(about::AppId::Pomodoro)),
                    )
                    .child(shell::bar_separator())
                    // the family row sits with the brand in suite order, not
                    // inside the window cluster: it is not a window action
                    .child(shell::family_links_with(
                        about::AppId::Pomodoro,
                        SHOW_TOOLTIPS,
                        |_| true,
                        |id, _, _, _| launch_sibling(about::app(id).binary),
                    )),
            )
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "pomodoro-titlebar-right".into())
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    // the running pass, stated at the window level: spinner and
                    // word while a pass runs, nothing at idle or paused — the
                    // OS title carries paused instead, since paused is not work
                    // for a chip to spin over. The glyph is capped at
                    // `CHIP_SPINNER_FPS`: an uncapped `motion::spinner`
                    // schedules a frame per display refresh for the whole
                    // session, and this window's own budget is a frame a
                    // second plus the phase-end bloom. The bar is one drag
                    // region, so the chip occludes it and stops the press like
                    // the window buttons beside it.
                    .when_some(
                        self.activity_word().filter(|_| self.timer.running()),
                        |row, label| {
                            row.child(
                                div()
                                    .id("activity-chip")
                                    .debug_selector(|| "activity-chip".into())
                                    .role(gpui::Role::Status)
                                    .aria_label(SharedString::from(label.clone()))
                                    .occlude()
                                    .flex_shrink_0()
                                    .h(px(28.))
                                    .px_2p5()
                                    .rounded_full()
                                    .bg(theme::panel())
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .text_size(px(theme::font_meta()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::BEHIND)
                                    .when(SHOW_TOOLTIPS, |chip| {
                                        chip.tooltip(tooltip_text("The timer is running"))
                                    })
                                    .child(motion::spinner_at(
                                        "activity-spinner",
                                        "icons/icon-spinner.svg",
                                        px(theme::icon_tiny()),
                                        theme::BEHIND,
                                        Some(CHIP_SPINNER_FPS),
                                    ))
                                    .child(label),
                            )
                        },
                    )
                    // the family link moved to the brand side, where the other
                    // four apps keep their siblings: it is not a window action,
                    // and inside the cluster it was the one thing making
                    // Pomodoro's caption strip differ from the family's.
                    //
                    // No rule opens this group: its left is the flexible
                    // spacer (or the activity chip), not an icon, and a rule
                    // with nothing on its left is one the bar does not need.
                    .child(shell::window_button(
                        "pomodoro-collapse",
                        "Mini screen",
                        SHOW_TOOLTIPS,
                        icon(
                            "icons/icon-collapse.svg",
                            px(theme::icon_medium()),
                            theme::text_muted(),
                        )
                        .into_any_element(),
                        cx.listener(|this, _, window, cx| {
                            this.set_mode(WindowMode::Mini, window, cx)
                        }),
                    ))
                    .child(shell::bar_separator())
                    .child(
                        shell::window_cluster()
                            .when(shell::minimize_control_visible(), |row| {
                                row.child(shell::window_button(
                                    "pomodoro-minimize",
                                    "Minimize",
                                    SHOW_TOOLTIPS,
                                    icon(
                                        "icons/icon-window-minimize.svg",
                                        px(theme::icon_medium()),
                                        theme::text_muted(),
                                    )
                                    .into_any_element(),
                                    |_, window, _| window.minimize_window(),
                                ))
                            })
                            .when(zoom_available, |row| {
                                row.child(shell::window_button(
                                    "pomodoro-zoom",
                                    shell::zoom_label(maximized),
                                    SHOW_TOOLTIPS,
                                    shell::zoom_glyph(maximized, theme::text_muted()),
                                    cx.listener(|_, _, window, cx| {
                                        window.zoom_window();
                                        // the compositor toggles asynchronously —
                                        // nudge a re-render so the maximize/restore
                                        // glyph keeps up
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(shell::window_close_button(
                                "pomodoro-close",
                                SHOW_TOOLTIPS,
                                icon(
                                    "icons/icon-window-close.svg",
                                    px(theme::icon_medium()),
                                    theme::text_muted(),
                                )
                                .into_any_element(),
                                cx.listener(|this, _, window, cx| {
                                    // closing is a save point: the paused snapshot
                                    // and the endpoint cleanup land before the
                                    // window goes
                                    this.flush_exit();
                                    let _ = cx;
                                    window.remove_window();
                                }),
                            )),
                    ),
            )
            .into_any_element()
    }
}

/// The full window's keys: the countdown and the mode switch, then the sheet
/// itself.
const TIMER_SHORTCUTS: &[(&str, &str)] = &[
    ("Space", "Start or pause the countdown"),
    ("M", "Switch between the dashboard and the mini screen"),
    ("? / Ctrl+/", "This cheat sheet"),
];

/// The mini card answers two keys of its own on top of the window's.
const MINI_SHORTCUTS: &[(&str, &str)] = &[
    ("P", "Pin the card above other windows"),
    ("Esc", "Expand back to the dashboard"),
];

/// Whether the window's key handler should act on this keystroke, or leave it
/// to the focused text surface. The handler is on the window root and runs on
/// the way down, before an input acts on the same key, so a field with the
/// keyboard keeps every character it types — `Space`, `m` and `p` included.
/// A chord with a modifier stays global where the family expects it, and
/// Ctrl+/ opens the sheet from a field because no field types it.
fn shortcut_takes_key(in_field: bool, modifiers: &gpui::Modifiers, help_key: bool) -> bool {
    if help_key && (modifiers.control || !in_field) {
        return true;
    }
    !in_field && !(modifiers.control || modifiers.alt || modifiers.platform)
}

/// What the OS title and the titlebar chip say: the phase and the clock while
/// a pass runs, `Paused mm:ss` once the timer has run and now sits paused,
/// nothing before the first start — a fresh window has only the launch default
/// on its clock, and an idle title invents no work.
fn activity_word(running: bool, has_run: bool, phase: Phase, remaining: u32) -> Option<String> {
    if running {
        return Some(format!(
            "{} {}",
            phase.label(),
            crate::ui::timer::clock_text(remaining)
        ));
    }
    (has_run && remaining > 0)
        .then(|| format!("Paused {}", crate::ui::timer::clock_text(remaining)))
}

/// The shared card's content: the two groups the window's handler answers to.
fn shortcut_groups() -> Vec<warpui_kit_core::shortcuts::Group> {
    [("Timer", TIMER_SHORTCUTS), ("Mini screen", MINI_SHORTCUTS)]
        .into_iter()
        .map(|(title, rows)| {
            warpui_kit_core::shortcuts::Group::new(
                title,
                rows.iter()
                    .map(|(keys, label)| ((*keys).into(), (*label).into()))
                    .collect(),
            )
        })
        .collect()
}

impl MainWindow {
    /// The window's plain-key shortcuts: `Space` on any screen, the mini card's
    /// own set, and the two help chords. The key handler sits on the window
    /// root, so an input that owns the keys keeps them (typing a space in
    /// Settings stays typing) — the plain keys are gated on `!in_field` for
    /// exactly that reason, since the key arrives here before the input acts on
    /// it and a space in a path would otherwise toggle the timer.
    fn handle_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        // `?` and Ctrl+/ are the sheet. Ctrl+/ stays global (it is the chord
        // the family answers); a bare `?` would be typing in the sound-path
        // field, so it only opens when no text surface owns the keys.
        let in_field = window
            .context_stack()
            .iter()
            .any(|context| context.contains("Input"));
        let help_key = !modifiers.alt
            && !modifiers.platform
            && (event.keystroke.key_char.as_deref() == Some("?")
                || key == "?"
                || (key == "/" && (modifiers.shift || modifiers.control)));
        // the sheet owns the keyboard while it is up: the help chord closes
        // it and nothing behind it fires
        if self.shortcut_open {
            if help_key || key == "escape" {
                self.close_shortcuts(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        // the license is the same kind of layer: Escape puts it away and
        // nothing behind it fires
        if self.about_license_open {
            if key == "escape" {
                self.about_license_open = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        // every plain key below would also be typing while a field has the
        // keyboard: `Space` pausing, `m` collapsing the window and `p` pinning
        // the card are all characters of a sound path
        if !shortcut_takes_key(in_field, &modifiers, help_key) {
            return;
        }
        if help_key {
            self.open_shortcuts(window, cx);
            cx.stop_propagation();
            return;
        }
        match key {
            "space" => {
                self.toggle_timer(cx);
                cx.stop_propagation();
            }
            "m" => {
                self.toggle_mode(window, cx);
                cx.stop_propagation();
            }
            "p" if self.mode == WindowMode::Mini => {
                self.toggle_topmost(window, cx);
                cx.stop_propagation();
            }
            "escape" if self.mode == WindowMode::Mini => {
                self.set_mode(WindowMode::Full, window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    /// Opens the keyboard sheet and gives it the keys, so no shortcut fires
    /// behind the card.
    fn open_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcut_open {
            return;
        }
        self.shortcut_open = true;
        window.focus(&self.shortcut_focus, cx);
        cx.notify();
    }

    /// Closes the sheet and hands the keyboard back to the page root; a focused
    /// element that left the page would otherwise leave the keys dead until
    /// the next click.
    fn close_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shortcut_open {
            return;
        }
        self.shortcut_open = false;
        window.focus(&self.page_focus, cx);
        cx.notify();
    }

    fn render_shortcuts(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let groups = shortcut_groups();
        let page = cx.entity();
        warpui_kit_core::shortcuts::dialog(
            "shortcut-sheet",
            "Keyboard shortcuts",
            &groups,
            &self.shortcut_focus,
            move |_, window, cx| {
                page.update(cx, |this, cx| this.close_shortcuts(window, cx));
            },
        )
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // the ring asks for the next frame only while a bloom plays; the
        // countdown is stepped by the tick, a paused timer leaves the window
        // idle, and a hidden window never animates at all
        if self.blooming(Instant::now()) && window.is_visible() {
            window.request_animation_frame();
        }
        // the OS title states what the window is doing; it is a string, so the
        // words are written and never animated, and it drops them at idle
        let activity = self.activity_word();
        let title = warpui_kit_core::activity::activity_title("Warp Pomodoro", activity.as_deref());
        if self.window_title != title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        let page_focus = self.page_focus.clone();
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(theme::surface())
            .track_focus(&page_focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }));
        let mut page = if self.mode == WindowMode::Mini {
            root.child(self.render_mini(window, cx))
        } else {
            root.child(self.render_titlebar(window, cx)).child(
                div()
                    .id("pomodoro-body")
                    .debug_selector(|| "pomodoro-body".into())
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .child(self.render_rail(cx))
                    .child(self.render_body(window, cx)),
            )
        };
        // the two layers sit over the page: the keyboard sheet, and the GPL
        // card when About's Legal row opened it
        if self.shortcut_open {
            page = page.child(self.render_shortcuts(cx));
        }
        if self.about_license_open {
            page = page.child(self.render_about_license(window, cx));
        }
        page.into_any_element()
    }
}

/// Opens a sibling suite app: the window outlives this one, so the child is
/// reaped on a thread instead of being left as a zombie. Windows gets
/// `CREATE_NO_WINDOW` so a debug-build GUI binary leaves no console behind.
pub(crate) fn launch_sibling(binary: &'static str) {
    let Some(path) = warpui_kit_platform::sibling::launch_path(binary) else {
        tracing::warn!(
            "{binary} is not registered; run the suite installer or `warp-installer register`"
        );
        return;
    };
    let mut command = std::process::Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => tracing::warn!("could not launch {binary}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_minimum_is_the_card_itself() {
        let (min_w, min_h) = min_window_size();
        let (card_w, card_h) = theme::card_size();
        assert_eq!(
            (min_w, min_h),
            (card_w, card_h),
            "the platform's fixed floor is the card's own box: any lower and the \
             card can be shrunk under its fixed design, any higher and a window \
             opened in full mode can never collapse into the card"
        );
    }

    #[test]
    fn an_awake_tick_takes_the_monotonic_delta() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut clock = TickClock::at(start, wall);
        assert_eq!(
            clock.elapsed(
                start + Duration::from_millis(250),
                wall + Duration::from_millis(250)
            ),
            Duration::from_millis(250),
            "a quarter second of awake time is a quarter second"
        );
    }

    #[test]
    fn a_suspend_is_counted_from_the_wall_clock() {
        // the machine slept 20 minutes: the monotonic reading advanced by the
        // tick that follows the wake-up, the wall clock by the sleep as well
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut clock = TickClock::at(start, wall);
        assert_eq!(
            clock.elapsed(
                start + Duration::from_millis(250),
                wall + Duration::from_secs(20 * 60) + Duration::from_millis(250),
            ),
            Duration::from_secs(20 * 60) + Duration::from_millis(250),
            "a sleep the monotonic clock cannot see is the wall delta, so the \
             phase that ended during it reports its transitions instead of \
             waking frozen"
        );
    }

    #[test]
    fn an_ordinary_clock_correction_does_not_move_the_countdown() {
        // NTP (or a person) nudging the wall clock forward by a second while
        // the window keeps ticking is not a sleep: the monotonic path stays
        // authoritative, so the phase does not jump
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut clock = TickClock::at(start, wall);
        assert_eq!(
            clock.elapsed(
                start + Duration::from_millis(250),
                wall + Duration::from_secs(1) + Duration::from_millis(250),
            ),
            Duration::from_millis(250),
            "only a gap that is not the wall clock's ordinary drift counts as sleep"
        );
    }

    #[test]
    fn a_backwards_wall_clock_does_not_stall_the_countdown() {
        let start = Instant::now();
        let mut clock = TickClock::at(start, SystemTime::now());
        // the wall clock went back a minute; the monotonic reading still moved
        let wall = SystemTime::now() - Duration::from_secs(60);
        assert_eq!(
            clock.elapsed(start + Duration::from_secs(1), wall),
            Duration::from_secs(1),
            "a backwards wall clock contributes nothing and the monotonic \
             countdown keeps running"
        );
    }

    #[test]
    fn a_tick_after_a_suspend_reports_the_phase_the_sleep_outlived() {
        // end to end: the window slept through the whole 25-minute work phase
        // and a little more, so the reconciled tick hands the timer enough
        // whole seconds to close the phase — the transition that fires the
        // chime and the history entry — instead of the frozen phase the
        // monotonic clock alone would report
        let mut timer = Timer::new(&Settings::default());
        timer.start();
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut clock = TickClock::at(start, wall);
        let elapsed = clock.elapsed(
            start + Duration::from_millis(250),
            wall + Duration::from_secs(26 * 60) + Duration::from_millis(250),
        );
        let transitions = timer.advance(elapsed.as_secs(), Local::now());
        assert_eq!(transitions.len(), 1, "the phase end the sleep outlived");
        assert_eq!(transitions[0].ended, Phase::Work);
        assert_eq!(transitions[0].seconds, 1500);
        assert_eq!(timer.phase(), Phase::ShortBreak);
    }

    #[test]
    fn a_field_with_the_keyboard_keeps_its_plain_keys() {
        let plain = gpui::Modifiers::default();
        assert!(
            !shortcut_takes_key(true, &plain, false),
            "Space, m and p in the sound-path field are typing, not shortcuts"
        );
        assert!(
            shortcut_takes_key(false, &plain, false),
            "a plain key outside a field is the window's"
        );
        // the help chord stays global where the family expects it
        let control = gpui::Modifiers {
            control: true,
            ..Default::default()
        };
        assert!(shortcut_takes_key(true, &control, true));
        assert!(
            !shortcut_takes_key(true, &plain, true),
            "a bare `?` is a character of a path, so it types"
        );
        // a modified key is never a plain shortcut, in or out of a field
        assert!(!shortcut_takes_key(false, &control, false));
    }

    #[test]
    fn a_fresh_window_title_names_no_paused_session() {
        assert_eq!(
            activity_word(false, false, Phase::Work, 1500),
            None,
            "a window that has only shown the launch default has no session to claim"
        );
        assert_eq!(
            activity_word(true, true, Phase::Work, 1500).as_deref(),
            Some("Work 25:00")
        );
        assert_eq!(
            activity_word(false, true, Phase::Work, 1499).as_deref(),
            Some("Paused 24:59"),
            "a session the user actually stopped keeps the paused form"
        );
    }
}

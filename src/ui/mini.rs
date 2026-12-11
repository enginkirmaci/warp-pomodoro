//! The mini card: the same timer in a small always-on-top window. It carries
//! the countdown, the phase and cycle, and four controls — start/pause,
//! expand to the full window, pin (always on top) and close. The whole card
//! drags the window (a real caption move on Windows) and a double click expands
//! it.
//!
//! Nothing here owns state: it reads the window's timer and settings and calls
//! the same verbs the full pages call, so the door, the snapshot and the
//! history behave exactly as they do in the big window.

use std::time::Instant;

use gpui::prelude::*;
use gpui::{App, ClickEvent, Context, FontWeight, MouseButton, SharedString, Window, div, px};

use crate::settings::WindowMode;
use crate::theme;
use crate::ui::A11y;
use crate::ui::icon;
use crate::ui::timer::clock_text;
use crate::ui::window::{MainWindow, SHOW_TOOLTIPS};

/// How far the pointer must travel after the press before the card becomes a
/// window move: a click stays a click, and so does the second click of the
/// double click that expands the card.
const DRAG_START_DISTANCE: f32 = 3.;

impl MainWindow {
    /// The mini card as the window's whole content.
    pub(crate) fn render_mini(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let running = self.timer.running();
        let remaining = self.timer.remaining_seconds();
        let phase = self.timer.phase();
        let completed = self.timer.completed_in_cycle();
        let every = self.timer.long_break_every();
        let next = self.timer.next_phase();
        let ring = self.ring_state(Instant::now());
        let ink = gpui::Hsla::from(theme::accent());
        let track = gpui::Hsla::from(theme::raised());
        let (pinned, refused) = pin_state(self.settings.always_on_top, self.topmost_taken);

        let phase_line = SharedString::from(format!("{} · {}/{}", phase.label(), completed, every));
        let next_minutes = self.timer.length_of(next) / 60;

        div()
            .id("mini-card")
            .debug_selector(|| "mini-card".into())
            .size_full()
            .flex()
            .items_center()
            .gap_3()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme::hairline())
            .bg(theme::panel())
            // the card is the window: a press that reaches the face is a move
            // once the pointer travels (the controls stop their own presses),
            // and a double click opens the full window. The move starts on the
            // first real movement rather than on the press, so clicking — and
            // the second click of a double click — never becomes a drag.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                    this.card_press = Some(event.position);
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, _| {
                    // a move without the button held is not a drag: drop
                    // whatever a missed release left behind, so a later hover
                    // never moves the card
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.card_press = None;
                        crate::drag::end();
                        return;
                    }
                    let Some(start) = this.card_press else {
                        // the press already became a drag: Windows moves the
                        // window itself and needs each step, the compositor
                        // has the pointer everywhere else
                        crate::drag::update(window);
                        return;
                    };
                    let dx = f32::from(event.position.x - start.x);
                    let dy = f32::from(event.position.y - start.y);
                    if dx * dx + dy * dy < DRAG_START_DISTANCE * DRAG_START_DISTANCE {
                        return;
                    }
                    this.card_press = None;
                    crate::drag::begin(window);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.card_press = None;
                    crate::drag::end();
                }),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, _| {
                this.card_press = None;
                crate::drag::end();
            }))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 {
                    this.set_mode(WindowMode::Full, window, cx);
                }
            }))
            .child(crate::ui::ring::ring(
                theme::scaled(theme::MINI_RING),
                theme::scaled(theme::MINI_RING_THICKNESS),
                ring,
                ink,
                track,
            ))
            .child(
                div()
                    // the card is a fixed design the window can be dragged
                    // down to: a phase line longer than the text factor leaves
                    // room for is clipped inside the rounded face instead of
                    // spilling over its edge
                    .overflow_hidden()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .debug_selector(|| "mini-clock".into())
                            .font_family(theme::code_font())
                            .text_size(px(theme::scaled(theme::MINI_CLOCK)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .truncate()
                            .child(SharedString::from(clock_text(remaining))),
                    )
                    .child(
                        div()
                            .debug_selector(|| "mini-phase".into())
                            .text_size(px(theme::font_micro()))
                            .text_color(theme::text_dim())
                            .truncate()
                            .child(phase_line),
                    )
                    .child(
                        div()
                            .debug_selector(|| "mini-next".into())
                            .text_size(px(theme::font_micro()))
                            .text_color(theme::text_muted())
                            .truncate()
                            .child(SharedString::from(format!("Next: {next_minutes} min"))),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .child(self.mini_button(
                        "mini-toggle",
                        if running {
                            "icons/icon-pause.svg"
                        } else {
                            "icons/icon-play.svg"
                        },
                        if running { "Pause" } else { "Start" },
                        false,
                        false,
                        cx.listener(|this, _, _, cx| this.toggle_timer(cx)),
                    ))
                    .child(self.mini_button(
                        "mini-expand",
                        "icons/icon-expand.svg",
                        "Full screen",
                        false,
                        false,
                        cx.listener(|this, _, window, cx| {
                            this.set_mode(WindowMode::Full, window, cx)
                        }),
                    ))
                    .child(self.mini_button(
                        "mini-pin",
                        "icons/icon-pin.svg",
                        if refused {
                            "Always on top is not supported by this compositor; \
                             the setting is saved"
                        } else if pinned {
                            "Always on top on"
                        } else {
                            "Always on top off"
                        },
                        pinned,
                        refused,
                        cx.listener(|this, _, window, cx| this.toggle_topmost(window, cx)),
                    ))
                    .child(self.mini_button(
                        "mini-close",
                        "icons/icon-window-close.svg",
                        "Close",
                        false,
                        false,
                        cx.listener(|this, _, window, _| {
                            this.flush_exit();
                            window.remove_window();
                        }),
                    )),
            )
            .into_any_element()
    }

    /// One mini control: a small square icon button that stops its own press
    /// from dragging the card. `active` fills it for the pin's on state;
    /// `refused` is the compositor's word that the fill is not available, and
    /// the icon dims to the muted ink instead of the accent.
    fn mini_button(
        &self,
        id: &'static str,
        icon_path: &'static str,
        tooltip: &'static str,
        active: bool,
        refused: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        let color = if active && !refused {
            theme::accent_ink()
        } else {
            theme::text_muted()
        };
        div()
            .id(id)
            .debug_selector(move || id.into())
            .a11y_button(tooltip)
            .cursor_pointer()
            .occlude()
            .flex_shrink_0()
            .size(px(theme::scaled(theme::MINI_BUTTON)))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .when(active && !refused, |button| button.bg(theme::accent_soft()))
            .hover(|button| {
                if active && !refused {
                    button.bg(theme::accent_soft())
                } else {
                    button.bg(theme::raised())
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .when(SHOW_TOOLTIPS, |button| {
                button.tooltip(crate::ui::tooltip_text(tooltip))
            })
            .child(icon(icon_path, px(theme::icon_small()), color))
            .into_any_element()
    }
}

/// The card's pin, from the one platform answer both surfaces read: `pinned`
/// fills the control, `refused` says the pin was wanted and the compositor
/// said no, so the control reads as not honoured instead of lit.
///
/// Until the first answer arrives (`None`) the stored setting is what the card
/// shows, so a fresh window does not flash "unsupported" before the
/// compositor has spoken; `Some(false)` while the setting is off is a refusal
/// of an intent nobody has, and neither state lights anything.
pub(crate) fn pin_state(setting: bool, answer: Option<bool>) -> (bool, bool) {
    let refused = setting && answer == Some(false);
    (setting && !refused, refused)
}

#[cfg(test)]
mod tests {
    use super::pin_state;

    #[test]
    fn the_pin_follows_the_platform_not_the_setting() {
        assert_eq!(
            pin_state(true, Some(true)),
            (true, false),
            "the compositor took the pin, so the control is lit"
        );
        assert_eq!(
            pin_state(true, Some(false)),
            (false, true),
            "the pin was wanted and refused: it reads as not honoured"
        );
        assert_eq!(
            pin_state(true, None),
            (true, false),
            "before the first answer the stored intent is what the card shows"
        );
        assert_eq!(
            pin_state(false, Some(true)),
            (false, false),
            "a pin the user turned off is off, whatever the compositor once took"
        );
        assert_eq!(
            pin_state(false, Some(false)),
            (false, false),
            "a refusal of an intent nobody has is not a hint"
        );
    }
}

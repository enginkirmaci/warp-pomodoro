//! Dragging the mini card by its face.
//!
//! The card moves with the pointer once a press has travelled far enough to be
//! a drag rather than a click. On Linux and macOS the compositor runs that move
//! through `Window::start_window_move`: the window manager takes the pointer for
//! the length of the drag and does it better than this app could.
//!
//! Windows has no such call — its platform hook is the no-op default — and it
//! must not fall back to the caption move either. `DefWindowProcW` with
//! `WM_NCLBUTTONDOWN`/`HTCAPTION` runs the OS's modal move loop on this thread,
//! so the app's own run loop is parked until the user lets go: no tick, no
//! repaint, and the countdown visibly stops for as long as the drag lasts. The
//! card instead moves itself: the pointer and the window's corner are recorded
//! when the drag starts, and every mouse move puts the window at the corner that
//! keeps the pressed point under the pointer (`SetWindowPos`). Nothing blocks,
//! so the tick keeps stepping and the countdown keeps running through the drag.
//! The trade is Aero Snap and the caption's double-click, which a card that is
//! also a click surface cannot have anyway.
//!
//! GPUI captures the mouse on a press and releases it on the release, so moves
//! keep arriving while the pointer is over the window; the update reads the
//! absolute pointer position, so a move that outran it catches up at the next
//! event instead of drifting.

use gpui::Window;

/// Starts a window move from the card's face. The press has already landed in
/// the app (a click or double click may still follow); on Linux and macOS the
/// compositor owns the pointer for the length of the drag. On Windows the move
/// is this module's own until [`end`] and [`update`] are called.
pub(crate) fn begin(window: &Window) {
    #[cfg(windows)]
    {
        windows_drag::begin(window);
    }

    #[cfg(not(windows))]
    {
        window.start_window_move();
    }
}

/// Continues a drag: the one step a Windows move needs, and a no-op where the
/// compositor is moving the window itself.
pub(crate) fn update(window: &Window) {
    #[cfg(windows)]
    {
        windows_drag::update(window);
    }

    #[cfg(not(windows))]
    {
        let _ = window;
    }
}

/// Ends the Windows drag; a no-op where the compositor owns it. Called on the
/// release and when a press starts elsewhere, so a missed release cannot leave
/// the card following every later hover.
pub(crate) fn end() {
    #[cfg(windows)]
    {
        windows_drag::end();
    }
}

/// The corner a dragged window belongs at: the corner it started from, moved by
/// the pointer's own travel. Every step is measured from where the press
/// landed, never from the previous event, so a move the app did not receive
/// cannot make the card drift — the next one simply lands on the right spot.
#[cfg(any(windows, test))]
fn dragged_corner(corner: (i32, i32), from: (i32, i32), to: (i32, i32)) -> (i32, i32) {
    (corner.0 + (to.0 - from.0), corner.1 + (to.1 - from.1))
}

#[cfg(windows)]
mod windows_drag {
    use std::cell::Cell;

    use gpui::Window;
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };

    /// Where the drag started: the pointer and the window's own corner at the
    /// press, both in physical screen pixels. Every step is a delta from these,
    /// so a move the app never received cannot make the card drift.
    #[derive(Clone, Copy)]
    struct Grab {
        pointer: (i32, i32),
        corner: (i32, i32),
    }

    thread_local! {
        // one drag at a time, and the pointer lives on the UI thread
        static GRAB: Cell<Option<Grab>> = const { Cell::new(None) };
    }

    pub(super) fn begin(window: &Window) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let (mut rect, mut pointer) = (RECT::default(), POINT::default());
        // SAFETY: both are plain out-parameters, and the HWND is the window this
        // card draws into; neither call keeps a reference to them.
        let placed =
            unsafe { GetWindowRect(hwnd, &mut rect).is_ok() && GetCursorPos(&mut pointer).is_ok() };
        if !placed {
            return;
        }
        GRAB.with(|slot| {
            slot.set(Some(Grab {
                pointer: (pointer.x, pointer.y),
                corner: (rect.left, rect.top),
            }))
        });
    }

    /// One step of the drag: the corner that keeps the pressed point of the card
    /// under the pointer. The button is read here as well, so a release whose
    /// event never reached the card still ends the move.
    pub(super) fn update(window: &Window) {
        let Some(grab) = GRAB.with(|slot| slot.get()) else {
            return;
        };
        if !held() {
            end();
            return;
        }
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let mut pointer = POINT::default();
        // SAFETY: a plain out-parameter, as above.
        if unsafe { GetCursorPos(&mut pointer) }.is_err() {
            return;
        }
        let (x, y) = super::dragged_corner(grab.corner, grab.pointer, (pointer.x, pointer.y));
        // A move must not resize, restack or steal the focus back: this is the
        // drag the window is already in, and the flags say so.
        // SAFETY: the HWND is GPUI's live handle for this window, and a null
        // insert-after is what SWP_NOZORDER documents.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub(super) fn end() {
        GRAB.with(|slot| slot.set(None));
    }

    /// Whether the left button is still down. The high bit of `GetAsyncKeyState`
    /// is the physical state, which is the one a move must follow: a swallowed
    /// release is still a release.
    fn held() -> bool {
        // SAFETY: no arguments and no state kept between calls.
        unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 }
    }

    fn hwnd(window: &Window) -> Option<HWND> {
        use raw_window_handle::RawWindowHandle;

        let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        Some(HWND(win32.hwnd.get() as *mut core::ffi::c_void))
    }
}

#[cfg(test)]
mod tests {
    use super::dragged_corner;

    #[test]
    fn a_drag_keeps_the_pressed_point_under_the_pointer() {
        let corner = (100, 200);
        assert_eq!(
            dragged_corner(corner, (50, 60), (50, 60)),
            corner,
            "a press that has not travelled moves nothing"
        );
        assert_eq!(
            dragged_corner(corner, (50, 60), (70, 85)),
            (120, 225),
            "the corner follows the pointer one for one"
        );
        assert_eq!(
            dragged_corner(corner, (50, 60), (30, 40)),
            (80, 180),
            "and back, the same way"
        );
    }
}

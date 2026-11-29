//! ui module: the window, the mini card, its four pages and the countdown ring.
//! The titlebar controls are the family's, from `warpui_kit_core::shell`.

pub mod about;
pub mod history;
pub mod mini;
pub mod ring;
pub mod settings;
pub mod timer;
pub mod window;

pub use warpui_kit_core::tooltip::tooltip_text;
pub use warpui_kit_core::{A11y, icon};

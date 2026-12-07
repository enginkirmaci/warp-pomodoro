//! The alert chime: this app's words over the family's one player.
//!
//! The player itself — the bundled PCM WAV, the first of `pw-play`/`paplay`/
//! `aplay` on Unix, `PlaySoundW` on Windows, `afplay` on macOS, and the
//! percentage-volume rescale — moved to `warpui_kit_platform::alert`, because
//! warp-agent needs the same bell for a silent agent and a second copy is the
//! shape the suite keeps collapsing (ADR-0013).
//!
//! What stays here is the part that is Pomodoro's own: a phase end may play a
//! **custom** file the person picked, and a path that no longer exists falls
//! back to the bundled chime instead of going silent. That policy is this
//! app's settings screen, so this module is a resolver over the kit's player.
//!
//! The settings gate the alert: [`play`] returns early unless the switch is on
//! and the volume is above zero.

use std::path::{Path, PathBuf};

use crate::settings::{SOUND_VOLUME_MAX, Settings};

/// Why a play attempt could not be made; the settings page shows the same
/// string when the Test button fails.
pub type SoundError = String;

/// Plays the configured alert on the calling thread's behalf. Never blocks on
/// the player (it is spawned) and never panics.
pub fn play(settings: &Settings) {
    if !settings.sound_enabled || settings.sound_volume == 0 {
        return;
    }
    if let Err(err) = play_now(settings) {
        // one line per session: a missing player must not fill the log every
        // 25 minutes
        if warn_once() {
            tracing::warn!("alert sound unavailable: {err}");
        }
    }
}

/// Plays the configured alert and reports a failure (the Test button uses
/// this, so it also works while the switch is off).
pub fn play_now(settings: &Settings) -> Result<(), SoundError> {
    // the volume is the mute: at 0 there is nothing to hand a player
    if settings.sound_volume == 0 {
        return Ok(());
    }
    let file = resolve_file(settings)?;
    warpui_kit_platform::alert::play_path(&file, settings.sound_volume.min(SOUND_VOLUME_MAX))
}

/// The file the alert would play: the custom path when it exists, else the
/// bundled chime.
pub fn resolve_file(settings: &Settings) -> Result<PathBuf, SoundError> {
    let custom = settings.sound_path.trim();
    if !custom.is_empty() {
        let path = expand_home(custom);
        if path.is_file() {
            return Ok(path);
        }
        tracing::warn!(
            "the configured sound {} does not exist; the bundled chime plays",
            path.display()
        );
    }
    bundled_file()
}

/// The bundled chime, extracted into the suite's shared assets folder by the
/// kit's player (`~/.warp/assets/chime.wav`), so every app that rings shares
/// the one copy.
pub fn bundled_file() -> Result<PathBuf, SoundError> {
    warpui_kit_platform::alert::bundled_file()
}

/// `~/Music/ding.wav` → the home-joined path. Only a leading `~` is special;
/// everything else is taken as written.
fn expand_home(value: &str) -> PathBuf {
    if let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(value)
}

/// Plays `path` at `percent` of its recorded level. Kept as the probe seam: the
/// kit owns the player, but a test still asks this app what it would hand it.
pub fn play_file(path: &Path, percent: u8) -> Result<(), SoundError> {
    warpui_kit_platform::alert::play_path(path, percent)
}

/// True the first time it is called: the alert path's failure log line.
fn warn_once() -> bool {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_custom_path_is_taken_as_written_and_a_missing_one_falls_back() {
        let dir = std::env::temp_dir().join(format!("warp-pomodoro-sound-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ding.wav");
        std::fs::write(&file, b"RIFF").unwrap();

        let custom = Settings {
            sound_path: file.to_string_lossy().to_string(),
            ..Settings::default()
        };
        assert_eq!(resolve_file(&custom), Ok(file.clone()));

        let missing = Settings {
            sound_path: dir.join("nope.wav").to_string_lossy().to_string(),
            ..Settings::default()
        };
        assert_eq!(resolve_file(&missing), bundled_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_bundled_chime_lands_in_the_suite_assets_folder() {
        let path = bundled_file().expect("the chime writes");
        assert!(path.is_file());
        assert_eq!(path, warpui_kit_platform::alert::chime_file());
    }

    #[test]
    fn a_home_relative_path_takes_the_home_join() {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        if home.as_os_str().is_empty() {
            return;
        }
        assert_eq!(expand_home("~/Music/ding.wav"), home.join("Music/ding.wav"));
        // only a leading `~` is special
        assert_eq!(expand_home("/abs/ding.wav"), PathBuf::from("/abs/ding.wav"));
    }

    #[test]
    fn the_volume_is_the_mute_and_asks_for_no_player() {
        let settings = Settings {
            sound_volume: 0,
            ..Settings::default()
        };
        assert_eq!(play_now(&settings), Ok(()));
    }
}

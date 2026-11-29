# warp-pomodoro — agent instructions

Read [`../warp-suite/AGENTS.md`](../warp-suite/AGENTS.md) first. This file adds
only the app-specific facts. The user-facing description is in
[`README.md`](README.md).

## Shape

One crate, `warp-pomodoro`, with a real library boundary: `src/lib.rs` exposes
the modules and the binary is a thin bootstrap. The probes build the real
`MainWindow` through that boundary. There is no `crates/` split.

## Where things live

- `src/main.rs` — the launch parser, startup order and the one window.
- `src/timer.rs` — the headless state machine: phases, remaining time, the
  cycle counter, completion and skip rules, the snapshot and the day counts.
  Display-free, I/O-free and clock-free; the UI tick owns both clocks and hands
  it whole seconds, so its unit tests drive it a second at a time.
- `src/settings.rs` — `~/.warp/pomodoro/settings.json` through the platform
  store: versioned snake_case, unknown keys preserved, clamped on load. Carries
  the window mode, each mode's saved box, the always-on-top intent and the
  sound switch and volume beside the timer knobs.
- `src/sound.rs` — the alert chime: the bundled WAV written beside the
  settings, the system player (`pw-play`/`paplay`/`aplay`, `PlaySoundW`,
  `afplay`), the custom-file fallback, and the volume: a PCM WAV is scaled to
  `settings.sound_volume` percent into `chime-<n>.wav` before it is handed to
  the player (no player argument carries a volume; `PlaySoundW` has none).
  Failures log once, never block.
- `src/drag.rs` — the mini card's move: `start_window_move` on Linux/macOS,
  and on Windows the caption `WM_NCLBUTTONDOWN` the platform hook does not
  send. See "Window modes and motion".
- `src/topmost.rs` — the always-on-top intent per platform: `SetWindowPos` on
  Windows, Hyprland's own IPC on Linux (float the card by its address, pin it
  when the setting is on), unsupported elsewhere (the setting is stored and
  the Settings page says so).
- `src/history.rs` — `~/.warp/pomodoro/history.json`: completed sessions,
  newest last, capped at the last 500 completed work sessions.
- `src/state.rs` — the `state.json` writer: the file records the timer's
  **edges** — start, pause, reset, skip, a phase end, a settings change — plus
  one paused snapshot on a clean exit. The countdown's second-by-second
  remainder is never written: it only moves by design, the live number is what
  the door answers, and a `status` poll from a door client is not a change
  (`CommandKind::changes_state`). So `updated_at` is when the state last moved,
  not a heartbeat, and a running session costs zero writes between its edges.
- `src/ipc.rs` — the door server (thread + `std::net` + `std::sync::mpsc` to
  the UI tick), the blocking `Client`, and `try_forward`.
- `src/instance.rs` — the one-window lock: a `try_lock` on
  `instance.lock` in the app folder, held for the process's life, so a second
  timer cannot race the live one's `state.json`, settings and endpoint.
- `src/notify.rs` — the phase-end desktop notification (`notify-send` on
  Linux, `tauri-winrt-notification` on Windows).
- `src/ui/window.rs` — the titlebar, the rail, the 250 ms tick, the door
  command pump, the mode switch (full/mini), the window box tracking and the
  frame driver. The tick reconciles the monotonic clock with the wall clock
  (`TickClock`), so a suspend that outlived a phase reports its transitions
  instead of waking frozen.
- `src/ui/ring.rs` — the countdown ring: the arc maths (unit tested), the head
  dot and the bloom, painted through `PathBuilder` + `paint_path`.
- `src/ui/mini.rs` — the mini card layout and its four controls.
- `src/ui/{timer,history,settings,about}.rs` — the four pages.
- `src/paths.rs`, `logging.rs`, `assets.rs`, `theme.rs` — the recipe wrappers.

## Launch contract

```text
warp-pomodoro [--start] [--version|-V]
```

- Bare launch opens the window, paused at the start of a work phase. A session
  is never persisted as running across launches.
- `--start` starts (or resumes) a work session at window open. Warp Station
  uses it instead of the door when the app is down.
- `--version` / `-V` prints the family version line, first, before forwarding.
- A second launch forwards `focus` and exits before logging or migration.
- A launch that finds no live door but a held instance lock (the running
  window's door failed to bind) exits with one sentence instead of opening a
  second timer.
- Unknown args are ignored so a stale desktop shortcut never blocks the
  window.

## Window modes and motion

- The window opens in `settings.window_mode` (the first run opens the full
  window) and remembers each mode's box; `WARP_POMODORO_MODE=full|mini`
  overrides the mode for one launch (the capture hook, read once).
- The window is created with the **card's own box** as its minimum size on
  every platform, not the full window's and not a lower floor. The minimum is
  fixed at creation — Wayland from the first surface, Windows from
  `WM_GETMINMAXINFO` — and this GPUI rev has no runtime setter, so a
  full-window floor means a window opened in full mode can never shrink into
  the card: it stays at 420×480 and the card draws in the middle of a large
  empty box (the bug seen on Windows). A floor *below* the card is the other
  half: the card is a fixed design, so a smaller box shrinks the window under
  it and its nowrap meta lines spill over the rounded edge. The card's own
  `theme::card_size()` is the only value that is neither too big to collapse
  nor too small to draw, and the two meta lines truncate with an ellipsis as a
  second guard for a non-1 text factor.
- The card is a fixed design, not a resizable panel: its box is
  `theme::card_size()` (the scaled `MINI_W`×`MINI_H`) both at launch and on a
  mode switch, and only *where* it sat is restored from the settings. A box
  sampled by the tick before a mode's resize landed is never saved as the
  card's, so one doubled box cannot seed every later launch.
- Switching modes saves the old box, writes the new mode, asks the platform
  for the new intent (float/pin on Linux, topmost on Windows) and resizes.
  The tick tracks `window.bounds()` every quarter second, so a drag or resize
  is never lost; the close saves the settings file.
- The card's face is a drag surface: a press arms it and the first movement
  beyond 3 px starts the window move, so a click (and the second click of the
  double click that expands) stays a click. On Linux/macOS that is GPUI's
  `start_window_move`; on Windows that call is a no-op, so `src/drag.rs` sends
  the caption move itself. The card is not a `WindowControlArea::Drag`: that
  would hand a double click to the OS maximize instead of the expand.
- The countdown does not animate at the display's rate. The ring steps once a
  second with the tick (a 25-minute phase turns the arc 0.24° a second, so
  interpolating it only bought a full-window repaint per refresh), and
  `cx.notify` fires only when the shown second, the phase or the cycle moves.
  Animation frames are requested for the phase-end bloom alone, and never
  while the window is hidden: a paused timer draws none, and a running one
  draws about one a second. The kit's `motion::reduced()` keeps the ring
  static (no bloom, no pulse).
- The tick's clock is monotonic **plus** wall time (`TickClock`): `Instant` is
  `CLOCK_MONOTONIC` on Linux and the performance counter on Windows, so neither
  advances across a system suspend and a phase that ended asleep would wake
  frozen. A wall delta more than `SUSPEND_GAP` (2 s) ahead of the monotonic one
  is sleep (or a clock set forward) and is counted; everything else uses the
  monotonic delta, so an NTP correction or a backwards clock cannot skip or
  stall a phase. The suspend case is unit-tested here and the phase it closes
  is covered by the timer's own test.

## Data and door contract

- Everything lives under `~/.warp/pomodoro/` (`paths::app_dir("pomodoro")`):
  `settings.json`, `history.json`, `state.json`, `ipc.port` + `ipc.token`.
- `state.json` carries exactly the snapshot fields plus `schema_version`:
  `phase` (`work`/`short_break`/`long_break`), `running`, `remaining_seconds`,
  `phase_seconds`, `long_break_every`, `completed_in_cycle`, `today_work`,
  `week_work`, `updated_at` (RFC 3339 local) and `version`.
- The door is the family framing from `warpui_kit_platform::door`:
  `{"auth": token}` → `{"ok": true}`, then one request line
  `{"id", "cmd"}` and one answer frame. `ping` is answered by the door thread
  with `protocol: 1`, `app: "warp-pomodoro"`, the version and the pid — not
  warp-agent's `door::PROTOCOL`.
- The command vocabulary is `ping`, `status`, `start`, `pause`, `reset`,
  `skip`, `focus`. The UI tick applies each state command and answers with the
  fresh snapshot; the endpoint files are removed on a clean exit.
- The token is regenerated on every launch and never logged.

## Tests

```sh
cargo test -p warp-pomodoro
cargo build -p warp-pomodoro
```

### Build output

`target/` is a **symlink** to the suite's shared build cache
(`~/.cache/warp-suite/target`), so a standalone `cargo build` here and a build
through `warp-suite/apps/<app>` reuse one dependency tree instead of compiling
the gpui graph twice. Two consequences:

- `[profile.dev] debug = "line-tables-only"` in this app's `Cargo.toml` must
  stay identical to warp-suite's root `[profile.dev]`. Cargo keys a crate's
  fingerprint on the resolved profile, so a different setting makes every
  shared dependency compile a second time. Set `debug = 2` temporarily only
  when a session needs gdb/lldb variable inspection.
- `cargo clean` here removes the **symlink**, not the cache: the next build
  then creates a real `target/` on the slow disk. Re-link with
  `ln -s ~/.cache/warp-suite/target target` (or run
  `warp-suite/scripts/dev/link-apps.sh`, which manages these links).

`.vscode/` carries the F5 setup for this checkout: a `cargo build` task and a
gdb (Linux) / cppvsdbg (Windows) launch config that reads the binary from
`target/debug/`.

`.cargo/config.toml` (gitignored, machine-local) points the warpui-kit crates
at the sibling `warp-suite/kits/` checkout with cargo's `paths` override, so a
build here uses the same kit sources as a build through
`warp-suite/apps/<app>` and the two share the compiled kit artifacts. Kit
breakpoints resolve to `kits/`, not to a `~/.cargo/git/checkouts` copy.
`Cargo.toml` and `Cargo.lock` keep the pinned tag, so CI's `--locked` build is
unaffected; delete the file to build against the tag again.

- `src/timer.rs` unit tests cover the state machine, the cycle, skip/auto-start
  rules and the day counts; `ui/window.rs` adds the tick clock's suspend/drift
  cases, the idle title and the key gate.
- `tests/settings_probe.rs` — the versioned store, defaults, clamping,
  unknown-key preservation and one-time import, under a scratch HOME.
- `tests/window_probe.rs` — the real window: the rail reaches History/Settings/
  About, Start flips to Pause and writes the snapshot, a step writes the
  settings file.
- `tests/mini_probe.rs` — the card collapses, expands and remembers the mode.
- `tests/keys_probe.rs` — a focused field keeps `Space`/`m` as typing, a typed
  sound path is written on the tick (not per keystroke), and a fresh window's
  OS title is the idle form.
- `tests/door_probe.rs` — a wrong token is refused, `ping` answers locally, and
  status/start/pause/skip round-trip through a fake UI tick against the real
  server in a temp dir.
- The capture hook is `WARP_POMODORO_PAGE=timer|history|about|settings`, read
  once at window construction.

## App-specific contracts

- Warp Station's Pomodoro section is the door's only client: it polls `status`
  once a second while its section is on screen, falls back to `state.json`
  when the door is down, and launches `--start` for its Start verb. The
  snapshot fields, the command names and the `--start` flag are one contract —
  change both sides together.
- Durations, the long-break cycle, auto-start and notifications live in this
  app's settings, never in Warp Station.
- Text size and palette come from `~/.warp/ui.json` through warpui-kit-core;
  this app stores neither and its accent follows the live ramp.
- The About screen lists the five suite members; Pomodoro is the current app.

## Do not

- Add a second workspace, lockfile, palette or accent picker.
- Build `~/.warp` paths by hand; use `AppPaths` / `warpui_kit_platform::paths`.
- Keep the timer's state in the UI instead of `src/timer.rs`; the state machine
  must stay display-free and I/O-free.
- Add a file watcher for `state.json` or `~/.warp/ui.json`.
- `unwrap` in a render path.

## Public history and secrets

- Never commit a token, PAT, password, private IP, Wi-Fi SSID, home path or
  personal email in file content. Use placeholders in docs and examples.
- Pass credentials through GitHub Actions secrets only; never echo or log
  them.

  Before publishing, force-pushing or adding a remote, run this over the
  current tree and every ref:

  ```sh
  git grep -n -i -E '192\.168\.[0-9]+\.[0-9]+|10\.[0-9]+\.[0-9]+\.[0-9]+|/home/[a-z]+|ghp_|gho_|github_pat_|ghs_' -- .
  ```

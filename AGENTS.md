# warp-pomodoro — agent instructions

Read [`../warp-suite/AGENTS.md`](../warp-suite/AGENTS.md) first. This file adds
only the app-specific facts. The user-facing description is in
[`README.md`](README.md).

## Shape

One crate, `warp-pomodoro`, no `crates/` split. `src/lib.rs` is the probe
boundary; the binary is a thin bootstrap. `src/timer.rs` is the headless state
machine — display-free, I/O-free and clock-free — and `src/state.rs` writes
`state.json` on the timer's **edges** only, so a running session costs no
writes between them and `updated_at` is not a heartbeat.

## Launch contract

```text
warp-pomodoro [--start] [--version|-V]
```

- Bare launch opens the window, paused at the start of a work phase; a session
  is never persisted as running across launches.
- `--start` starts or resumes a work session at window open — Warp Station
  uses it instead of the door when the app is down.
- `--version` / `-V` prints the family version line first, before forwarding.
- A second launch forwards `focus` and exits; a launch that finds no live door
  but a held instance lock exits with one sentence instead of opening a second
  timer. Unknown args are ignored so a stale shortcut never blocks the window.

## Window modes and motion

- The window opens in `settings.window_mode` and remembers each mode's box;
  `WARP_POMODORO_MODE=full|mini` overrides it for one launch.
- **The window is created with the card's own box as its minimum size**, never
  the full window's and never a lower floor. The minimum is fixed at creation
  and this GPUI rev has no runtime setter, so a full-window floor means a
  window opened in full mode can never shrink into the card, and a floor below
  it shrinks the window under a fixed design whose meta lines then spill over
  the rounded edge.
- Switching modes saves the old box, writes the new mode, asks the platform for
  the new intent and resizes; the tick tracks `window.bounds()` every quarter
  second.
- The card's face is a drag surface, not a `WindowControlArea::Drag` — that
  would hand a double click to the OS maximize instead of the expand.
- **The Windows drag is the app's own `SetWindowPos` loop, never the OS caption
  move.** `DefWindowProcW` with `WM_NCLBUTTONDOWN`/`HTCAPTION` runs a modal
  move loop on the UI thread, which parks the run loop for the length of the
  drag: no tick, no repaint, and the countdown visibly stops until the button is
  released. The card records the pointer and its corner at the press and moves
  on every mouse move instead; Linux and macOS keep the compositor's own move.
- The countdown steps once a second with the tick, not at the display's rate;
  `cx.notify` fires only when the shown second, the phase or the cycle moves,
  and animation frames are for the phase-end bloom alone.
- **The activity chip's spinner is capped, and that is the only frame source
  on this window besides the bloom.** `motion::spinner` is
  `Animation::new(SPIN).repeat()` with no frame cap, which scheduled a frame
  per display refresh for the whole of every running phase — against the rule
  above. The kit has `motion::spinner_at` now, and the chip passes
  `CHIP_SPINNER_FPS` (12): at 800 ms per turn a frame advances ~37°, which
  still reads as a turn, while the display's 60 would be five times the cost
  for no visible gain. Do not drop the cap to get a smoother glyph.
- **The tick's clock is monotonic plus wall time** (`TickClock`): neither
  `Instant` nor the performance counter advances across a system suspend, so a
  wall delta beyond `SUSPEND_GAP` is sleep and is counted, while an NTP
  correction cannot skip or stall a phase.

## Data and door contract

- Everything lives under `~/.warp/pomodoro/`: `settings.json`, `history.json`,
  `state.json`, `ipc.port` + `ipc.token`.
- `state.json` is the snapshot plus `schema_version`: `phase`, `running`,
  `remaining_seconds`, `phase_seconds`, `long_break_every`,
  `completed_in_cycle`, `today_work`, `week_work`, `updated_at`, `version`.
- The door is the family framing from `warpui_kit_platform::door`.
  `ping` answers with `protocol: 1`, `app: "warp-pomodoro"`, the version and
  the pid — not warp-agent's `door::PROTOCOL`. The vocabulary is `ping`,
  `status`, `start`, `pause`, `reset`, `skip`, `focus`; the endpoint files are
  removed on a clean exit and the token is never logged.

## Tests

`cargo test -p warp-pomodoro` runs the probes; the capture hook is
`WARP_POMODORO_PAGE=timer|history|about|settings`.

The shared build cache and the `.cargo/config.toml` kit override are in
[`local-setup.md`](../warp-suite/docs/agents/local-setup.md).

## App-specific contracts

- Warp Station's Pomodoro section is the door's only client: it polls `status`
  once a second while its section is on screen, falls back to `state.json` when
  the door is down, and launches `--start` for its Start verb. The snapshot
  fields, the command names and the `--start` flag are one contract — change
  both sides together.
- Durations, the long-break cycle, auto-start and notifications live in this
  app's settings, never in Warp Station.
- Text size and palette come from `~/.warp/ui.json` through warpui-kit-core;
  this app stores neither and its accent follows the live ramp.

## Do not

- Add a second workspace, lockfile, palette or accent picker.
- Build `~/.warp` paths by hand; use `AppPaths` / `warpui_kit_platform::paths`.
- Keep the timer's state in the UI instead of `src/timer.rs`; the state machine
  must stay display-free and I/O-free.
- Add a file watcher for `state.json` or `~/.warp/ui.json`.
- `unwrap` in a render path.

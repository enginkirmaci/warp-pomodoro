# warp-pomodoro

A Pomodoro focus timer with a countdown ring, a mini always-on-top card, and a
live page in [Warp Station](https://github.com/enginkirmaci/warp-station)'s
rail.

Part of the [warp suite](https://github.com/enginkirmaci/warp-suite). Rust and
GPUI.

The install bundle, the per-app release assets and the app table are in
[warp-suite's README](https://github.com/enginkirmaci/warp-suite#the-suite).

![Warp Pomodoro: the countdown ring in the middle of a work session](docs/screenshots/timer.png)

## Run

```sh
cargo run            # debug build
cargo test           # unit tests and headless UI probes
```

The first build fetches GPUI from the zed git repository and takes a while. It
needs the usual Wayland/Vulkan development packages.

## What it does

- **Work, short break and long break on one clock.** The durations, the
  long-break cycle, whether breaks and focus sessions start on their own, and
  the desktop notification switch all live in the settings. A work session
  counts as complete when the clock reaches zero; a skip moves on without
  counting it.
- **The timer page** is a countdown ring that drains with the phase, the large
  mono countdown, the phase, the cycle dots, today's and the week's completed
  focus sessions, a Start/Pause primary and Reset/Skip secondaries. A phase end
  plays a short chime and a ring bloom; reduced motion keeps the ring static.
- **The mini card** is the same timer in a small always-on-top window: the
  ring, the countdown, the phase and cycle, and four controls. The whole card
  drags the window and a double click expands it.
- **History** shows today's sessions and the seven-day summary as one bar row
  per day. Completed sessions are logged, capped at the last 500 work sessions.

![Warp Pomodoro: today's sessions and the seven-day summary](docs/screenshots/history.png)

- **A live Warp Station page**: while the app runs it publishes a
  token-authenticated door, so Station's Pomodoro section reads the live state
  and drives Start/Pause/Reset. Station falls back to the state file when this
  app is closed.

## Launch contract

```
warp-pomodoro [--start] [--version|-V]
```

| Flag | What it does |
| --- | --- |
| *(bare)* | opens the window, paused at the start of a work phase |
| `--start` | starts or resumes a work session as soon as the window opens |
| `--version`, `-V` | prints the family version line and exits |

Unknown arguments are ignored, so a stale desktop shortcut never blocks the
window. `WARP_POMODORO_MODE=full` or `=mini` overrides the saved window mode
for one launch. A second launch forwards `focus` to the running window and
exits; one that cannot reach the window (a launch whose door failed to bind)
exits with a sentence rather than opening a second timer over the same files.

## Where it keeps its files

| Path | What |
| --- | --- |
| `~/.warp/pomodoro/settings.json` | the versioned settings |
| `~/.warp/pomodoro/history.json` | the completed sessions |
| `~/.warp/pomodoro/state.json` | the live snapshot, written on every edge |
| `~/.warp/pomodoro/ipc.port`, `ipc.token` | the door endpoint |
| `~/.warp/pomodoro/instance.lock` | the one-window lock, held while the app runs |
| `~/.warp/logs/` | the suite's shared rolling logs |

`state.json` is written on every **edge** — start, pause, reset, skip, a phase
end, a settings change — so a running session costs zero writes between them.
`updated_at` is when the state last moved, not a heartbeat; the live countdown
is what the door answers.

## License

GPL-3.0. See [LICENSE](LICENSE).

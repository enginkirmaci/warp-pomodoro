# warp-pomodoro

A Pomodoro focus timer with a countdown ring, a mini always-on-top card, and a
live page in [Warp Station](https://github.com/enginkirmaci/warp-station)'s
rail.

Part of the [warp suite](https://github.com/enginkirmaci/warp-suite). Rust and
GPUI.

## Install

The normal way is the suite bundle, which installs every warp app at once:

- **Linux** — download `warp-suite-<version>-linux.tar.gz` from the
  [suite release](https://github.com/enginkirmaci/warp-suite/releases), extract
  it, and run `./install.sh`. Binaries go to `~/.local/bin`, desktop entries
  and icons to `~/.local/share`; everything is per-user, no root needed.
- **Windows** — download `warp-suite-<version>-windows-x64.zip`, extract it,
  and run `install.cmd`. It installs under
  `%LOCALAPPDATA%\Programs\warp-suite` with a Start Menu folder. The same ZIP
  is portable: run the executables under `apps\` without installing.

warp-pomodoro also ships on its own: the Linux tarball and the Windows portable
zip and installer are on
[this repository's releases](https://github.com/enginkirmaci/warp-pomodoro/releases).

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

## Siblings

| App | What it adds |
| --- | --- |
| [warp-station](https://github.com/enginkirmaci/warp-station) | the workbench whose rail page shows this timer live |
| [warp-agent](https://github.com/enginkirmaci/warp-agent) | the chat client |
| [warp-notes](https://github.com/enginkirmaci/warp-notes) | per-repo markdown notes |
| [warp-flow](https://github.com/enginkirmaci/warp-flow) | the workflow engine |
| [warp-snapit](https://github.com/enginkirmaci/warp-snapit) | the Windows zone snapper |

## Build and package

```sh
cargo build --release
```

The `release` workflow packages this repository alone: on Linux it stages the
binary, the desktop entry and the hicolor icons into a tarball; on Windows it
writes the portable zip and the Inno Setup installer. The assets stay here
under `packaging/`.

## License

GPL-3.0. See [LICENSE](LICENSE).

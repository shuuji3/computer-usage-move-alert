# computer-usage-move-alert

A tiny resident daemon that watches how long this Linux machine has been **in
use** (keyboard/mouse input) and, after a configurable stretch of continuous
use, pushes a "move!" notification to a self-hosted
[ntfy](https://ntfy.sh) topic. It keeps nudging on an interval while you keep
using the computer, and resets when you take a real break.

The notification path is daemon → ntfy → Android → Garmin watch (the phone's
notification mirroring handles the last hop).

> [!WARNING]
> **Only the X11 backend has been runtime-tested yet.** The GNOME-Wayland (Mutter
> `IdleMonitor`) and KDE-Wayland (`ext-idle-notify-v1`) paths are implemented and
> compile, but have not been tested on a real Wayland/compositor session.
> Treat the non-X11 paths as unverified until tested on the target desktop.

## What it measures

**Continuous use, not idleness.** The idle timer returned by the OS is used only
as a signal:

- input is recent (idle shorter than `break_seconds`) → the computer is **in use**
  → accumulate "used" time;
- used time reaches `active_minutes` → send "move", then every `repeat_minutes`
  while still in use;
- no input for at least `break_seconds` (a real break) → reset the timer.

So a brief pause to read or think does not reset the count; only stepping away
for `break_seconds` does.

## How idle is read

Two backends, chosen automatically at startup:

| Session | Idle source |
|---|---|
| X11 (any desktop) | XScreenSaver `ms_since_user_input` (via the `system-idle-time` crate) |
| GNOME on Wayland | Mutter `IdleMonitor.GetIdletime` (via `system-idle-time`) |
| KDE Plasma on Wayland | `ext-idle-notify-v1` (KWin has no D-Bus idle counter) |

No root, no `input`-group membership, no raw `/dev/input`. Every backend talks
to the already-running desktop/compositor as your user. The Wayland paths are
designed for a Kubuntu/Wayland move but are untested (see the warning above).

## Notification channels

Delivery is pluggable: each channel implements one trait and every enabled
channel gets every alert.

| Channel | Transport | Needs |
|---|---|---|
| `ntfy` | HTTP POST to an ntfy topic | an ntfy server + topic (and token, if private) |
| `desktop` | `org.freedesktop.Notifications` over the session D-Bus | a session bus and a notification daemon (GNOME, KDE, Xfce, dunst, mako, …) |

`desktop` talks D-Bus directly through `notify-rust`, so **`notify-send` does not
need to be installed**. It inherits the ntfy title/body/priority by default;
`[desktop].title` and `[desktop].message` override the text, `urgency` overrides
the priority mapping, and `timeout_ms`/`icon`/`app_name` tune the bubble.

A failing channel logs a warning (`desktop: ...`, `ntfy: ...`) and the other
channels still deliver. Quiet hours apply to all channels; `--test` ignores them.

## Build & install

```sh
cargo test                 # 8 unit tests
cargo build --release
cargo install --path .     # installs ~/.cargo/bin/computer-usage-move-alert
```

Requires a recent Rust (pinned in `rust-toolchain.toml` as `1.99.1`).

## Configuration

Copy `config.example.toml` to
`~/.config/computer-usage-move-alert/config.toml` and edit:

```toml
[channels]
enabled = ["ntfy"]      # ntfy | desktop

[ntfy]
server  = "https://ntfy.shuuji3.xyz"
topic   = "move-alert"
# token = ""            # optional; also COMPUTER_USAGE_MOVE_ALERT_NTFY_TOKEN
message = "🚶 You've been at the computer for {minutes} min — stand up and move!"
title   = "Move alert"
# priority = "default"  # min | low | default | high | max

[behavior]
active_minutes = 30     # first nudge after this much continuous use
repeat_minutes = 5      # re-nudge every this many minutes while still using it
break_seconds = 300     # idle this long counts as a break and resets the timer
break_message = "Break complete. You can use the computer again."  # sent once when a break completes
quiet_start   = ""      # optional "HH:MM", e.g. "23:00"
quiet_end     = ""      # optional "HH:MM", e.g. "07:00" (may wrap midnight)
poll_seconds  = 30      # poll interval for X11/GNOME backends

# native Linux desktop notifications (only used when "desktop" is enabled)
[desktop]
# app_name   = "computer-usage-move-alert"
# icon       = ""
# urgency    = "normal" # low | normal | critical; defaults to the ntfy priority
# timeout_ms = 10000
# title      = ""       # defaults to ntfy.title
# message    = ""       # defaults to ntfy.message
```

Environment overrides (handy for secrets):

- `COMPUTER_USAGE_MOVE_ALERT_CONFIG` — path to the config file
- `COMPUTER_USAGE_MOVE_ALERT_NTFY_TOKEN`
- `COMPUTER_USAGE_MOVE_ALERT_NTFY_SERVER`
- `COMPUTER_USAGE_MOVE_ALERT_NTFY_TOPIC`

## Run

```sh
# send one test nudge right now (ignores quiet hours)
computer-usage-move-alert --test

# print the current idle time and exit
computer-usage-move-alert --probe

# every 5s, print a summary of the last 5s (sends nothing; Ctrl-C to stop)
computer-usage-move-alert --debug
computer-usage-move-alert --debug=10       # use a 10s window instead

# run in the foreground
computer-usage-move-alert
```

`--debug` runs continuously and, once every `window` seconds (default 5), prints
a one-line summary of that most-recent window: whether input was seen, the
current live idle, and the usage state (`using 12m03s, next nudge in 17m57s`, or
`BREAK`). It never publishes anything.

As a `systemd --user` service:

```sh
mkdir -p ~/.config/systemd/user
cp computer-usage-move-alert.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now computer-usage-move-alert.service
journalctl --user -u computer-usage-move-alert -f
```

The user service manager normally inherits `DISPLAY`/`WAYLAND_DISPLAY`. If the
daemon reports it can't find an idle source, import them once:

```sh
systemctl --user import-environment DISPLAY WAYLAND_DISPLAY XAUTHORITY XDG_SESSION_TYPE
```

## Behaviour details

- Tracks **continuous use**, resets after `break_seconds` of no input.
- First nudge at `active_minutes`; while still in use, repeat every
  `repeat_minutes` (e.g. 30, 35, 40 … minutes).
- A **one-time "break complete" notification** (`break_message`) is sent when a
  break ends — i.e. when idle reaches `break_seconds` — so you know you can get
  back to the computer.
- During quiet hours nudges are suppressed but the usage timer keeps running.
- Nothing is written to disk while running; state is kept in memory.

## License

MIT

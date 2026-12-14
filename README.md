# computer-usage-move-alert

A tiny resident daemon that watches whether this Linux machine has seen
keyboard/mouse input, and pushes a "move!" notification to a self-hosted
[ntfy](https://ntfy.sh) topic once the machine has been **idle (i.e. you have
been sitting) for 30 continuous minutes**, then re-nudges every few minutes
until you use it again.

The notification path is `daemon → ntfy → Android → Garmin watch` (the phone's
normal notification mirroring takes care of the last hop).

## Why not just the Garmin move alert?

Garmin's built-in "move alert" is fixed at one hour and can't be changed. This
gives you a configurable 30-minute (or whatever) threshold.

## How "sitting" is detected

There is no single portable "is a human using this computer" API on Linux, so the
daemon uses two backends and picks the right one automatically:

| Session | Idle source | Notes |
|---|---|---|
| X11 (any desktop) | XScreenSaver `ms_since_user_input` (via the `system-idle-time` crate) | |
| GNOME on Wayland | Mutter `IdleMonitor.GetIdletime` (via `system-idle-time`) | |
| KDE Plasma on Wayland | `ext-idle-notify-v1` Wayland protocol | KWin has no D-Bus idle counter; this is the only source |

No root, no `input`-group membership, no reading of raw `/dev/input` — every
backend talks to the already-running desktop/compositor as your user.

At startup the daemon probes for a D-Bus/X11 idle source; if none is present and
it's on a Wayland session it switches to `ext-idle-notify` automatically. No
migration to Kubuntu/Wayland breaks it.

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
[ntfy]
server  = "https://ntfy.shuuji3.xyz"
topic   = "move-alert"
# token = ""            # optional; also COMPUTER_USAGE_MOVE_ALERT_NTFY_TOKEN
message = "🚶 Move! You've been sitting for {minutes} min."
title   = "Move alert"
# priority = "default"  # min | low | default | high | max

[behavior]
idle_minutes   = 30     # first nudge after this much continuous no-input
repeat_minutes = 5      # re-nudge every this many minutes while still idle
quiet_start    = ""     # optional "HH:MM", e.g. "23:00"
quiet_end      = ""     # optional "HH:MM", e.g. "07:00" (may wrap midnight)
poll_seconds   = 30     # poll interval for X11/GNOME backends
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

`--debug` runs continuously and, once every `window` seconds (default 5), prints a
one-line summary of that most-recent window: whether input was seen, the current live
idle duration, and whether it is `ACTIVE` (with time to the next nudge) or `SITTING`
(with how many nudges would have fired). It never publishes anything.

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

- Idle is measured as *continuous time without input*. Touching the keyboard or
  mouse resets the timer.
- The first nudge fires at `idle_minutes`. While still idle, further nudges fire
  every `repeat_minutes` (so 30, 35, 40, … minutes).
- During quiet hours nudges are suppressed but the sit timer still runs; normal
  nudging resumes afterwards.
- Nothing is written to disk while running; state is kept in memory.

## License

MIT

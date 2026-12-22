# computer-usage-move-alert

A tiny personal daemon that monitors how long this Linux machine has been active (based on keyboard/mouse input). After a configured period of continuous use, it pushes a "move" notification to suggest taking a break and moving around. The currently supported channels are an [ntfy](https://ntfy.sh) topic and D-Bus. It keeps nudging on an interval if users keep
using the computer, and resets when they take a real break by stopping the use of input devices.

> [!WARNING]
> **Only the X11 backend has been runtime-tested yet.**
> The GNOME-Wayland (Mutter `IdleMonitor`) and KDE-Wayland (`ext-idle-notify-v1`) paths are implemented and compile, but they haven't been tested on an actual Wayland/compositor session yet. I'm planning to migrate from Pop_OS! to Kubuntu, so I'll be testing the KDE Plasma/Wayland support after the migration.

## measurement

The idle timer returned by the OS is used only as a signal:

- Input is recent (`idle` < `break_seconds`): computer is assumed to be in use -> accumulate "used" time.
- Used time reaches `active_minutes`: send "move" notification, then repeat.
- No input for at least `break_seconds`: timer resets (real break).

## how idle is read

Two backends, chosen automatically at startup:

| Session | Idle source |
|---|---|
| X11| XScreenSaver `ms_since_user_input` (via the `system-idle-time` crate) |
| GNOME on Wayland | Mutter `IdleMonitor.GetIdletime` (via `system-idle-time`) |
| KDE Plasma on Wayland | `ext-idle-notify-v1` (KWin has no D-Bus idle counter) |

## supported notification channels

| Channel | Transport | Needs |
|---|---|---|
| `ntfy` | HTTP POST to an ntfy topic | an ntfy server + topic (and token, if private) |
| `desktop` | `org.freedesktop.Notifications` over the session D-Bus | a session bus and a notification daemon (GNOME, KDE, Xfce, dunst, mako, …) |

## installation

```sh
cargo test                 # 8 unit tests
cargo build --release
cargo install --path .     # installs ~/.cargo/bin/computer-usage-move-alert
```

## configuration

Copy `config.example.toml` to
`~/.config/computer-usage-move-alert/config.toml` and edit.

The following environment variables can be used to override:

- `COMPUTER_USAGE_MOVE_ALERT_CONFIG` - path to the config file
- `COMPUTER_USAGE_MOVE_ALERT_NTFY_TOKEN`
- `COMPUTER_USAGE_MOVE_ALERT_NTFY_SERVER`
- `COMPUTER_USAGE_MOVE_ALERT_NTFY_TOPIC`

## usage

```sh
# send one test nudge right now (ignores quiet hours)
computer-usage-move-alert --test

# print the current idle time and exit
computer-usage-move-alert --probe

# every 5s, print a summary of the last 5s
computer-usage-move-alert --debug
computer-usage-move-alert --debug=10  # use a 10s window instead

# run in the foreground
computer-usage-move-alert
```

Install as a `systemd --user` service.

```sh
mkdir -p ~/.config/systemd/user
cp computer-usage-move-alert.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now computer-usage-move-alert.service
journalctl --user -u computer-usage-move-alert -f
```

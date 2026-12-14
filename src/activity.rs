//! Idle detection backends.
//!
//! Two strategies cover every major Linux session:
//!
//! * `Poll` — the `system-idle-time` crate reads the X11 XScreenSaver idle
//!   counter or, on GNOME Wayland, Mutter's `IdleMonitor`. Covers X11 (any
//!   desktop) and GNOME on Wayland.
//! * `Wayland` — the compositor's `ext-idle-notify-v1` protocol. Covers KDE
//!   Plasma on Wayland (and wlroots), where no D-Bus idle counter exists.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use log::{info, warn};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    Event as NotificationEvent, ExtIdleNotificationV1,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::{
    Event as NotifierEvent, ExtIdleNotifierV1,
};

use crate::config::{in_quiet_hours, Config};
use crate::nudge::{Nudger, PollState};

/// Which backend drives the detection loop.
pub enum Backend {
    Poll,
    Wayland,
}

/// Pick a backend by probing for a D-Bus/X11 idle source once. Fall back to the
/// Wayland protocol when none is present and we are on a Wayland session.
pub fn detect_backend() -> Backend {
    match system_idle_time::get_idle_time() {
        Ok(_) => Backend::Poll,
        Err(err) => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                info!("no D-Bus idle source ({err}); using Wayland ext-idle-notify");
                Backend::Wayland
            } else {
                warn!("no idle source yet ({err}); using X11 polling");
                Backend::Poll
            }
        }
    }
}

/// Poll the system idle time every `poll_seconds` and nudge while sitting.
pub fn run_poll(cfg: &Config, nudger: &Nudger) -> ! {
    let mut state = PollState::new(cfg.behavior.idle_minutes, cfg.behavior.repeat_minutes);
    let interval = Duration::from_secs(cfg.behavior.poll_seconds);
    let mut warned = false;
    info!(
        "polling backend: idle={}m repeat={}m every {}s",
        cfg.behavior.idle_minutes, cfg.behavior.repeat_minutes, cfg.behavior.poll_seconds
    );
    loop {
        std::thread::sleep(interval);
        match system_idle_time::get_idle_time() {
            Ok(idle) => {
                if warned {
                    info!("idle source recovered");
                    warned = false;
                }
                for minutes in state.poll(idle) {
                    if let Err(err) = nudger.send(minutes) {
                        warn!("nudge failed: {err:#}");
                    }
                }
            }
            Err(err) => {
                if !warned {
                    warn!("cannot read idle time: {err}");
                    warned = true;
                }
            }
        }
    }
}

#[derive(Default)]
struct WlState {
    idled: bool,
    resumed: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WlState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for WlState {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotifierV1,
        _: NotifierEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: NotificationEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            NotificationEvent::Idled => state.idled = true,
            NotificationEvent::Resumed => state.resumed = true,
            _ => {}
        }
    }
}

fn make_notification(
    notifier: &ExtIdleNotifierV1,
    seat: &wl_seat::WlSeat,
    qh: &QueueHandle<WlState>,
    timeout_secs: u64,
) -> ExtIdleNotificationV1 {
    let ms = timeout_secs.saturating_mul(1000).min(u32::MAX as u64) as u32;
    // `get_input_idle_notification` (protocol v2) ignores idle inhibitors, so a
    // video playback still counts as "not moving". Fall back to v1 otherwise.
    if notifier.version() >= 2 {
        notifier.get_input_idle_notification(ms, seat, qh, ())
    } else {
        notifier.get_idle_notification(ms, seat, qh, ())
    }
}

/// Drive the nudge logic from compositor idle/resume events.
pub fn run_wayland(cfg: &Config, nudger: &Nudger) -> Result<()> {
    let conn = Connection::connect_to_env().context("cannot connect to Wayland compositor")?;
    let (globals, mut queue) =
        registry_queue_init::<WlState>(&conn).context("cannot read Wayland registry")?;
    let qh = queue.handle();
    let notifier: ExtIdleNotifierV1 = globals
        .bind(&qh, 1..=2, ())
        .context("compositor does not offer ext-idle-notify-v1")?;
    let seat: wl_seat::WlSeat = globals
        .bind(&qh, 1..=9, ())
        .context("compositor does not offer wl_seat")?;

    let base_secs = cfg.behavior.idle_minutes * 60;
    let repeat_secs = cfg.behavior.repeat_minutes * 60;
    let mut sent: u64 = 0;
    let mut timeout_secs = base_secs;
    let mut notification = make_notification(&notifier, &seat, &qh, timeout_secs);
    let mut state = WlState::default();
    let mut last_send: Option<Instant> = None;

    info!(
        "wayland backend: idle={}m repeat={}m (ext-idle-notify v{})",
        cfg.behavior.idle_minutes,
        cfg.behavior.repeat_minutes,
        notifier.version()
    );

    loop {
        queue
            .blocking_dispatch(&mut state)
            .context("Wayland dispatch failed")?;

        if state.resumed {
            state.resumed = false;
            if sent > 0 {
                info!("activity resumed after {sent} nudge(s)");
            }
            sent = 0;
            timeout_secs = base_secs;
            last_send = None;
            notification.destroy();
            notification = make_notification(&notifier, &seat, &qh, timeout_secs);
        }

        if state.idled {
            state.idled = false;
            sent += 1;
            // Guard against a burst when the daemon starts while already idle for
            // a long time: only actually publish if enough wall-clock has passed.
            let now = Instant::now();
            let due = last_send
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(repeat_secs));
            if due {
                if let Err(err) = nudger.send(timeout_secs / 60) {
                    warn!("nudge failed: {err:#}");
                }
                last_send = Some(now);
            }
            timeout_secs = base_secs + sent * repeat_secs;
            notification.destroy();
            notification = make_notification(&notifier, &seat, &qh, timeout_secs);
        }
    }
}

fn format_duration(total_secs: u64) -> String {
    format!("{}m{:02}s", total_secs / 60, total_secs % 60)
}

/// Diagnostic mode: every `window` seconds, print a summary of the most recent
/// `window` seconds. Runs until interrupted; never sends anything.
pub fn run_debug(cfg: &Config, window: u64) -> Result<()> {
    let window = window.max(1);
    let idle_secs = cfg.behavior.idle_minutes * 60;
    let repeat_secs = cfg.behavior.repeat_minutes * 60;
    let quiet = in_quiet_hours(cfg.quiet_window()?);

    match detect_backend() {
        Backend::Poll => {
            println!(
                "backend=poll  threshold={} repeat={} quiet={quiet}  (every {window}s: last {window}s; Ctrl-C to stop)",
                format_duration(idle_secs),
                format_duration(repeat_secs),
            );
            let mut elapsed: u64 = 0;
            let mut prev: Option<u64> = None;
            let mut saw_input = false;
            let mut samples: u64 = 0;
            let mut last_idle: u64 = 0;
            loop {
                match system_idle_time::get_idle_time() {
                    Ok(idle) => {
                        let s = idle.as_secs();
                        if prev.is_some_and(|p| s < p) {
                            saw_input = true;
                        }
                        prev = Some(s);
                        last_idle = s;
                    }
                    Err(err) => println!("+{elapsed}s idle error: {err}"),
                }
                samples += 1;
                if samples >= window {
                    elapsed += window;
                    // Input happened in the window if the idle timer reset, or if
                    // the final sample is younger than the window itself.
                    let input = saw_input || last_idle < window;
                    let status = if last_idle < idle_secs {
                        format!(
                            "ACTIVE (next nudge in {})",
                            format_duration(idle_secs - last_idle)
                        )
                    } else {
                        let due = 1 + (last_idle - idle_secs) / repeat_secs;
                        format!("SITTING (due {due})")
                    };
                    println!(
                        "+{elapsed}s last {window}s: input={} idle={} {status}",
                        if input { "yes" } else { "no" },
                        format_duration(last_idle)
                    );
                    saw_input = false;
                    samples = 0;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        Backend::Wayland => run_wayland_debug(window, idle_secs, repeat_secs, quiet),
    }
}

enum WlDebugEvent {
    Idled,
    Resumed,
    Failed(String),
}

fn wayland_debug_worker(
    window: u64,
    tx: std::sync::mpsc::Sender<WlDebugEvent>,
) -> Result<()> {
    let conn = Connection::connect_to_env().context("cannot connect to Wayland compositor")?;
    let (globals, mut queue) =
        registry_queue_init::<WlState>(&conn).context("cannot read Wayland registry")?;
    let qh = queue.handle();
    let notifier: ExtIdleNotifierV1 = globals
        .bind(&qh, 1..=2, ())
        .context("compositor does not offer ext-idle-notify-v1")?;
    let seat: wl_seat::WlSeat = globals
        .bind(&qh, 1..=9, ())
        .context("compositor does not offer wl_seat")?;
    // One reusable notification: it fires `idled` at the window boundary and
    // `resumed` on input, then re-arms itself for the next cycle.
    let _notification = make_notification(&notifier, &seat, &qh, window);
    let mut state = WlState::default();
    loop {
        queue.blocking_dispatch(&mut state)?;
        if state.idled {
            state.idled = false;
            let _ = tx.send(WlDebugEvent::Idled);
        }
        if state.resumed {
            state.resumed = false;
            let _ = tx.send(WlDebugEvent::Resumed);
        }
    }
}

fn run_wayland_debug(
    window: u64,
    idle_secs: u64,
    repeat_secs: u64,
    quiet: bool,
) -> Result<()> {
    println!(
        "backend=wayland (ext-idle-notify)  threshold={} repeat={} quiet={quiet}  (every {window}s: last {window}s; Ctrl-C to stop)",
        format_duration(idle_secs),
        format_duration(repeat_secs),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Err(err) = wayland_debug_worker(window, tx.clone()) {
            let _ = tx.send(WlDebugEvent::Failed(format!("{err:#}")));
        }
    });
    let mut elapsed: u64 = 0;
    loop {
        let deadline = Instant::now() + Duration::from_secs(window);
        let (mut idled, mut resumed) = (0u64, 0u64);
        let mut failure: Option<String> = None;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(WlDebugEvent::Idled) => idled += 1,
                Ok(WlDebugEvent::Resumed) => resumed += 1,
                Ok(WlDebugEvent::Failed(err)) => {
                    failure = Some(err);
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    failure = Some("Wayland worker exited".to_string());
                    break;
                }
            }
        }
        if let Some(err) = failure {
            println!("wayland error: {err}");
            return Ok(());
        }
        elapsed += window;
        let input = resumed > 0;
        println!(
            "+{elapsed}s last {window}s: input={} resumed={resumed} idle-events={idled}",
            if input { "yes" } else { "no" }
        );
    }
}

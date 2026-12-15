//! Idle detection backends.
//!
//! Detection uses the system's idle time (seconds since the last keyboard/mouse
//! input), but the nudge logic is about *continuous use*: the computer counts as
//! "in use" whenever input is recent, and a long enough gap counts as a break.
//!
//! Two sources cover every major Linux session:
//!
//! * `Poll` — the `system-idle-time` crate reads the X11 XScreenSaver idle
//!   counter or, on GNOME Wayland, Mutter's `IdleMonitor`. Covers X11 (any
//!   desktop) and GNOME on Wayland.
//! * `Wayland` — the compositor's `ext-idle-notify-v1` protocol. Covers KDE
//!   Plasma on Wayland (and wlroots), where no D-Bus idle counter exists.

use std::sync::mpsc;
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
use crate::nudge::{BreakDetector, Nudger, UsageState};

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

/// Poll the system idle time and nudge while the computer stays in use.
pub fn run_poll(cfg: &Config, nudger: &Nudger) -> ! {
    let mut state = UsageState::new(
        cfg.behavior.active_minutes,
        cfg.behavior.repeat_minutes,
        cfg.behavior.break_seconds,
        cfg.behavior.poll_seconds.clamp(15, 60),
    );
    let interval = Duration::from_secs(cfg.behavior.poll_seconds);
    let break_secs = cfg.behavior.break_seconds;
    let mut break_detector = BreakDetector::new();
    let mut warned = false;
    info!(
        "polling backend: nudge after {}m of use, repeat {}m, break at {}s idle, every {}s",
        cfg.behavior.active_minutes,
        cfg.behavior.repeat_minutes,
        cfg.behavior.break_seconds,
        cfg.behavior.poll_seconds
    );
    loop {
        std::thread::sleep(interval);
        match system_idle_time::get_idle_time() {
            Ok(idle) => {
                if warned {
                    info!("idle source recovered");
                    warned = false;
                }
                let on_break = idle.as_secs() >= break_secs;
                if break_detector.update(on_break) {
                    if let Err(err) = nudger.send_break() {
                        warn!("break notification failed: {err:#}");
                    }
                }
                for minutes in state.poll(idle, Instant::now()) {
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
    // `get_input_idle_notification` (protocol v2) ignores idle inhibitors.
    if notifier.version() >= 2 {
        notifier.get_input_idle_notification(ms, seat, qh, ())
    } else {
        notifier.get_idle_notification(ms, seat, qh, ())
    }
}

enum WlEvent {
    /// Idle reached the break threshold: the usage session ended.
    Break,
    /// Input returned after an idle period.
    Resume,
    Failed(String),
}

/// Owns the Wayland connection and reports break/resume transitions, which
/// happen at `break_secs` of idle.
fn wayland_worker(break_secs: u64, tx: mpsc::Sender<WlEvent>) -> Result<()> {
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
    // One reusable notification: fires `idled` at the break threshold and
    // `resumed` on the next input, then re-arms itself.
    let _notification = make_notification(&notifier, &seat, &qh, break_secs);
    let mut state = WlState::default();
    loop {
        queue.blocking_dispatch(&mut state)?;
        if state.idled {
            state.idled = false;
            let _ = tx.send(WlEvent::Break);
        }
        if state.resumed {
            state.resumed = false;
            let _ = tx.send(WlEvent::Resume);
        }
    }
}

/// Track continuous use on Wayland: `ext-idle-notify` reports breaks and
/// returns, and a periodic tick advances the usage timer.
pub fn run_wayland(cfg: &Config, nudger: &Nudger) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let break_secs = cfg.behavior.break_seconds;
    std::thread::spawn(move || {
        if let Err(err) = wayland_worker(break_secs, tx.clone()) {
            let _ = tx.send(WlEvent::Failed(format!("{err:#}")));
        }
    });

    let active_secs = cfg.behavior.active_minutes * 60;
    let repeat_secs = cfg.behavior.repeat_minutes * 60;
    let tick = Duration::from_secs(cfg.behavior.poll_seconds);
    let mut session_start: Option<Instant> = Some(Instant::now());
    let mut sent: u64 = 0;
    info!(
        "wayland backend: nudge after {}m of use, repeat {}m, break at {}s idle",
        cfg.behavior.active_minutes, cfg.behavior.repeat_minutes, cfg.behavior.break_seconds
    );

    loop {
        match rx.recv_timeout(tick) {
            Ok(WlEvent::Resume) => {
                session_start = Some(Instant::now());
                sent = 0;
            }
            Ok(WlEvent::Break) => {
                info!("break complete: session reset");
                session_start = None;
                sent = 0;
                if let Err(err) = nudger.send_break() {
                    warn!("break notification failed: {err:#}");
                }
            }
            Ok(WlEvent::Failed(err)) => {
                warn!("wayland backend failed: {err}");
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }

        if let Some(start) = session_start {
            let used_secs = start.elapsed().as_secs();
            if used_secs >= active_secs {
                let due = 1 + (used_secs - active_secs) / repeat_secs;
                if due > sent {
                    // At most one nudge per tick; skip any backlog.
                    sent = due;
                    if let Err(err) = nudger.send(used_secs / 60) {
                        warn!("nudge failed: {err:#}");
                    }
                }
            }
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
    let quiet = in_quiet_hours(cfg.quiet_window()?);
    let header = format!(
        "nudge after {}m of use, repeat {}m, break at {}s idle, quiet={quiet}",
        cfg.behavior.active_minutes,
        cfg.behavior.repeat_minutes,
        cfg.behavior.break_seconds
    );

    match detect_backend() {
        Backend::Poll => {
            println!(
                "backend=poll  {header}  (every {window}s: last {window}s; Ctrl-C to stop)"
            );
            let mut state = UsageState::new(
                cfg.behavior.active_minutes,
                cfg.behavior.repeat_minutes,
                cfg.behavior.break_seconds,
                cfg.behavior.poll_seconds.clamp(15, 60),
            );
            let mut elapsed: u64 = 0;
            let mut prev: Option<u64> = None;
            let mut saw_input = false;
            let mut samples: u64 = 0;
            let mut last_idle: u64 = 0;
            loop {
                let obs = match system_idle_time::get_idle_time() {
                    Ok(idle) => {
                        last_idle = idle.as_secs();
                        if prev.is_some_and(|p| last_idle < p) {
                            saw_input = true;
                        }
                        prev = Some(last_idle);
                        Some(state.observe(idle, Instant::now()))
                    }
                    Err(err) => {
                        println!("+{elapsed}s idle error: {err}");
                        None
                    }
                };
                samples += 1;
                if samples >= window {
                    elapsed += window;
                    if let Some(obs) = obs {
                        let input = saw_input || last_idle < window;
                        let detail = if obs.on_break {
                            format!("BREAK (idle {}s, timer reset)", last_idle)
                        } else if obs.used_secs < cfg.behavior.active_minutes * 60 {
                            format!(
                                "using {}, next nudge in {}",
                                format_duration(obs.used_secs),
                                format_duration(obs.next_nudge_secs.unwrap_or(0))
                            )
                        } else {
                            format!(
                                "using {}, {} nudge(s) due",
                                format_duration(obs.used_secs),
                                obs.due
                            )
                        };
                        println!(
                            "+{elapsed}s last {window}s: input={} idle={} | {detail}",
                            if input { "yes" } else { "no" },
                            format_duration(last_idle)
                        );
                    }
                    saw_input = false;
                    samples = 0;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        Backend::Wayland => run_wayland_debug(cfg, window, &header),
    }
}

fn run_wayland_debug(cfg: &Config, window: u64, header: &str) -> Result<()> {
    println!("backend=wayland (ext-idle-notify)  {header}  (every {window}s: last {window}s; Ctrl-C to stop)");
    let (tx, rx) = mpsc::channel();
    let break_secs = cfg.behavior.break_seconds;
    std::thread::spawn(move || {
        if let Err(err) = wayland_worker(break_secs, tx.clone()) {
            let _ = tx.send(WlEvent::Failed(format!("{err:#}")));
        }
    });

    let active_secs = cfg.behavior.active_minutes * 60;
    let mut session_start: Option<Instant> = Some(Instant::now());
    let mut elapsed: u64 = 0;
    loop {
        let deadline = Instant::now() + Duration::from_secs(window);
        let (mut resumed, mut broke) = (0u64, 0u64);
        let mut failure: Option<String> = None;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(WlEvent::Resume) => {
                    resumed += 1;
                    session_start = Some(Instant::now());
                }
                Ok(WlEvent::Break) => {
                    broke += 1;
                    session_start = None;
                }
                Ok(WlEvent::Failed(err)) => {
                    failure = Some(err);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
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
        let detail = match session_start {
            None => "ON BREAK (timer reset)".to_string(),
            Some(start) => {
                let used = start.elapsed().as_secs();
                if used < active_secs {
                    format!(
                        "using {}, next nudge in {}",
                        format_duration(used),
                        format_duration(active_secs - used)
                    )
                } else {
                    format!("using {}, nudge due", format_duration(used))
                }
            }
        };
        println!(
            "+{elapsed}s last {window}s: resumed={resumed} breaks={broke} | {detail}"
        );
    }
}

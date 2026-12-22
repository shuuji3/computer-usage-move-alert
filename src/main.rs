//! `computer-usage-move-alert`: nudge me to stand up when the computer has been
//! idle (i.e. no keyboard/mouse input, so I am probably sitting) for too long.

mod activity;
mod channels;
mod config;
mod nudge;

use anyhow::Result;
use log::info;

use crate::activity::{detect_backend, run_debug, run_poll, run_wayland, Backend};
use crate::channels::Notifier;
use crate::config::Config;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let cfg = Config::load()?;
    let notifier = Notifier::from_config(&cfg)?;
    let args: Vec<String> = std::env::args().collect();

    if let Some(arg) = args.iter().find(|a| *a == "--debug" || a.starts_with("--debug=")) {
        let seconds = arg
            .strip_prefix("--debug=")
            .and_then(|value| value.parse().ok())
            .unwrap_or(5);
        return run_debug(&cfg, seconds);
    }

    if args.iter().any(|arg| arg == "--test") {
        info!("sending test nudge");
        notifier.send_test(cfg.behavior.active_minutes)?;
        return Ok(());
    }

    if args.iter().any(|arg| arg == "--probe") {
        match system_idle_time::get_idle_time() {
            Ok(idle) => println!("idle: {}s ({:?})", idle.as_secs(), idle),
            Err(err) => println!("idle source error: {err}"),
        }
        return Ok(());
    }

    info!(
        "starting: channels={} active={}m repeat={}m break={}s",
        notifier.enabled_names(),
        cfg.behavior.active_minutes,
        cfg.behavior.repeat_minutes,
        cfg.behavior.break_seconds
    );

    match detect_backend() {
        Backend::Poll => run_poll(&cfg, &notifier),
        Backend::Wayland => run_wayland(&cfg, &notifier),
    }
}

//! Configuration loading: `config.toml` plus a few environment overrides.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{Local, NaiveTime, Timelike};
use serde::Deserialize;

/// Top-level configuration file shape.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub channels: Channels,
    pub ntfy: Ntfy,
    pub desktop: Desktop,
    pub behavior: Behavior,
}

/// Names of the channels the binary knows how to build.
pub const CHANNEL_NAMES: [&str; 2] = ["ntfy", "desktop"];

/// Which notification channels are active, in fan-out order.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Channels {
    pub enabled: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Desktop {
    /// Application name shown by the notification daemon.
    pub app_name: String,
    /// Optional icon name or path.
    pub icon: Option<String>,
    /// Explicit urgency (`low`/`normal`/`critical`); overrides the ntfy priority.
    pub urgency: Option<String>,
    /// Bubble timeout in milliseconds.
    pub timeout_ms: u32,
    /// Notification title; defaults to `ntfy.title`.
    pub title: Option<String>,
    /// Notification body; defaults to `ntfy.message`.
    pub message: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Ntfy {
    /// Base server URL, without a trailing slash.
    pub server: String,
    /// Topic to publish to.
    pub topic: String,
    /// Optional access token, sent as `Authorization: Bearer <token>`.
    pub token: Option<String>,
    /// Notification body. `{minutes}` is replaced with the idle minutes.
    pub message: String,
    /// Optional notification title.
    pub title: Option<String>,
    /// Optional priority (`min`/`low`/`default`/`high`/`max` or `1`..=`5`).
    pub priority: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Behavior {
    /// Minutes of continuous computer use before the first nudge.
    pub active_minutes: u64,
    /// Minutes between later nudges while still using the computer.
    pub repeat_minutes: u64,
    /// Idle seconds that count as a real break (resets the usage timer).
    pub break_seconds: u64,
    /// Message sent once when a break has been completed.
    pub break_message: String,
    /// Start of quiet hours (`HH:MM`, local time). Empty disables quiet hours.
    pub quiet_start: String,
    /// End of quiet hours (`HH:MM`, local time). Empty disables quiet hours.
    pub quiet_end: String,
    /// Poll interval in seconds for the X11/GNOME backends.
    pub poll_seconds: u64,
}

impl Default for Channels {
    fn default() -> Self {
        Self {
            enabled: vec!["ntfy".to_string()],
        }
    }
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            app_name: "computer-usage-move-alert".to_string(),
            icon: None,
            urgency: None,
            timeout_ms: 10_000,
            title: None,
            message: None,
        }
    }
}

impl Default for Ntfy {
    fn default() -> Self {
        Self {
            server: "https://ntfy.sh".to_string(),
            topic: String::new(),
            token: None,
            message: "🚶 You've been at the computer for {minutes} min — stand up and move!"
                .to_string(),
            title: Some("Move alert".to_string()),
            priority: None,
        }
    }
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            active_minutes: 30,
            repeat_minutes: 5,
            break_seconds: 300,
            break_message: "Break complete. You can use the computer again.".to_string(),
            quiet_start: String::new(),
            quiet_end: String::new(),
            poll_seconds: 30,
        }
    }
}

impl Config {
    /// Load configuration from `$COMPUTER_USAGE_MOVE_ALERT_CONFIG`, or the
    /// default XDG path, applying environment overrides for secrets.
    pub fn load() -> Result<Self> {
        let path = config_path();
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "cannot read config file {} (copy config.example.toml there first)",
                path.display()
            )
        })?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;

        if let Ok(token) = std::env::var("COMPUTER_USAGE_MOVE_ALERT_NTFY_TOKEN") {
            if !token.is_empty() {
                cfg.ntfy.token = Some(token);
            }
        }
        if let Ok(url) = std::env::var("COMPUTER_USAGE_MOVE_ALERT_NTFY_SERVER") {
            if !url.is_empty() {
                cfg.ntfy.server = url;
            }
        }
        if let Ok(topic) = std::env::var("COMPUTER_USAGE_MOVE_ALERT_NTFY_TOPIC") {
            if !topic.is_empty() {
                cfg.ntfy.topic = topic;
            }
        }

        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.channels.enabled.is_empty() {
            bail!("channels.enabled is empty; list at least one channel");
        }
        for name in &self.channels.enabled {
            if !CHANNEL_NAMES.contains(&name.as_str()) {
                bail!(
                    "unknown channel {name:?}; valid channels: {}",
                    CHANNEL_NAMES.join(", ")
                );
            }
        }
        if self.ntfy_enabled() {
            if self.ntfy.topic.trim().is_empty() {
                bail!("ntfy.topic is empty");
            }
            if self.ntfy.server.trim().is_empty() {
                bail!("ntfy.server is empty");
            }
        }
        if self.behavior.active_minutes == 0 {
            bail!("behavior.active_minutes must be greater than 0");
        }
        if self.behavior.repeat_minutes == 0 {
            bail!("behavior.repeat_minutes must be greater than 0");
        }
        if self.behavior.break_seconds == 0 {
            bail!("behavior.break_seconds must be greater than 0");
        }
        if self.behavior.poll_seconds == 0 {
            bail!("behavior.poll_seconds must be greater than 0");
        }
        // Validate quiet-hour strings now so we fail fast, not at 3am.
        self.quiet_window()?;
        Ok(())
    }

    /// Whether the ntfy channel is in the enabled list.
    pub fn ntfy_enabled(&self) -> bool {
        self.channels.enabled.iter().any(|name| name == "ntfy")
    }

    /// Return the quiet window as `(start, end)` minutes-of-day, if configured.
    pub fn quiet_window(&self) -> Result<Option<(u32, u32)>> {
        let (start, end) = (&self.behavior.quiet_start, &self.behavior.quiet_end);
        if start.trim().is_empty() && end.trim().is_empty() {
            return Ok(None);
        }
        if start.trim().is_empty() || end.trim().is_empty() {
            bail!("set both behavior.quiet_start and behavior.quiet_end, or neither");
        }
        let start = parse_hhmm(start)?;
        let end = parse_hhmm(end)?;
        Ok(Some((start, end)))
    }
}

fn parse_hhmm(value: &str) -> Result<u32> {
    let time = NaiveTime::parse_from_str(value.trim(), "%H:%M")
        .with_context(|| format!("invalid time {value:?}, expected HH:MM"))?;
    Ok(time.hour() * 60 + time.minute())
}

/// Whether the local time is currently inside the configured quiet window.
/// Handles windows that wrap past midnight (e.g. 22:00–07:00).
pub fn in_quiet_hours(window: Option<(u32, u32)>) -> bool {
    let now = Local::now();
    let now = now.hour() * 60 + now.minute();
    window_contains(window, now)
}

/// Pure check: is `now` (minutes of day) inside `window`? A start after end
/// means the window wraps past midnight.
fn window_contains(window: Option<(u32, u32)>, now: u32) -> bool {
    let Some((start, end)) = window else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now >= start && now < end
    } else {
        now >= start || now < end
    }
}

fn config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("COMPUTER_USAGE_MOVE_ALERT_CONFIG") {
        return PathBuf::from(path);
    }
    base_config_dir().join("computer-usage-move-alert").join("config.toml")
}

fn base_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").unwrap_or_default();
    Path::new(&home).join(".config")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(h: u32, min: u32) -> u32 {
        h * 60 + min
    }

    #[test]
    fn no_window_is_never_quiet() {
        assert!(!window_contains(None, m(3, 0)));
    }

    #[test]
    fn daytime_window() {
        let w = Some((m(9, 0), m(17, 0)));
        assert!(window_contains(w, m(10, 0)));
        assert!(window_contains(w, m(9, 0)));
        assert!(!window_contains(w, m(17, 0)));
        assert!(!window_contains(w, m(8, 59)));
    }

    #[test]
    fn window_wrapping_midnight() {
        let w = Some((m(22, 0), m(7, 0)));
        assert!(window_contains(w, m(23, 0)));
        assert!(window_contains(w, m(3, 0)));
        assert!(!window_contains(w, m(12, 0)));
        assert!(!window_contains(w, m(7, 0)));
        assert!(!window_contains(w, m(21, 59)));
    }

    #[test]
    fn equal_bounds_means_disabled() {
        assert!(!window_contains(Some((m(6, 0), m(6, 0))), m(6, 0)));
    }

    #[test]
    fn channels_default_is_ntfy_only() {
        let cfg: Config = toml::from_str("").unwrap();
        assert_eq!(cfg.channels.enabled, vec!["ntfy".to_string()]);
    }

    #[test]
    fn channels_parse_enabled_list() {
        let cfg: Config = toml::from_str("[channels]\nenabled = [\"ntfy\", \"desktop\"]\n").unwrap();
        assert_eq!(
            cfg.channels.enabled,
            vec!["ntfy".to_string(), "desktop".to_string()]
        );
    }

    #[test]
    fn unknown_channel_name_is_rejected() {
        let cfg: Config = toml::from_str("[channels]\nenabled = [\"ntfy\", \"pager\"]\n").unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("pager"), "{err}");
        assert!(err.contains("ntfy, desktop"), "{err}");
    }

    #[test]
    fn empty_channel_list_is_rejected() {
        let cfg: Config = toml::from_str("[channels]\nenabled = []\n").unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn desktop_only_config_needs_no_ntfy_values() {
        let cfg: Config = toml::from_str("[channels]\nenabled = [\"desktop\"]\n").unwrap();
        cfg.validate().unwrap();
    }

    #[test]
    fn ntfy_enabled_still_requires_topic() {
        let mut cfg: Config = toml::from_str("").unwrap();
        cfg.ntfy.topic = String::new();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn desktop_defaults() {
        let cfg: Config = toml::from_str("").unwrap();
        assert_eq!(cfg.desktop.app_name, "computer-usage-move-alert");
        assert_eq!(cfg.desktop.timeout_ms, 10_000);
        assert!(cfg.desktop.title.is_none());
        assert!(cfg.desktop.message.is_none());
    }

    #[test]
    fn parse_hhmm_values() {
        assert_eq!(parse_hhmm("07:30").unwrap(), m(7, 30));
        assert_eq!(parse_hhmm(" 23:05 ").unwrap(), m(23, 5));
        assert_eq!(parse_hhmm("7:30").unwrap(), m(7, 30));
        assert!(parse_hhmm("25:00").is_err());
    }
}


//! Notification channels: one `Channel` per delivery back end, fanned out by
//! `Notifier`.

pub mod desktop;
pub mod ntfy;

use anyhow::Result;
use log::{info, warn};

use crate::config::{in_quiet_hours, Config};

/// Which alert a notification carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Nudge,
    Break,
    Test,
}

/// One alert, rendered once and handed to every channel.
#[derive(Debug, Clone)]
pub struct Notification {
    pub title: Option<String>,
    pub body: String,
    pub priority: Option<String>,
    /// Continuous-use minutes, for channels that render their own template.
    pub minutes: u64,
    pub kind: Kind,
}

/// A delivery back end.
pub trait Channel: Send {
    fn name(&self) -> &'static str;
    fn send(&self, n: &Notification) -> Result<()>;
}

/// Fans alerts out to every enabled channel.
pub struct Notifier {
    channels: Vec<Box<dyn Channel>>,
    quiet: Option<(u32, u32)>,
    message: String,
    break_message: String,
    title: Option<String>,
    priority: Option<String>,
}

impl Notifier {
    /// Build the notifier from config, in `channels.enabled` order.
    pub fn from_config(cfg: &Config) -> Result<Self> {
        if cfg.channels.enabled.is_empty() {
            anyhow::bail!("channels.enabled is empty; list at least one channel");
        }
        let mut channels: Vec<Box<dyn Channel>> = Vec::new();
        for name in &cfg.channels.enabled {
            match name.as_str() {
                "ntfy" => channels.push(Box::new(ntfy::Ntfy::new(&cfg.ntfy)?)),
                "desktop" => channels.push(Box::new(desktop::Desktop::new(cfg)?)),
                other => anyhow::bail!("unknown channel {other:?}"),
            }
        }
        Ok(Self {
            channels,
            quiet: cfg.quiet_window()?,
            message: cfg.ntfy.message.clone(),
            break_message: cfg.behavior.break_message.clone(),
            title: cfg.ntfy.title.clone(),
            priority: cfg.ntfy.priority.clone(),
        })
    }

    /// Notifier over explicit channels, for tests.
    #[cfg(test)]
    pub(crate) fn with_channels(
        channels: Vec<Box<dyn Channel>>,
        quiet: Option<(u32, u32)>,
    ) -> Self {
        Self {
            channels,
            quiet,
            message: "{minutes}".to_string(),
            break_message: "break".to_string(),
            title: None,
            priority: None,
        }
    }

    /// Send a nudge for `minutes` of continuous use. Respects quiet hours.
    pub fn send_nudge(&self, minutes: u64) {
        let _ = self.dispatch(minutes, Kind::Nudge, false);
    }

    /// Send a nudge ignoring quiet hours (used by `--test`). Fails when no
    /// channel delivered it, so the exit status means something.
    pub fn send_test(&self, minutes: u64) -> Result<()> {
        self.dispatch(minutes, Kind::Test, true)
    }

    /// Send the one-time "break complete" notification. Respects quiet hours.
    pub fn send_break(&self) {
        let _ = self.dispatch(0, Kind::Break, false);
    }

    /// Comma-separated channel names, for the startup log.
    pub fn enabled_names(&self) -> String {
        self.channels
            .iter()
            .map(|channel| channel.name())
            .collect::<Vec<_>>()
            .join(",")
    }

    fn dispatch(&self, minutes: u64, kind: Kind, force: bool) -> Result<()> {
        let label = match kind {
            Kind::Nudge => "nudge",
            Kind::Break => "break complete",
            Kind::Test => "test nudge",
        };
        if !force && in_quiet_hours(self.quiet) {
            info!("quiet hours: suppressing {label}");
            return Ok(());
        }
        let body = match kind {
            Kind::Break => self.break_message.clone(),
            _ => render(&self.message, minutes),
        };
        let notification = Notification {
            title: self.title.clone(),
            body,
            priority: self.priority.clone(),
            minutes,
            kind,
        };
        let mut delivered = 0usize;
        let mut last_error: Option<anyhow::Error> = None;
        for channel in &self.channels {
            match channel.send(&notification) {
                Ok(()) => delivered += 1,
                Err(err) => {
                    warn!("{}: {err:#}", channel.name());
                    last_error = Some(err);
                }
            }
        }
        if delivered == 0 {
            return Err(last_error
                .unwrap_or_else(|| anyhow::anyhow!("no channels enabled")));
        }
        Ok(())
    }
}

/// Substitute the `{minutes}` placeholder.
pub fn render(template: &str, minutes: u64) -> String {
    template.replace("{minutes}", &minutes.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Fake {
        sent: Arc<Mutex<Vec<(String, Notification)>>>,
        fail: bool,
    }

    impl Channel for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn send(&self, n: &Notification) -> anyhow::Result<()> {
            if self.fail {
                anyhow::bail!("boom");
            }
            self.sent
                .lock()
                .unwrap()
                .push((self.name().to_string(), n.clone()));
            Ok(())
        }
    }

    #[test]
    fn fans_out_to_every_channel_once() {
        let a = Fake::default();
        let b = Fake::default();
        let n = Notifier::with_channels(vec![Box::new(a.clone()), Box::new(b.clone())], None);
        n.send_nudge(30);
        assert_eq!(a.sent.lock().unwrap().len(), 1);
        assert_eq!(b.sent.lock().unwrap().len(), 1);
        let (_, notif) = a.sent.lock().unwrap()[0].clone();
        assert_eq!(notif.kind, Kind::Nudge);
        assert_eq!(notif.minutes, 30);
        assert!(notif.body.contains("30"));
    }

    #[test]
    fn one_failing_channel_does_not_stop_the_rest() {
        let bad = Fake {
            fail: true,
            ..Default::default()
        };
        let good = Fake::default();
        let n = Notifier::with_channels(vec![Box::new(bad), Box::new(good.clone())], None);
        n.send_break();
        assert_eq!(good.sent.lock().unwrap().len(), 1);
        assert_eq!(good.sent.lock().unwrap()[0].1.kind, Kind::Break);
    }

    #[test]
    fn quiet_hours_suppress_nudges_and_breaks_but_not_tests() {
        let fake = Fake::default();
        // A window covering every minute of the day.
        let n = Notifier::with_channels(vec![Box::new(fake.clone())], Some((0, 24 * 60)));
        n.send_nudge(30);
        n.send_break();
        assert!(fake.sent.lock().unwrap().is_empty());
        let _ = n.send_test(30);
        assert_eq!(fake.sent.lock().unwrap().len(), 1);
        assert_eq!(fake.sent.lock().unwrap()[0].1.kind, Kind::Test);
    }

    #[test]
    fn test_send_fails_when_every_channel_fails() {
        let bad = Fake {
            fail: true,
            ..Default::default()
        };
        let n = Notifier::with_channels(vec![Box::new(bad)], None);
        assert!(n.send_test(30).is_err());
    }

    #[test]
    fn test_send_succeeds_when_one_channel_works() {
        let bad = Fake {
            fail: true,
            ..Default::default()
        };
        let good = Fake::default();
        let n = Notifier::with_channels(vec![Box::new(bad), Box::new(good.clone())], None);
        n.send_test(30).unwrap();
        assert_eq!(good.sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn from_config_rejects_empty_channel_list() {
        let cfg: crate::config::Config = toml::from_str("[channels]\nenabled = []\n").unwrap();
        assert!(Notifier::from_config(&cfg).is_err());
    }

    #[test]
    fn render_substitutes_minutes_and_leaves_other_text_alone() {
        assert_eq!(render("{minutes} min", 25), "25 min");
        assert_eq!(render("no placeholder", 25), "no placeholder");
    }

    #[test]
    fn ntfy_url_joins_without_double_slash() {
        assert_eq!(
            ntfy::topic_url("https://ntfy.example/", "move"),
            "https://ntfy.example/move"
        );
    }
}

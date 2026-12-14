//! ntfy publishing and the shared nudge decision logic.

use std::time::Duration;

use anyhow::{Context, Result};
use log::{info, warn};

use crate::config::{in_quiet_hours, Config};

/// Publishes move nudges to an ntfy topic.
pub struct Nudger {
    server: String,
    topic: String,
    token: Option<String>,
    message: String,
    title: Option<String>,
    priority: Option<String>,
    quiet: Option<(u32, u32)>,
    client: reqwest::blocking::Client,
}

impl Nudger {
    pub fn new(cfg: &Config) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!("computer-usage-move-alert/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("cannot build HTTP client")?;
        Ok(Self {
            server: cfg.ntfy.server.trim_end_matches('/').to_string(),
            topic: cfg.ntfy.topic.clone(),
            token: cfg.ntfy.token.clone(),
            message: cfg.ntfy.message.clone(),
            title: cfg.ntfy.title.clone(),
            priority: cfg.ntfy.priority.clone(),
            quiet: cfg.quiet_window()?,
            client,
        })
    }

    /// Whether we are inside the configured quiet window right now.
    pub fn is_quiet(&self) -> bool {
        in_quiet_hours(self.quiet)
    }

    /// Send one nudge. Respects quiet hours. `idle_minutes` is used for the
    /// `{minutes}` placeholder and is a lower bound in event-driven mode.
    pub fn send(&self, idle_minutes: u64) -> Result<()> {
        self.send_inner(idle_minutes, false)
    }

    /// Send a nudge, ignoring quiet hours (used by `--test`).
    pub fn send_test(&self, idle_minutes: u64) -> Result<()> {
        self.send_inner(idle_minutes, true)
    }

    fn send_inner(&self, idle_minutes: u64, force: bool) -> Result<()> {
        if !force && self.is_quiet() {
            info!("quiet hours: suppressing nudge ({idle_minutes} min idle)");
            return Ok(());
        }
        let url = format!("{}/{}", self.server, self.topic);
        let body = self.message.replace("{minutes}", &idle_minutes.to_string());
        let mut req = self.client.post(&url).body(body);
        if let Some(title) = &self.title {
            req = req.header("Title", title);
        }
        if let Some(priority) = &self.priority {
            req = req.header("Priority", priority);
        }
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        let resp = req.send().with_context(|| format!("POST {url} failed"))?;
        let status = resp.status();
        if status.is_success() {
            info!("sent nudge ({idle_minutes} min idle) -> {status}");
            Ok(())
        } else {
            let body = resp.text().unwrap_or_default();
            warn!("ntfy rejected nudge: {status} {body}");
            anyhow::bail!("ntfy responded {status}");
        }
    }
}

/// State machine for polling backends: decides which nudge indices are due at
/// a given continuous idle duration.
pub struct PollState {
    idle_secs: u64,
    repeat_secs: u64,
    sent: u64,
}

impl PollState {
    pub fn new(idle_minutes: u64, repeat_minutes: u64) -> Self {
        Self {
            idle_secs: idle_minutes * 60,
            repeat_secs: repeat_minutes * 60,
            sent: 0,
        }
    }

    /// Feed the current continuous idle duration and return the idle-minute
    /// values that are due for a nudge now (usually zero or one entry).
    pub fn poll(&mut self, idle: Duration) -> Vec<u64> {
        let idle_secs = idle.as_secs();
        if idle_secs < self.idle_secs {
            // Room for activity again.
            if self.sent > 0 {
                info!("activity resumed after {} nudge(s)", self.sent);
            }
            self.sent = 0;
            return Vec::new();
        }
        let due = 1 + (idle_secs - self.idle_secs) / self.repeat_secs;
        let mut out = Vec::new();
        while self.sent < due {
            self.sent += 1;
            out.push(idle_secs / 60);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn secs(minutes: u64) -> Duration {
        Duration::from_secs(minutes * 60)
    }

    #[test]
    fn first_nudge_at_threshold() {
        let mut s = PollState::new(30, 5);
        assert!(s.poll(secs(29)).is_empty());
        assert_eq!(s.poll(secs(30)), vec![30]);
        // Still inside the repeat window: nothing new.
        assert!(s.poll(secs(34)).is_empty());
        assert_eq!(s.poll(secs(35)), vec![35]);
        assert!(s.poll(secs(39)).is_empty());
        assert_eq!(s.poll(secs(40)), vec![40]);
    }

    #[test]
    fn activity_resets_the_cycle() {
        let mut s = PollState::new(30, 5);
        assert_eq!(s.poll(secs(30)), vec![30]);
        assert_eq!(s.poll(secs(35)), vec![35]);
        // User moves: idle drops below threshold.
        assert!(s.poll(secs(2)).is_empty());
        // A fresh sit nudges again at the threshold.
        assert_eq!(s.poll(secs(30)), vec![30]);
    }

    #[test]
    fn jump_ahead_emits_each_due_nudge() {
        let mut s = PollState::new(30, 5);
        // First poll happens after 47 idle minutes (e.g. daemon just started).
        assert_eq!(s.poll(secs(47)), vec![47, 47, 47, 47]);
    }
}


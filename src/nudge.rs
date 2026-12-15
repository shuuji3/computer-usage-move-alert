//! ntfy publishing and the shared nudge decision logic.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use log::{info, warn};

use crate::config::{in_quiet_hours, Config};

/// Publishes move nudges to an ntfy topic.
pub struct Nudger {
    server: String,
    topic: String,
    token: Option<String>,
    message: String,
    break_message: String,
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
            break_message: cfg.behavior.break_message.clone(),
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

    /// Send one nudge. Respects quiet hours. `minutes` is the continuous-use time
    /// substituted for the `{minutes}` placeholder.
    pub fn send(&self, minutes: u64) -> Result<()> {
        let body = self.message.replace("{minutes}", &minutes.to_string());
        self.post_body(body, false, &format!("{minutes} min in use"))
    }

    /// Send a nudge, ignoring quiet hours (used by `--test`).
    pub fn send_test(&self, minutes: u64) -> Result<()> {
        let body = self.message.replace("{minutes}", &minutes.to_string());
        self.post_body(body, true, &format!("{minutes} min in use (test)"))
    }

    /// Send the one-time "break complete" notification (respects quiet hours).
    pub fn send_break(&self) -> Result<()> {
        self.post_body(self.break_message.clone(), false, "break complete")
    }

    fn post_body(&self, body: String, force: bool, label: &str) -> Result<()> {
        if !force && self.is_quiet() {
            info!("quiet hours: suppressing nudge ({label})");
            return Ok(());
        }
        let url = format!("{}/{}", self.server, self.topic);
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
            info!("sent nudge ({label}) -> {status}");
            Ok(())
        } else {
            let body = resp.text().unwrap_or_default();
            warn!("ntfy rejected nudge: {status} {body}");
            anyhow::bail!("ntfy responded {status}");
        }
    }
}

/// Fires once when a break begins, i.e. when the user first goes idle for the
/// configured break threshold. Ignores an already-idle start (no stale alert).
#[derive(Default)]
pub struct BreakDetector {
    prev: Option<bool>,
}

impl BreakDetector {
    pub fn new() -> Self {
        Self { prev: None }
    }

    /// Feed whether the user is currently on a break; returns true exactly once
    /// per break (on the transition into it).
    pub fn update(&mut self, on_break: bool) -> bool {
        let started = self.prev == Some(false) && on_break;
        self.prev = Some(on_break);
        started
    }
}

/// A snapshot of the current usage state.
pub struct Observation {
    /// True when the user has been idle long enough to count as a break.
    pub on_break: bool,
    /// Continuous seconds the computer has been in use in the current session.
    pub used_secs: u64,
    /// How many nudges would be due at this point.
    pub due: u64,
    /// Seconds until the next nudge (if currently using).
    pub next_nudge_secs: Option<u64>,
}

/// Tracks continuous computer *use* and decides when to nudge.
///
/// A "session" starts when input is present and continues while the user keeps
/// using the computer. Going idle for at least `break_secs` ends the session
/// (a real break), resetting the timer.
pub struct UsageState {
    active_secs: u64,
    repeat_secs: u64,
    break_secs: u64,
    /// Input within this many seconds counts as "actively using" for repeats.
    active_window_secs: u64,
    session_start: Option<Instant>,
    sent: u64,
}

impl UsageState {
    pub fn new(
        active_minutes: u64,
        repeat_minutes: u64,
        break_secs: u64,
        active_window_secs: u64,
    ) -> Self {
        Self {
            active_secs: active_minutes * 60,
            repeat_secs: repeat_minutes * 60,
            break_secs,
            active_window_secs,
            session_start: None,
            sent: 0,
        }
    }

    /// Update session tracking from a sample of the current idle time.
    pub fn observe(&mut self, idle: Duration, now: Instant) -> Observation {
        let idle_secs = idle.as_secs();
        if idle_secs >= self.break_secs {
            if self.session_start.is_some() || self.sent > 0 {
                info!("break detected ({idle_secs}s idle): session reset");
            }
            self.session_start = None;
            self.sent = 0;
            return Observation {
                on_break: true,
                used_secs: 0,
                due: 0,
                next_nudge_secs: None,
            };
        }
        // The computer is in use. The session began at the last moment of input.
        if self.session_start.is_none() {
            self.session_start = Some(now - idle);
        }
        let start = self.session_start.expect("set above");
        let used_secs = now.saturating_duration_since(start).as_secs();
        let (due, next_nudge_secs) = if used_secs < self.active_secs {
            (0, Some(self.active_secs - used_secs))
        } else {
            let over = used_secs - self.active_secs;
            (
                1 + over / self.repeat_secs,
                Some(self.repeat_secs - over % self.repeat_secs),
            )
        };
        Observation {
            on_break: false,
            used_secs,
            due,
            next_nudge_secs,
        }
    }

    /// Feed the current idle time; return at most one due nudge.
    pub fn poll(&mut self, idle: Duration, now: Instant) -> Vec<u64> {
        let obs = self.observe(idle, now);
        if obs.on_break || obs.due <= self.sent {
            return Vec::new();
        }
        // The first nudge fires at the sitting limit regardless. Later repeats
        // fire only while input is recent; sustained inactivity suppresses them.
        let first = self.sent == 0;
        let actively_using = idle.as_secs() <= self.active_window_secs;
        // Send at most one nudge per poll and skip any backlog (no bursts).
        self.sent = obs.due;
        if first || actively_using {
            vec![obs.used_secs / 60]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn minutes(m: u64) -> Duration {
        Duration::from_secs(m * 60)
    }

    #[test]
    fn nudge_after_30min_of_use() {
        let t0 = Instant::now();
        let mut s = UsageState::new(30, 5, 120, 30);
        assert!(s.poll(Duration::from_secs(3), t0).is_empty());
        assert!(s.poll(Duration::from_secs(3), t0 + minutes(29)).is_empty());
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(30)), vec![30]);
    }

    #[test]
    fn keeps_nudging_while_still_using() {
        let t0 = Instant::now();
        let mut s = UsageState::new(30, 5, 120, 30);
        let _ = s.poll(Duration::from_secs(3), t0);
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(30)), vec![30]);
        assert!(s.poll(Duration::from_secs(3), t0 + minutes(34)).is_empty());
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(35)), vec![35]);
    }

    #[test]
    fn a_break_resets_the_timer() {
        let t0 = Instant::now();
        let mut s = UsageState::new(30, 5, 120, 30);
        let _ = s.poll(Duration::from_secs(3), t0);
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(30)), vec![30]);
        // Idle long enough to count as a break.
        assert!(s.poll(Duration::from_secs(200), t0 + minutes(31)).is_empty());
        // Back at the computer: a fresh 30-minute session.
        assert!(s.poll(Duration::from_secs(2), t0 + minutes(32)).is_empty());
        assert_eq!(s.poll(Duration::from_secs(2), t0 + minutes(62)), vec![30]);
    }

    #[test]
    fn break_fires_once_on_transition() {
        let mut d = BreakDetector::new();
        assert!(!d.update(false));
        assert!(d.update(true)); // first time idle crosses the threshold
        assert!(!d.update(true)); // still on break
        assert!(!d.update(false)); // back using
        assert!(d.update(true)); // next break fires again
    }

    #[test]
    fn break_ignores_stale_start() {
        let mut d = BreakDetector::new();
        // Daemon starts while already idle: no stale "break complete".
        assert!(!d.update(true));
        assert!(!d.update(true));
        assert!(!d.update(false));
        assert!(d.update(true));
    }

    #[test]
    fn repeats_while_input_continues() {
        let t0 = Instant::now();
        let mut s = UsageState::new(20, 2, 300, 30);
        let _ = s.poll(Duration::from_secs(3), t0);
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(20)), vec![20]);
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(22)), vec![22]);
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(24)), vec![24]);
    }

    #[test]
    fn stops_repeating_when_input_stops() {
        let t0 = Instant::now();
        let mut s = UsageState::new(20, 2, 300, 30);
        let _ = s.poll(Duration::from_secs(3), t0);
        assert_eq!(s.poll(Duration::from_secs(3), t0 + minutes(20)), vec![20]);
        // Input has stopped (idle beyond the active window): no further nudges.
        assert!(s.poll(Duration::from_secs(90), t0 + minutes(22)).is_empty());
        assert!(s.poll(Duration::from_secs(150), t0 + minutes(24)).is_empty());
    }

    #[test]
    fn first_nudge_fires_when_paused_below_break() {
        let t0 = Instant::now();
        let mut s = UsageState::new(20, 2, 300, 30);
        let _ = s.poll(Duration::from_secs(3), t0);
        // Sitting limit reached while briefly paused (idle < break): still notify once.
        assert_eq!(s.poll(Duration::from_secs(120), t0 + minutes(20)), vec![20]);
    }

    #[test]
    fn starts_while_away_does_not_count() {
        let t0 = Instant::now();
        let mut s = UsageState::new(20, 2, 300, 30);
        // Daemon starts while already away (idle is a break): nothing to notify.
        assert!(s.poll(Duration::from_secs(400), t0).is_empty());
        assert!(s.poll(Duration::from_secs(430), t0 + Duration::from_secs(30)).is_empty());
    }
}



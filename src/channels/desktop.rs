//! Linux desktop notification channel (freedesktop.org over D-Bus).

use anyhow::Result;
use notify_rust::{Notification as Handle, Urgency};

use crate::channels::{render, Channel, Notification};
use crate::config::Config;

/// Posts native desktop notifications through the session's notification daemon.
pub struct Desktop {
    app_name: String,
    icon: Option<String>,
    urgency: Option<String>,
    timeout_ms: u32,
    title_override: Option<String>,
    message_override: Option<String>,
}

impl Desktop {
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            app_name: cfg.desktop.app_name.clone(),
            icon: cfg.desktop.icon.clone(),
            urgency: cfg.desktop.urgency.clone(),
            timeout_ms: cfg.desktop.timeout_ms,
            title_override: cfg.desktop.title.clone(),
            message_override: cfg.desktop.message.clone(),
        })
    }
}

impl Channel for Desktop {
    fn name(&self) -> &'static str {
        "desktop"
    }

    fn send(&self, n: &Notification) -> Result<()> {
        let title = self
            .title_override
            .as_deref()
            .map(|template| render(template, n.minutes))
            .or_else(|| n.title.clone())
            .unwrap_or_default();
        let body = self
            .message_override
            .as_deref()
            .map(|template| render(template, n.minutes))
            .unwrap_or_else(|| n.body.clone());

        let mut handle = Handle::new();
        handle
            .appname(&self.app_name)
            .summary(&title)
            .body(&body)
            .timeout(self.timeout_ms as i32)
            .urgency(urgency_for(n.priority.as_deref(), self.urgency.as_deref()));
        if let Some(icon) = &self.icon {
            handle.icon(icon);
        }
        handle
            .show()
            .map_err(|err| anyhow::anyhow!("desktop notification failed: {err}"))?;
        Ok(())
    }
}

/// Map an ntfy priority (or an explicit urgency) to a notification urgency.
pub fn urgency_for(priority: Option<&str>, explicit: Option<&str>) -> Urgency {
    let value = explicit.or(priority).unwrap_or("default");
    match value.trim().to_ascii_lowercase().as_str() {
        "min" | "low" => Urgency::Low,
        "high" | "max" => Urgency::Critical,
        _ => Urgency::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_maps_to_urgency() {
        assert!(matches!(urgency_for(Some("min"), None), Urgency::Low));
        assert!(matches!(urgency_for(Some("low"), None), Urgency::Low));
        assert!(matches!(urgency_for(Some("default"), None), Urgency::Normal));
        assert!(matches!(urgency_for(None, None), Urgency::Normal));
        assert!(matches!(urgency_for(Some("high"), None), Urgency::Critical));
        assert!(matches!(urgency_for(Some("max"), None), Urgency::Critical));
        assert!(matches!(urgency_for(Some("high"), Some("low")), Urgency::Low));
    }
}

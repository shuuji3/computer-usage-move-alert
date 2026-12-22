//! ntfy publishing channel.

use std::time::Duration;

use anyhow::{Context, Result};
use log::{info, warn};

use crate::channels::{Channel, Kind, Notification};
use crate::config::Ntfy as NtfyConfig;

/// Publishes notifications to an ntfy topic.
pub struct Ntfy {
    server: String,
    topic: String,
    token: Option<String>,
    client: reqwest::blocking::Client,
}

impl Ntfy {
    pub fn new(cfg: &NtfyConfig) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!(
                "computer-usage-move-alert/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .context("cannot build HTTP client")?;
        Ok(Self {
            server: cfg.server.trim_end_matches('/').to_string(),
            topic: cfg.topic.clone(),
            token: cfg.token.clone(),
            client,
        })
    }
}

/// Topic URL for a base server, immune to a trailing slash on either side.
pub fn topic_url(server: &str, topic: &str) -> String {
    format!("{}/{}", server.trim_end_matches('/'), topic)
}

impl Channel for Ntfy {
    fn name(&self) -> &'static str {
        "ntfy"
    }

    fn send(&self, n: &Notification) -> Result<()> {
        let label = match n.kind {
            Kind::Nudge => "nudge",
            Kind::Break => "break complete",
            Kind::Test => "test nudge",
        };
        let url = topic_url(&self.server, &self.topic);
        let mut req = self.client.post(&url).body(n.body.clone());
        if let Some(title) = &n.title {
            req = req.header("Title", title);
        }
        if let Some(priority) = &n.priority {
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

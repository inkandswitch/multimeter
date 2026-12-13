//! Notifications to a Discord channel through a webhook: only for things
//! someone should act on or know (a run waiting for approval, a failure, a
//! PR that made benchmarks slower).
//!
//! Best effort: a failed notification is logged, never retried, and never
//! holds up comments or checks.

use std::time::Duration;

use serde_json::json;
use thiserror::Error;

const ALLOWED_PREFIXES: &[&str] = &[
    "https://discord.com/api/webhooks/",
    "https://discordapp.com/api/webhooks/",
];

pub struct Discord {
    http: ureq::Agent,
    webhook: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Someone needs to act (approve).
    Attention,
    Failure,
    Regression,
}

pub struct Message<'a> {
    pub kind: Kind,
    pub title: &'a str,
    pub url: &'a str,
    pub description: &'a str,
}

impl Discord {
    /// Only Discord webhook URLs, so a mistaken secret can't send anywhere else.
    pub fn new(webhook: String) -> Result<Self, Error> {
        if !ALLOWED_PREFIXES.iter().any(|p| webhook.starts_with(p)) {
            return Err(Error::NotDiscord);
        }
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        Ok(Self { http, webhook })
    }

    pub fn send(&self, message: &Message<'_>) -> Result<(), Error> {
        self.http
            .post(&self.webhook)
            .send_json(payload(message))
            .map_err(|e| Error::Send(Box::new(e)))?;
        Ok(())
    }
}

fn payload(message: &Message<'_>) -> serde_json::Value {
    let color = match message.kind {
        Kind::Attention => 0xd2_99_22,
        Kind::Failure => 0xcf_22_2e,
        Kind::Regression => 0xbc_4c_00,
    };
    json!({
        "username": "multimeter",
        // Never ping anyone, whatever the text contains.
        "allowed_mentions": { "parse": [] },
        "embeds": [{
            "title": truncate(message.title, 250),
            "url": message.url,
            "description": truncate(message.description, 1_000),
            "color": color,
        }],
    })
}

fn truncate(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("the Discord webhook is not a discord.com webhook URL")]
    NotDiscord,

    #[error("Discord webhook request failed")]
    Send(#[source] Box<ureq::Error>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_discord_webhooks() {
        assert!(Discord::new("https://discord.com/api/webhooks/1/abc".into()).is_ok());
        assert!(Discord::new("https://example.com/api/webhooks/1/abc".into()).is_err());
        assert!(Discord::new("http://discord.com/api/webhooks/1/abc".into()).is_err());
    }

    #[test]
    fn never_mentions_anyone() {
        let body = payload(&Message { kind: Kind::Failure, title: "@everyone", url: "https://x.test", description: "" });
        assert_eq!(body["allowed_mentions"]["parse"], json!([]));
    }
}

//! Process-local, user-owned policy. Never serialize or Debug resolved values.
use crate::api::{ContentBlock, Message, MessageContent};
use anyhow::{ensure, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(default)]
    scrub_env: Vec<String>,
    #[serde(default)]
    requests: BTreeMap<String, Endpoint>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Endpoint {
    pub env: String,
    pub url: String,
}

#[derive(Default)]
pub(crate) struct Secrets {
    protected_names: Vec<String>,
    values: BTreeMap<String, String>,
    pub requests: BTreeMap<String, Endpoint>,
    patterns: Vec<String>,
}

static SECRETS: OnceLock<Secrets> = OnceLock::new();

pub(crate) fn current() -> &'static Secrets {
    static EMPTY: OnceLock<Secrets> = OnceLock::new();
    SECRETS
        .get()
        .unwrap_or_else(|| EMPTY.get_or_init(Secrets::default))
}

pub(crate) fn load(config: &crate::config::Config) -> Result<Vec<String>> {
    // A detached worker can run multiple queued inputs in the same process.
    // Reuse the startup snapshot, including names whose values were absent.
    if let Some(loaded) = SECRETS.get() {
        return Ok(loaded.protected_names.clone());
    }
    let path = crate::config::Config::global_path().with_file_name("secrets.toml");
    use std::io::Read;
    let mut raw = String::new();
    if path.is_absolute() {
        match std::fs::File::open(path) {
            Ok(file) => {
                file.take(65537).read_to_string(&mut raw)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => anyhow::bail!("Cannot read user secrets.toml"),
        }
    }
    let (mut secrets, names) = Secrets::parse(&raw, |name| std::env::var(name).ok())?;
    let visible = crate::command_sandbox::visible_names(config, &names);
    for (name, value) in std::env::vars_os() {
        if !visible(&name) {
            if let Ok(value) = value.into_string() {
                secrets.register_automatic(value);
            }
        }
    }
    secrets
        .patterns
        .sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    secrets.patterns.dedup();
    secrets.protected_names = names.clone();
    SECRETS
        .set(secrets)
        .map_err(|_| anyhow::anyhow!("Secrets policy already loaded"))?;
    Ok(names)
}

impl Secrets {
    fn register_automatic(&mut self, value: String) {
        if value.trim().len() < 8
            || value.eq_ignore_ascii_case("localhost")
            || value.trim() == "127.0.0.1"
        {
            return;
        }
        self.patterns.push(value);
    }
    pub(crate) fn parse(
        raw: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<(Self, Vec<String>)> {
        ensure!(raw.len() <= 65536, "User secrets.toml exceeds 64 KiB");
        let Policy {
            mut scrub_env,
            requests,
        } = toml::from_str(raw).map_err(|_| anyhow::anyhow!("Invalid user secrets.toml"))?;
        let valid = |s: &str| {
            !s.is_empty()
                && s.len() <= 100
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        for (alias, endpoint) in &requests {
            ensure!(valid(alias), "Invalid request alias in secrets.toml");
            let url = url::Url::parse(&endpoint.url)
                .map_err(|_| anyhow::anyhow!("Invalid request URL in secrets.toml"))?;
            ensure!(
                url.scheme() == "https"
                    && url.domain().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.as_str() == endpoint.url,
                "Use a canonical HTTPS URL without credentials, query or fragment in secrets.toml"
            );
            scrub_env.push(endpoint.env.clone());
        }
        scrub_env.sort();
        scrub_env.dedup();
        ensure!(
            scrub_env.len() <= 64 && scrub_env.iter().all(|n| valid(n)),
            "Expected up to 64 environment names in secrets.toml"
        );
        let mut secrets = Self::default();
        for name in &scrub_env {
            if let Some(value) = lookup(name).filter(|s| !s.is_empty()) {
                ensure!(
                    (8..=8192).contains(&value.len()),
                    "Configured secrets must be 8 to 8192 bytes"
                );
                secrets.patterns.push(value.clone());
                secrets.values.insert(name.clone(), value);
            }
        }
        secrets.patterns.sort_by_key(|v| std::cmp::Reverse(v.len()));
        secrets.patterns.dedup();
        for (name, endpoint) in &requests {
            ensure!(
                !secrets.patterns.iter().any(|v| endpoint.url.contains(v)
                    || name.contains(v)
                    || endpoint.env.contains(v)),
                "A secret occurs in a public request field in secrets.toml"
            );
        }
        secrets.requests = requests
            .into_iter()
            .filter(|(_, e)| secrets.values.contains_key(&e.env))
            .collect();
        Ok((secrets, scrub_env))
    }

    pub fn token(&self, env: &str) -> Option<&str> {
        self.values.get(env).map(String::as_str)
    }

    pub fn enabled(&self) -> bool {
        !self.patterns.is_empty()
    }

    pub fn scrub(&self, text: &mut String) {
        for value in &self.patterns {
            if text.contains(value) {
                *text = text.replace(value, "[redacted]");
            }
        }
    }

    // Keep possible token prefixes across provider deltas. Only completed
    // safe text can be sent to a UI or one-shot collector.
    pub fn delta(&self, pending: &mut String, delta: &str) -> String {
        pending.push_str(delta);
        self.scrub(pending);
        let mut end = pending.len();
        for token in &self.patterns {
            let start = pending.len().saturating_sub(token.len() - 1);
            if let Some((i, _)) = pending
                .char_indices()
                .skip_while(|(i, _)| *i < start)
                .take_while(|(i, _)| *i < end)
                .find(|(i, _)| token.starts_with(&pending[*i..]))
            {
                end = i;
            }
        }
        pending.drain(..end).collect()
    }

    pub fn json(&self, value: &mut serde_json::Value) {
        if !self.enabled() {
            return;
        }
        match value {
            serde_json::Value::String(s) => self.scrub(s),
            serde_json::Value::Number(n) => {
                let number = n.to_string();
                if self.patterns.iter().any(|v| number.contains(v)) {
                    *value = serde_json::json!("[redacted]");
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(|v| self.json(v)),
            serde_json::Value::Object(o) => {
                for (mut key, mut v) in std::mem::take(o) {
                    self.scrub(&mut key);
                    self.json(&mut v);
                    o.insert(key, v);
                }
            }
            _ => {}
        }
    }

    pub fn message(&self, m: &mut Message) {
        if !self.enabled() {
            return;
        }
        match &mut m.content {
            MessageContent::Text(s) => self.scrub(s),
            MessageContent::Blocks(blocks) => {
                for b in blocks {
                    match b {
                        ContentBlock::Text { text }
                        | ContentBlock::ToolResult { content: text, .. } => self.scrub(text),
                        ContentBlock::ToolUse { input, .. } => self.json(input),
                        ContentBlock::Reasoning { text, details } => {
                            if let Some(s) = text {
                                self.scrub(s);
                            }
                            for v in details {
                                self.json(v);
                            }
                        }
                        ContentBlock::Image { .. } => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_patterns_skip_common_and_short_values() {
        let mut secrets = Secrets::default();
        for v in ["1", "true", "localhost", "127.0.0.1", "private-example"] {
            secrets.register_automatic(v.into());
        }
        let mut text = "true localhost 127.0.0.1 private-example".to_string();
        secrets.scrub(&mut text);
        assert_eq!(text, "true localhost 127.0.0.1 [redacted]");
    }
    #[test]
    fn masks_nested_values_and_exposes_only_available_aliases() {
        let (policy,names)=Secrets::parse("scrub_env=['OTHER']\n[requests.status]\nenv='TOKEN'\nurl='https://example.com/status'\n[requests.missing]\nenv='ABSENT'\nurl='https://example.com/'",|n|(n=="TOKEN").then(||"fake-secret-123".to_owned())).unwrap();
        assert_eq!(names, ["ABSENT", "OTHER", "TOKEN"]);
        assert_eq!(policy.requests.len(), 1);
        let mut data = serde_json::json!({"fake-secret-123":["Bearer fake-secret-123",42]});
        policy.json(&mut data);
        assert_eq!(
            data,
            serde_json::json!({"[redacted]":["Bearer [redacted]",42]})
        );
    }
    #[test]
    fn streaming_holds_partial_values_across_chunks() {
        let (policy, _) =
            Secrets::parse("scrub_env=['TOKEN']", |_| Some("fake-secret".into())).unwrap();
        let mut pending = String::new();
        assert_eq!(policy.delta(&mut pending, "🦀 fake-"), "🦀 ");
        assert_eq!(policy.delta(&mut pending, "sec"), "");
        assert_eq!(policy.delta(&mut pending, "ret done"), "[redacted] done");
        assert!(pending.is_empty());
    }
    #[test]
    fn rejects_unsafe_endpoints_and_hides_parse_errors() {
        for url in [
            "http://example.com/",
            "https://name:token@example.com/",
            "https://example.com/?secret=123",
            "https://example.com/#fragment",
            "https://127.0.0.1/",
        ] {
            let cfg = format!("[requests.get]\nenv='TOKEN'\nurl='{url}'");
            assert!(Secrets::parse(&cfg, |_| None).is_err());
        }
        assert!(!Secrets::parse("secret='private-value'", |_| None)
            .err()
            .unwrap()
            .to_string()
            .contains("private-value"));
    }
}

//! Fixed, user-defined GET requests. No interpolation or model-controlled destination.
use super::{web_fetch::policy::validate_destination, Tool, ToolOutput};
use crate::secrets::{Endpoint, Secrets};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    request: String,
}

pub(crate) struct SecretFetch<'a>(pub &'a Secrets);

impl SecretFetch<'_> {
    fn select(&self, input: &Value) -> Result<(&Endpoint, String)> {
        let request = serde_json::from_value::<Request>(input.clone())
            .map_err(|_| anyhow::anyhow!("Expected a configured request alias only"))?
            .request;
        let endpoint = self
            .0
            .requests
            .get(&request)
            .ok_or_else(|| anyhow::anyhow!("Unavailable secret request"))?;
        Ok((endpoint, request))
    }

    async fn get(&self, endpoint: &Endpoint) -> Result<ToolOutput> {
        let url = reqwest::Url::parse(&endpoint.url)?;
        let addresses = validate_destination(&url)
            .await
            .map_err(|_| anyhow::anyhow!("Secret request destination blocked or unavailable"))?;
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(url.host_str().unwrap(), &addresses)
            .user_agent("claux/1.0")
            .build()?;
        let request = self.request(&client, endpoint)?;
        let response = client
            .execute(request)
            .await
            .map_err(|_| anyhow::anyhow!("Authenticated GET failed"))?;
        response_output(response, self.0).await
    }

    fn request(&self, client: &reqwest::Client, endpoint: &Endpoint) -> Result<reqwest::Request> {
        let token = self
            .0
            .token(&endpoint.env)
            .ok_or_else(|| anyhow::anyhow!("Credential unavailable"))?;
        client
            .get(&endpoint.url)
            .bearer_auth(token)
            .build()
            .map_err(|_| anyhow::anyhow!("Cannot construct authenticated request"))
    }
}

async fn response_output(mut response: reqwest::Response, secrets: &Secrets) -> Result<ToolOutput> {
    ensure!(
        response.status().is_success(),
        "Authenticated GET returned HTTP {}",
        response.status().as_u16()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("Cannot read authenticated response"))?
    {
        ensure!(
            bytes.len() + chunk.len() <= 128 * 1024,
            "Authenticated response exceeds 128 KiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let mut content =
        String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("Expected a UTF-8 response"))?;
    secrets.scrub(&mut content);
    Ok(ToolOutput {
        images: Vec::new(),
        content,
        is_error: false,
        sub_agent: None,
    })
}

#[async_trait::async_trait]
impl Tool for SecretFetch<'_> {
    fn name(&self) -> &str {
        "SecretFetch"
    }
    fn description(&self) -> &str {
        "Run a configured authenticated GET by alias with user approval. Never supply credentials or URLs."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{"request":{"type":"string","enum":self.0.requests.keys().collect::<Vec<_>>()}},"required":["request"],"additionalProperties":false})
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn summarize(&self, input: &Value) -> String {
        self.select(input)
            .map(|(e, name)| format!("{name} · GET {} with {}", e.url, e.env))
            .unwrap_or_else(|_| "Invalid secret request".into())
    }
    async fn execute(&self, input: Value, cancel: CancellationToken) -> Result<ToolOutput> {
        let (endpoint, name) = self.select(&input)?;
        let result = tokio::select! {
            biased;
            _=cancel.cancelled()=>anyhow::bail!("Interrupted by user."),
            r=tokio::time::timeout(std::time::Duration::from_secs(30),self.get(endpoint))=>r.map_err(|_|anyhow::anyhow!("Authenticated GET timed out"))?,
        };
        tracing::info!(request=%name, success=result.is_ok(),"SecretFetch");
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn secrets_only_enter_the_fixed_request_and_echoes_are_scrubbed() {
        let (policy, _) = Secrets::parse(
            "[requests.profile]\nenv='TOKEN'\nurl='https://example.com/me'",
            |_| Some("fake-value".into()),
        )
        .unwrap();
        let tool = SecretFetch(&policy);
        assert!(!tool.input_schema().to_string().contains("fake-value"));
        assert!(tool
            .select(&json!({"request":"profile","url":"https://other.example/"}))
            .is_err());
        assert!(tool.select(&json!({"request":"unknown"})).is_err());
        let input = json!({"request":"profile"});
        let (endpoint, _) = tool.select(&input).unwrap();
        let request = tool.request(&reqwest::Client::new(), endpoint).unwrap();
        assert_eq!(request.url().as_str(), "https://example.com/me");
        assert_eq!(request.headers()["authorization"], "Bearer fake-value");
        let response = crate::test_support::json_response(200, "echo fake-value").await;
        assert_eq!(
            response_output(response, tool.0).await.unwrap().content,
            "echo [redacted]"
        );
        let response = crate::test_support::json_response(403, "bad fake-value").await;
        assert!(!response_output(response, tool.0)
            .await
            .unwrap_err()
            .to_string()
            .contains("fake-value"));
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(tool
            .execute(input, cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("Interrupted"));
    }
}

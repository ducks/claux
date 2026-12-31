//! Independent System One judgments. No chat history, tools, retries or SSE.
use super::{ApiFailure, ApiFailureKind};
use crate::providers::BuiltinProvider;
use anyhow::{ensure, Context, Result};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, io::Read, path::Path, time::Duration};

const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default)]
    pub model: String,
    pub state: Value,
    pub questions: BTreeMap<String, Question>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<Value>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Choice,
    MultiChoice,
    Score,
    Noul,
}

impl Question {
    fn validate(&self) -> bool {
        if self.instructions.trim().is_empty() {
            return false;
        }
        let label = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
        match (self.kind, &self.criteria) {
            (Kind::Choice | Kind::MultiChoice, Some(Value::Object(options))) => {
                options.len() >= 2
                    && options
                        .iter()
                        .all(|(k, v)| !k.trim().is_empty() && label(v))
            }
            (Kind::Score, Some(Value::Array(scale))) => scale.len() >= 2 && scale.iter().all(label),
            (Kind::Noul, None) => true,
            (Kind::Noul, Some(Value::Object(options))) => options
                .iter()
                .all(|(k, v)| matches!(k.as_str(), "true" | "false") && label(v)),
            _ => false,
        }
    }

    fn accepts(&self, answer: &Value) -> bool {
        let probability = |v: &Value| v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n));
        if !answer.is_object() || answer.get("confidence").is_some_and(|v| !probability(v)) {
            return false;
        }
        if answer["type"] == "refusal" {
            return true;
        }
        let options = self.criteria.as_ref().and_then(Value::as_object);
        let valid_choice = |v: &Value| {
            v.as_str()
                .is_some_and(|s| options.is_some_and(|o| o.contains_key(s)))
        };
        let scale = self
            .criteria
            .as_ref()
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if let Some(p) = answer.get("probabilities") {
            if !p.as_object().is_some_and(|map| {
                map.iter().all(|(k, v)| {
                    probability(v)
                        && match self.kind {
                            Kind::Choice | Kind::MultiChoice => {
                                options.is_some_and(|o| o.contains_key(k))
                            }
                            Kind::Score => k.parse::<usize>().is_ok_and(|i| i < scale),
                            Kind::Noul => matches!(k.as_str(), "true" | "false"),
                        }
                })
            }) {
                return false;
            }
        }
        match self.kind {
            Kind::Choice => answer["type"] == "choice" && valid_choice(&answer["choice"]),
            Kind::MultiChoice => {
                answer["type"] == "multi_choice"
                    && answer["choices"]
                        .as_array()
                        .is_some_and(|choices| choices.iter().all(valid_choice))
            }
            Kind::Score => {
                answer["type"] == "score"
                    && answer["score"]
                        .as_f64()
                        .is_some_and(|s| (0.0..=scale.saturating_sub(1) as f64).contains(&s))
            }
            Kind::Noul => answer["type"] == "noul" && probability(&answer["noul"]),
        }
    }
}

impl Request {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.model.trim().is_empty(),
            "Specify a decision model in JSON or with --model"
        );
        ensure!(
            matches!(
                self.state,
                Value::String(_) | Value::Array(_) | Value::Object(_)
            ),
            "state must be text, an object or an array"
        );
        ensure!(
            !self.questions.is_empty()
                && self
                    .questions
                    .iter()
                    .all(|(name, q)| !name.trim().is_empty() && q.validate()),
            "Provide named questions with nonempty instructions and valid criteria"
        );
        Ok(())
    }

    fn validate_response(&self, value: &Value) -> Result<()> {
        ensure!(
            value.get("error").is_none()
                && value["answers"]
                    .as_object()
                    .is_some_and(|answers| answers.len() == self.questions.len()
                        && self
                            .questions
                            .iter()
                            .all(|(id, q)| answers.get(id).is_some_and(|a| q.accepts(a)))),
            ApiFailure::protocol_error("Missing or invalid decision answers")
        );
        Ok(())
    }
}

pub struct DecisionClient {
    http: Client,
    url: Url,
    key: String,
}

impl DecisionClient {
    pub fn new(endpoint: &str, key: String) -> Result<Self> {
        let url = Url::parse(endpoint).context("Invalid decision endpoint")?;
        let local = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
            || url.host_str() == Some("localhost");
        ensure!(
            (url.scheme() == "https" || (local && url.scheme() == "http"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Use a credential-free HTTPS endpoint or loopback HTTP URL"
        );
        ensure!(!key.trim().is_empty(), "Decision API key is empty");
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self { http, url, key })
    }

    pub async fn decide(&self, request: &Request) -> Result<Value> {
        request.validate()?;
        let body = serde_json::to_vec(request)?;
        ensure!(body.len() <= LIMIT, "Decision request exceeds 2 MiB");
        let mut response = self
            .http
            .post(self.url.clone())
            .bearer_auth(&self.key)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| {
                ApiFailure::new(
                    ApiFailureKind::Network,
                    "Decision request failed or timed out",
                )
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(ApiFailure::new(
                super::error::classify(Some(status), None),
                format!("Decision provider returned HTTP {status}"),
            )
            .with_status(Some(status))
            .into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| {
            ApiFailure::new(ApiFailureKind::Network, "Interrupted decision response")
        })? {
            ensure!(
                bytes.len() + chunk.len() <= LIMIT,
                ApiFailure::protocol_error("Decision response exceeds 2 MiB")
            );
            bytes.extend_from_slice(&chunk);
        }
        let response: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ApiFailure::protocol_error("Invalid decision response JSON"))?;
        // Responses retain provider metadata. Never export an echoed bearer
        // credential, even if the provider encoded it with JSON escapes.
        ensure!(
            !contains_secret(&response, &self.key),
            ApiFailure::protocol_error("Decision response contained credential material")
        );
        request.validate_response(&response)?;
        Ok(response)
    }
}

fn contains_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(text) => text.contains(secret),
        Value::Array(items) => items.iter().any(|item| contains_secret(item, secret)),
        Value::Object(fields) => fields
            .iter()
            .any(|(name, item)| name.contains(secret) || contains_secret(item, secret)),
        _ => false,
    }
}

pub async fn run(
    input: &Path,
    model: Option<&str>,
    endpoint: Option<&str>,
    key_env: Option<&str>,
) -> Result<Value> {
    let reader: Box<dyn Read> = if input == Path::new("-") {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(input)?)
    };
    let mut bytes = Vec::new();
    reader.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "Decision request exceeds 2 MiB");
    let mut request: Request = serde_json::from_slice(&bytes).map_err(|e| anyhow::anyhow!("Invalid decision request at line {}, column {}. Expected state, questions and optional model.",e.line(),e.column()))?;
    if let Some(model) = model {
        request.model = model.into();
    }
    request.validate()?;
    let client = if let Some(endpoint) = endpoint {
        let name = key_env.context("Custom endpoints require --api-key-env")?;
        let key = std::env::var(name).context("Decision API key variable is unset")?;
        DecisionClient::new(endpoint, key)?
    } else {
        let provider = BuiltinProvider::OpenRouter.descriptor();
        let key = provider
            .api_key()?
            .context("Set OPENROUTER_API_KEY or run claux auth login openrouter")?;
        DecisionClient::new(
            &format!("{}/decisions", provider.base_url.trim_end_matches('/')),
            key,
        )?
    };
    client.decide(&request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> Request {
        serde_json::from_value(json!({
            "model":"test","state":{"service":"example"},
            "questions":{
                "owner":{"type":"choice","instructions":"Who?", "criteria":{"a":"A","b":"B"}},
                "urgent":{"type":"noul","instructions":"Urgent?"},
                "priority":{"type":"score","instructions":"Priority?", "criteria":["low","high"]},
                "tags":{"type":"multi_choice","instructions":"Tags?", "criteria":{"a":"A","b":"B"}}
            }
        }))
        .unwrap()
    }

    #[test]
    fn validates_typed_answers_without_requiring_usage_or_confidence() {
        let req = request();
        req.validate().unwrap();
        let mut response = json!({"answers":{
            "owner":{"type":"choice","choice":"b"},
            "urgent":{"type":"noul","noul":0.21},
            "priority":{"type":"score","score":0.6},
            "tags":{"type":"multi_choice","choices":["a","b"]}
        }});
        req.validate_response(&response).unwrap();
        for (id, bad) in [
            ("owner", json!({"type":"choice","choice":"missing"})),
            (
                "owner",
                json!({"type":"choice","choice":"b","probabilities":{"b":1.2}}),
            ),
            ("urgent", json!({"type":"noul","noul":-1})),
            ("priority", json!({"type":"score","score":2})),
            ("tags", json!({"type":"multi_choice","choices":["missing"]})),
            ("tags", json!(null)),
        ] {
            let mut invalid = response.clone();
            invalid["answers"][id] = bad;
            assert!(req.validate_response(&invalid).is_err());
        }
        response["answers"]["urgent"] = json!({"type":"refusal"});
        req.validate_response(&response).unwrap();
        response["answers"].as_object_mut().unwrap().remove("owner");
        assert!(req.validate_response(&response).is_err());
    }

    #[test]
    fn rejects_invalid_criteria_and_insecure_endpoints() {
        let mut req = request();
        req.questions.get_mut("owner").unwrap().criteria = Some(json!({"one":"one"}));
        assert!(req.validate().is_err());
        req.questions.clear();
        assert!(req.validate().is_err());
        for endpoint in [
            "http://example.org/v1/systemone",
            "https://user:pass@example.org",
            "https://example.org/?key=foo",
        ] {
            assert!(DecisionClient::new(endpoint, "fixture".into()).is_err());
        }
    }
}

use anyhow::Result;
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::provider::{Provider, ProviderStream};
use super::stream::{self, ApiEvent};
use super::types::{ContentBlock, Message, MessageContent, ToolDefinition};
use crate::config::AnthropicApiKey;
use crate::context::SYSTEM_PROMPT_BLOCK_SEPARATOR;

/// Anthropic Messages API provider.
pub struct AnthropicProvider {
    api_key: AnthropicApiKey,
    model: String,
    api_url: String,
    http: reqwest::Client,
    timeouts: super::RequestTimeouts,
}

impl AnthropicProvider {
    pub fn with_timeouts(mut self, timeouts: super::RequestTimeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    pub fn new(api_key: AnthropicApiKey, model: &str) -> Self {
        Self::with_base_url(
            api_key,
            model,
            crate::providers::BuiltinProvider::Anthropic
                .descriptor()
                .base_url,
        )
    }

    pub fn with_base_url(api_key: AnthropicApiKey, model: &str, base_url: &str) -> Self {
        Self {
            api_key,
            model: model.to_string(),
            api_url: format!("{}/messages", base_url.trim_end_matches('/')),
            http: reqwest::Client::new(),
            timeouts: Default::default(),
        }
    }
}

fn without_provider_reasoning(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Blocks(blocks) => {
                let blocks = blocks
                    .iter()
                    .filter(|block| !matches!(block, ContentBlock::Reasoning { .. }))
                    .cloned()
                    .collect::<Vec<_>>();
                (!blocks.is_empty()).then(|| Message {
                    origin: None,
                    role: message.role.clone(),
                    content: MessageContent::Blocks(blocks),
                })
            }
            MessageContent::Text(_) => Some(Message {
                origin: None,
                ..message.clone()
            }),
        })
        .collect()
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    fn set_model(&mut self, model: &str) {
        self.model = model.to_string();
    }

    async fn stream(
        &self,
        messages: &[Message],
        system: &str,
        tools: &[ToolDefinition],
        max_tokens: u32,
        cancel: CancellationToken,
    ) -> Result<ProviderStream> {
        let (tx, rx) = mpsc::channel(256);

        // Split system prompt into an array of text blocks:
        // Block 0: static claux instructions (identical across sessions)
        // Block 1: runtime context (environment, git status, project files)
        let system_blocks: Vec<serde_json::Value> = system
            .split(SYSTEM_PROMPT_BLOCK_SEPARATOR)
            .map(|block| {
                json!({
                    "type": "text",
                    "text": block,
                })
            })
            .collect();

        let messages = without_provider_reasoning(messages);

        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens,
            "system": system_blocks,
            "messages": messages,
            "stream": true,
        });

        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }

        nest_tool_result_images(&mut body);
        add_cache_breakpoints(&mut body);

        let mut request = self
            .http
            .post(&self.api_url)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json");

        request = request.header("x-api-key", self.api_key.expose());

        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(super::error::cancelled_error()),
            result = tokio::time::timeout(
                self.timeouts.headers(),
                request.json(&body).send(),
            ) => match result {
                Err(_) => return Err(super::error::headers_timeout_error("anthropic", &self.model)),
                Ok(Err(error)) => return Err(super::error::transport_error(error, "anthropic", &self.model)),
                Ok(Ok(response)) => response,
            },
        };

        if !response.status().is_success() {
            return Err(super::error::http_error(
                response,
                "anthropic",
                &self.model,
                self.api_key.expose(),
            )
            .await);
        }

        let stream_cancel = cancel.child_token();
        let reader_cancel = stream_cancel.clone();
        let error_tx = tx.clone();
        let model = self.model.clone();
        let idle = self.timeouts.stream_idle();
        tokio::spawn(async move {
            if let Err(e) = stream::read_sse_stream(response, tx, reader_cancel, &model, idle).await
            {
                // Classify before wrapping: the prefix is for display, and
                // must not erase what the failure was.
                let failure = super::error::classify_reader_error(&e).prefixed("SSE stream error");
                tracing::error!(kind = ?failure.kind, "Provider stream reader failed");
                let _ = error_tx.send(ApiEvent::Error(failure)).await;
            }
        });

        Ok(ProviderStream::new(rx, stream_cancel).with_secret(self.api_key.expose()))
    }
}

/// Rewrite tool_result blocks that carry images into Anthropic's nested
/// content form: `content` becomes an array with the text first, then one
/// image block per source. The flat `images` field exists only for our
/// internal representation and cross-adapter reuse.
fn nest_tool_result_images(body: &mut serde_json::Value) {
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    for message in messages.iter_mut() {
        let Some(blocks) = message["content"].as_array_mut() else {
            continue;
        };
        for block in blocks.iter_mut() {
            if block["type"] != "tool_result" {
                continue;
            }
            let Some(images) = block.as_object_mut().and_then(|o| o.remove("images")) else {
                continue;
            };
            let Some(sources) = images.as_array().filter(|a| !a.is_empty()) else {
                continue;
            };
            let text = block
                .get("content")
                .and_then(|c| c.as_str())
                .unwrap_or_default()
                .to_string();
            let mut content = vec![json!({"type": "text", "text": text})];
            content.extend(
                sources
                    .iter()
                    .map(|source| json!({"type": "image", "source": source})),
            );
            block["content"] = json!(content);
        }
    }
}

/// Insert ephemeral cache_control breakpoints into a request body.
///
/// The cached prefix is tools -> system -> messages, so one breakpoint on
/// the last system block caches everything stable for the session, and
/// moving breakpoints on the last two user messages cache the growing
/// conversation: each turn reads the cache entry written at the previous
/// user message and extends it. Two moving breakpoints (not one) so the
/// previous turn's boundary stays explicitly marked however many blocks
/// the last turn appended. 3 breakpoints total, under the API's limit of 4.
///
/// Prompts below the model's minimum cacheable length just ignore
/// cache_control, so this is safe to apply unconditionally.
fn add_cache_breakpoints(body: &mut serde_json::Value) {
    if let Some(blocks) = body["system"].as_array_mut() {
        if let Some(last) = blocks.last_mut() {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
    }

    if let Some(messages) = body["messages"].as_array_mut() {
        let last_two_user: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m["role"] == "user")
            .map(|(i, _)| i)
            .rev()
            .take(2)
            .collect();

        for idx in last_two_user {
            mark_last_block(&mut messages[idx]);
        }
    }
}

/// Set cache_control on the final content block of a message. Plain-string
/// content is lifted into an equivalent single text block, since
/// cache_control can only live on blocks.
fn mark_last_block(message: &mut serde_json::Value) {
    let content = &mut message["content"];

    if let Some(text) = content.as_str() {
        *content = json!([{
            "type": "text",
            "text": text,
            "cache_control": {"type": "ephemeral"},
        }]);
        return;
    }

    if let Some(blocks) = content.as_array_mut() {
        if let Some(last) = blocks.last_mut() {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_base_url_targets_compatible_messages_endpoint() {
        let provider = AnthropicProvider::with_base_url(
            AnthropicApiKey::new("key".to_string()),
            "model",
            "https://gateway.example/v1/",
        );

        assert_eq!(provider.api_url, "https://gateway.example/v1/messages");
    }

    #[test]
    fn nests_tool_result_images_into_content_blocks() {
        use crate::api::types::ImageSource;
        let mut body = body_with(vec![Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "tu_1".to_string(),
                content: "Read image".to_string(),
                images: vec![ImageSource {
                    source_type: "base64".to_string(),
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                }],
                is_error: None,
            },
            ContentBlock::ToolResult {
                tool_use_id: "tu_2".to_string(),
                content: "plain".to_string(),
                images: Vec::new(),
                is_error: None,
            },
        ])]);
        nest_tool_result_images(&mut body);

        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["content"][0]["type"], "text");
        assert_eq!(blocks[0]["content"][0]["text"], "Read image");
        assert_eq!(blocks[0]["content"][1]["type"], "image");
        assert_eq!(blocks[0]["content"][1]["source"]["media_type"], "image/png");
        assert!(blocks[0].get("images").is_none());
        // Image-free results keep the plain string content.
        assert_eq!(blocks[1]["content"], "plain");
    }
    use crate::api::types::{ContentBlock, Message};

    fn body_with(messages: Vec<Message>) -> serde_json::Value {
        json!({
            "model": "claude-test",
            "system": [
                {"type": "text", "text": "block a"},
                {"type": "text", "text": "block b"},
            ],
            "messages": messages,
        })
    }

    #[test]
    fn context_attribution_is_local_to_claux() {
        use crate::api::types::Origin;
        let local = [
            Message::user("retain").attributed(Origin::Pinned),
            Message::assistant_text("handoff").attributed(Origin::Summary {
                folded: 3,
                retained: 1,
            }),
        ];
        let wire = serde_json::to_value(without_provider_reasoning(&local)).unwrap();
        assert_eq!(
            wire,
            json!([{"role":"user","content":"retain"},{"role":"assistant","content":"handoff"}])
        );
    }

    #[test]
    fn removes_openrouter_reasoning_before_anthropic_requests() {
        let messages = without_provider_reasoning(&[Message::assistant_blocks(vec![
            ContentBlock::Reasoning {
                text: Some("private".to_string()),
                details: vec![json!({"type": "reasoning.text", "text": "private"})],
            },
            ContentBlock::Text {
                text: "visible".to_string(),
            },
        ])]);

        let MessageContent::Blocks(blocks) = &messages[0].content else {
            panic!("expected blocks");
        };
        assert!(matches!(blocks.as_slice(), [ContentBlock::Text { text }] if text == "visible"));
    }

    #[test]
    fn marks_last_system_block_only() {
        let mut body = body_with(vec![Message::user("hi")]);
        add_cache_breakpoints(&mut body);

        let system = body["system"].as_array().unwrap();
        assert!(system[0].get("cache_control").is_none());
        assert_eq!(system[1]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn lifts_string_content_to_cached_text_block() {
        let mut body = body_with(vec![Message::user("hello")]);
        add_cache_breakpoints(&mut body);

        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "hello");
        assert_eq!(content[0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn marks_last_two_user_messages_not_assistant() {
        let mut body = body_with(vec![
            Message::user("first"),
            Message::assistant_text("reply one"),
            Message::user("second"),
            Message::assistant_text("reply two"),
            Message::user("third"),
        ]);
        add_cache_breakpoints(&mut body);

        let messages = body["messages"].as_array().unwrap();
        // Oldest user message: no breakpoint
        assert!(messages[0]["content"].is_string());
        // Assistant messages untouched
        assert!(messages[1]["content"].is_string());
        assert!(messages[3]["content"].is_string());
        // Last two user messages: marked
        assert_eq!(
            messages[2]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(
            messages[4]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn marks_final_block_of_tool_results_message() {
        // Tool-result turns are user-role messages with block content; the
        // breakpoint must land on the last block, and tool_result blocks
        // accept cache_control.
        let mut body = body_with(vec![Message::tool_results(vec![
            ContentBlock::ToolResult {
                tool_use_id: "tu_1".to_string(),
                content: "one".to_string(),
                images: Vec::new(),
                is_error: None,
            },
            ContentBlock::ToolResult {
                tool_use_id: "tu_2".to_string(),
                content: "two".to_string(),
                images: Vec::new(),
                is_error: None,
            },
        ])]);
        add_cache_breakpoints(&mut body);

        let content = body["messages"][0]["content"].as_array().unwrap();
        assert!(content[0].get("cache_control").is_none());
        assert_eq!(content[1]["cache_control"]["type"], "ephemeral");
        // The block is otherwise intact
        assert_eq!(content[1]["type"], "tool_result");
        assert_eq!(content[1]["tool_use_id"], "tu_2");
    }

    #[test]
    fn total_breakpoints_never_exceed_api_limit() {
        // Long tool-heavy conversation: still exactly 3 breakpoints
        // (1 system + 2 moving), under the API's limit of 4.
        let mut messages = Vec::new();
        for i in 0..10 {
            messages.push(Message::user(&format!("turn {i}")));
            messages.push(Message::assistant_text(&format!("reply {i}")));
        }
        let mut body = body_with(messages);
        add_cache_breakpoints(&mut body);

        let count = |v: &serde_json::Value| -> usize {
            let mut n = 0;
            if let Some(arr) = v.as_array() {
                for item in arr {
                    if item.get("cache_control").is_some() {
                        n += 1;
                    }
                    if let Some(content) = item["content"].as_array() {
                        n += content
                            .iter()
                            .filter(|b| b.get("cache_control").is_some())
                            .count();
                    }
                }
            }
            n
        };

        let total = count(&body["system"]) + count(&body["messages"]);
        assert_eq!(total, 3);
    }
}

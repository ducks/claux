use super::{Tool, ToolOutput};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// Advisory only. The coordinator separately pins executable checks.
pub(super) struct ProposeCriteria;

#[async_trait::async_trait]
impl Tool for ProposeCriteria {
    fn name(&self) -> &str {
        "ProposeCriteria"
    }
    fn description(&self) -> &str {
        "Before editing, propose observable outcomes specific to the user request. Omit for questions. These are review criteria only, never commands or proof of completion."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{"criteria":{"type":"array","minItems":1,"maxItems":6,"items":{"type":"string","minLength":1,"maxLength":500}}},"required":["criteria"],"additionalProperties":false})
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn summarize(&self, input: &Value) -> String {
        format!("Proposed outcomes: {}", input["criteria"])
    }
    async fn execute(&self, input: Value, cancel: CancellationToken) -> Result<ToolOutput> {
        ensure!(!cancel.is_cancelled(), "Cancelled");
        let criteria: Vec<String> = serde_json::from_value(input["criteria"].clone())?;
        ensure!(
            input.as_object().is_some_and(|obj| obj.len() == 1)
                && (1..=6).contains(&criteria.len())
                && criteria
                    .iter()
                    .all(|s| !s.trim().is_empty() && s.chars().count() <= 500),
            "Supply 1–6 nonempty outcomes of at most 500 characters each"
        );
        Ok(ToolOutput {
            images: Vec::new(),
            content: self.summarize(&input),
            is_error: false,
            sub_agent: None,
        })
    }
}

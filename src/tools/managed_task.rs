//! Model access to durable background tasks, scoped to this conversation.
use super::{Tool, ToolOutput};
use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub struct ManagedTaskTool {
    config: crate::config::Config,
    resolved: crate::config::ResolvedModel,
    cwd: PathBuf,
    owned: Mutex<HashSet<String>>,
}

impl ManagedTaskTool {
    pub fn new(
        config: crate::config::Config,
        resolved: crate::config::ResolvedModel,
        cwd: PathBuf,
    ) -> Self {
        Self {
            config,
            resolved,
            cwd,
            owned: Mutex::new(HashSet::new()),
        }
    }

    fn worker_model(&self, model: Option<&str>) -> Result<crate::config::ResolvedModel> {
        let Some(model) = model else {
            return Ok(self.resolved.clone());
        };
        ensure!(
            !model.trim().is_empty(),
            "model must be a configured profile or model ID"
        );
        if self.config.model_profiles.is_empty() {
            ensure!(
                self.config.available_models().iter().any(|id| id == model),
                "model '{model}' is not configured; choose one of: {}",
                self.config.available_models().join(", ")
            );
        }
        self.config.resolve_model(model)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    action: String,
    task_id: Option<String>,
    prompt: Option<String>,
    model: Option<String>,
}

#[async_trait]
impl Tool for ManagedTaskTool {
    fn name(&self) -> &str {
        "TaskManage"
    }
    fn description(&self) -> &str {
        "Start and manage durable background research tasks for this conversation. Workers run independently in the current workspace, with read-only tools and no nested agents or MCP. They do not receive this conversation: include needed context. Use status to inspect their report and result. Tasks remain running when the conversation ends; the user can also inspect them with /tasks. For start, optionally choose a configured model profile using model (for example, delegate a code review to GLM); omit it to inherit this conversation's model. Only tasks started in this conversation are accessible."
    }
    fn input_schema(&self) -> Value {
        let mut models = if self.config.model_profiles.is_empty() {
            self.config.available_models()
        } else {
            self.config
                .model_profiles
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        models.sort();
        json!({"type":"object","properties":{
            "action":{"type":"string","enum":["start","list","status","send","cancel"]},
            "task_id":{"type":"string","description":"Exact ID returned by start; required for status, send, and cancel"},
            "prompt":{"type":"string","description":"Self-contained instructions for start or send"},
            "model":{"type":"string","enum":models,"description":"Configured model profile to use for start only. Omit to inherit the current model. Does not change the parent model or worker permissions."}
        },"required":["action"],"additionalProperties":false})
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn summarize(&self, input: &Value) -> String {
        let action = input["action"].as_str().unwrap_or("manage");
        let detail = input["prompt"]
            .as_str()
            .or_else(|| input["task_id"].as_str())
            .unwrap_or("");
        let model = input["model"]
            .as_str()
            .map(|model| format!(" [{model}]"))
            .unwrap_or_default();
        format!(
            "Background task {action}{model}: {}",
            detail.chars().take(80).collect::<String>()
        )
    }
    fn reset_session(&self) {
        self.owned.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    async fn execute(&self, input: Value, cancel: CancellationToken) -> Result<ToolOutput> {
        if cancel.is_cancelled() {
            return Ok(super::interrupted_output());
        }
        let params: Params = serde_json::from_value(input)?;
        ensure!(
            params.model.is_none() || params.action == "start",
            "model is only valid for start; existing tasks keep their pinned model"
        );
        let mut owned = self.owned.lock().unwrap_or_else(|e| e.into_inner());
        let value = match (params.action.as_str(), params.task_id.as_deref(), params.prompt.as_deref()) {
            ("start", None, Some(prompt)) => {
                ensure!(owned.len() < 16, "This conversation has reached its 16-task limit");
                let resolved = self.worker_model(params.model.as_deref())?;
                let state = crate::managed::start_model_task(&self.config, &resolved, &self.cwd, prompt)?;
                owned.insert(state["id"].as_str().context("Task has no ID")?.to_string());
                state
            }
            ("list", None, None) => {
                let mut ids: Vec<_> = owned.iter().collect();
                ids.sort();
                let states: Result<Vec<_>> = ids.into_iter().map(|id| crate::managed::model_task_status(id)).collect();
                json!(states?)
            }
            (action @ ("status" | "cancel"), Some(id), None) => {
                ensure!(owned.contains(id), "Task was not started in this conversation");
                if action == "status" { crate::managed::model_task_status(id)? } else { crate::managed::model_task_cancel(id)? }
            }
            ("send", Some(id), Some(prompt)) => {
                ensure!(owned.contains(id), "Task was not started in this conversation");
                crate::managed::model_task_send(id, prompt)?
            }
            _ => bail!("Use start with prompt; list; status/cancel with task_id; or send with task_id and prompt"),
        };
        Ok(ToolOutput {
            images: Vec::new(),
            content: value.to_string(),
            is_error: false,
            sub_agent: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{PermissionChecker, PermissionMode, PermissionResult};

    #[tokio::test]
    async fn task_ids_are_scoped_to_the_current_conversation() -> Result<()> {
        let config = crate::config::Config::default();
        let resolved = config.default_resolved_model()?;
        let tool = ManagedTaskTool::new(config, resolved, std::env::current_dir()?);
        assert!(tool
            .execute(
                json!({"action":"status","task_id":"someone-elses-task"}),
                CancellationToken::new()
            )
            .await
            .is_err());
        tool.owned.lock().unwrap().insert("owned-task".into());
        tool.reset_session();
        assert!(tool
            .execute(
                json!({"action":"cancel","task_id":"owned-task"}),
                CancellationToken::new()
            )
            .await
            .is_err());
        assert!(tool
            .execute(
                json!({"action":"start","prompt":"x","cwd":"/"}),
                CancellationToken::new()
            )
            .await
            .is_err());
        Ok(())
    }

    fn configured_tool() -> ManagedTaskTool {
        let config: crate::config::Config = toml::from_str(
            r#"
default_model = "parent-model"
default_profile = "parent"
[providers.primary]
type = "openai"
base_url = "http://localhost:10001/v1"
api_key = "private-parent-key"
[providers.reviewer]
type = "openai"
base_url = "http://localhost:10002/v1"
api_key = "private-review-key"
[model_profiles.parent]
provider = "primary"
model = "parent-model"
[model_profiles.glm]
provider = "reviewer"
model = "glm-model"
reasoning_effort = "high"
"#,
        )
        .unwrap();
        let resolved = config.default_resolved_model().unwrap();
        ManagedTaskTool::new(config, resolved, std::env::current_dir().unwrap())
    }

    #[test]
    fn worker_selection_preserves_parent_and_exposes_only_profile_names() {
        let tool = configured_tool();
        assert_eq!(
            tool.worker_model(None).unwrap().binding,
            tool.resolved.binding
        );
        let review = tool.worker_model(Some("glm")).unwrap();
        assert_eq!(review.binding.provider, "reviewer");
        assert_eq!(review.binding.model, "glm-model");
        assert_eq!(review.binding.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            tool.worker_model(Some("glm-model")).unwrap().binding,
            review.binding
        );
        assert_eq!(tool.resolved.binding.profile, "parent");
        let schema = tool.input_schema();
        assert_eq!(
            schema["properties"]["model"]["enum"],
            json!(["glm", "parent"])
        );
        assert!(!schema.to_string().contains("private-"));
        assert!(tool
            .summarize(&json!({"action":"start","model":"glm","prompt":"review"}))
            .contains("[glm]"));
    }

    #[tokio::test]
    async fn invalid_model_selection_is_rejected_before_launch() {
        let tool = configured_tool();
        for model in ["unknown", "", "   "] {
            let error = tool
                .execute(
                    json!({"action":"start","prompt":"review","model":model}),
                    CancellationToken::new(),
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains("model"));
            assert!(tool.owned.lock().unwrap().is_empty());
        }
        let error = tool
            .execute(
                json!({"action":"list","model":"glm"}),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("only valid for start"));
    }

    #[test]
    fn legacy_selection_requires_a_configured_model() {
        let config = crate::config::Config {
            model: "parent".into(),
            models: vec!["fast".into()],
            ..Default::default()
        };
        let resolved = config.default_resolved_model().unwrap();
        let tool = ManagedTaskTool::new(config, resolved, std::env::current_dir().unwrap());
        assert_eq!(
            tool.worker_model(Some("fast")).unwrap().binding.model,
            "fast"
        );
        assert!(tool.worker_model(Some("unconfigured")).is_err());
    }

    #[test]
    fn task_tool_uses_normal_mutation_permissions() {
        let input = json!({"action":"start","prompt":"inspect"});
        assert!(matches!(
            PermissionChecker::new(PermissionMode::Default).check("TaskManage", &input, false),
            PermissionResult::Ask { .. }
        ));
        assert!(matches!(
            PermissionChecker::new(PermissionMode::Plan).check("TaskManage", &input, false),
            PermissionResult::Deny(_)
        ));
    }
}

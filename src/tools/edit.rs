use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt::Write;
use std::sync::Arc;

use super::{interrupted_output, Tool, ToolOutput};
use crate::sandbox::SandboxPolicy;

pub struct EditTool {
    sandbox_policy: Arc<SandboxPolicy>,
}

impl EditTool {
    pub fn new(sandbox_policy: Arc<SandboxPolicy>) -> Self {
        Self { sandbox_policy }
    }
}

#[derive(Deserialize)]
struct Params {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "Edit"
    }

    fn description(&self) -> &str {
        "Edit a file by replacing old_string with new_string. The old_string must match exactly."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "Absolute path to the file to edit"
                },
                "old_string": {
                    "type": "string",
                    "description": "Exact string to find and replace"
                },
                "new_string": {
                    "type": "string",
                    "description": "Replacement string"
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace all occurrences (default: false)"
                }
            },
            "required": ["file_path", "old_string", "new_string"]
        })
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn summarize(&self, input: &Value) -> String {
        input["file_path"].as_str().unwrap_or("?").to_string()
    }

    #[allow(clippy::manual_find)]
    async fn execute(
        &self,
        input: Value,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<ToolOutput> {
        if cancel.is_cancelled() {
            return Ok(interrupted_output());
        }
        let params: Params = serde_json::from_value(input)?;
        let requested = crate::tools::read::expand_tilde(&params.file_path);

        if !requested.exists() {
            return Ok(ToolOutput {
                images: Vec::new(),
                sub_agent: None,
                content: format!("File does not exist: {}", params.file_path),
                is_error: true,
            });
        }
        let path = match self.sandbox_policy.authorize_write(&requested) {
            Ok(path) => path,
            Err(error) => return Ok(super::sandbox_denied_output(error)),
        };

        let content = self.sandbox_policy.read_for_edit(&path)?;
        let count = content.matches(&params.old_string).count();

        if count == 0 {
            return Ok(ToolOutput {
                images: Vec::new(),
                sub_agent: None,
                content: format!("old_string not found in {}", params.file_path),
                is_error: true,
            });
        }

        if count > 1 && !params.replace_all {
            return Ok(ToolOutput {
                images: Vec::new(),
                sub_agent: None,
                content: format!(
                    "old_string appears {count} times. Use replace_all or provide more context."
                ),
                is_error: true,
            });
        }

        let new_content = if params.replace_all {
            content.replace(&params.old_string, &params.new_string)
        } else {
            content.replacen(&params.old_string, &params.new_string, 1)
        };

        // Cancellation can race with the read and replacement work. The
        // final check is the mutation boundary: once it passes, report the
        // completed write rather than pretending it was rolled back.
        if cancel.is_cancelled() {
            return Ok(interrupted_output());
        }
        self.sandbox_policy.write_authorized(&path, &new_content)?;

        // Show context around the edit
        let new_lines: Vec<&str> = new_content.lines().collect();
        for (i, line) in new_lines.iter().enumerate() {
            if line.contains(&params.new_string) {
                let start = i.saturating_sub(3);
                let end = (i + 4).min(new_lines.len());

                let mut result = format!("Updated {}. Snippet:\n", params.file_path);
                for (j, l) in new_lines[start..end].iter().enumerate() {
                    let _ = writeln!(result, "{}\t{}", start + j + 1, l);
                }
                return Ok(ToolOutput {
                    images: Vec::new(),
                    sub_agent: None,
                    content: result,
                    is_error: false,
                });
            }
        }

        Ok(ToolOutput {
            images: Vec::new(),
            sub_agent: None,
            content: format!("Updated {}", params.file_path),
            is_error: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    fn tool() -> EditTool {
        EditTool::new(Arc::new(SandboxPolicy::unrestricted_for_tests()))
    }

    #[tokio::test]
    async fn edit_replaces_string() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "hello world").unwrap();

        let result = tool()
            .execute(
                json!({
                    "file_path": tmp.path().to_str().unwrap(),
                    "old_string": "hello",
                    "new_string": "goodbye"
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(content, "goodbye world");
    }

    #[tokio::test]
    async fn edit_fails_on_missing_string() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "hello world").unwrap();

        let result = tool()
            .execute(
                json!({
                    "file_path": tmp.path().to_str().unwrap(),
                    "old_string": "nonexistent",
                    "new_string": "replacement"
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("not found"));
    }

    #[tokio::test]
    async fn edit_fails_on_ambiguous_match() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "aaa bbb aaa").unwrap();

        let result = tool()
            .execute(
                json!({
                    "file_path": tmp.path().to_str().unwrap(),
                    "old_string": "aaa",
                    "new_string": "ccc"
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("2 times"));
    }

    #[tokio::test]
    async fn edit_replace_all() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "aaa bbb aaa").unwrap();

        let result = tool()
            .execute(
                json!({
                    "file_path": tmp.path().to_str().unwrap(),
                    "old_string": "aaa",
                    "new_string": "ccc",
                    "replace_all": true
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(content, "ccc bbb ccc");
    }

    #[tokio::test]
    async fn edit_nonexistent_file() {
        let result = tool()
            .execute(
                json!({
                    "file_path": "/tmp/definitely_does_not_exist_12345",
                    "old_string": "a",
                    "new_string": "b"
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
    }

    #[tokio::test]
    async fn cancelled_edit_does_not_modify_the_file() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), "keep this").unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let result = tool()
            .execute(
                json!({
                    "file_path": tmp.path().to_str().unwrap(),
                    "old_string": "keep",
                    "new_string": "replace"
                }),
                cancel,
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert_eq!(result.content, "Interrupted by user.");
        assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), "keep this");
    }
}

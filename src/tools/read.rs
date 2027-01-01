use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt::Write;
use std::io::BufRead;
use std::sync::Arc;

use super::{interrupted_output, Tool, ToolOutput};
use crate::sandbox::SandboxPolicy;

pub struct ReadTool {
    baseline: Option<std::path::PathBuf>,
    sandbox_policy: Arc<SandboxPolicy>,
}

impl ReadTool {
    pub fn new(sandbox_policy: Arc<SandboxPolicy>) -> Self {
        Self {
            sandbox_policy,
            baseline: None,
        }
    }
    pub(super) fn review(baseline: &std::path::Path) -> Result<Self> {
        Ok(Self {
            sandbox_policy: Arc::new(SandboxPolicy::workspace_only(std::env::current_dir()?)?),
            baseline: Some(baseline.to_owned()),
        })
    }
}

const MAX_READ_LINES: usize = 2_000;

#[derive(Deserialize)]
struct Params {
    file_path: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "Read"
    }

    fn description(&self) -> &str {
        "Read a file from the filesystem. Returns content with line numbers. Image files (PNG, JPEG, GIF, WebP) are returned as viewable images instead of text."
    }

    fn input_schema(&self) -> Value {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "Absolute path to the file to read"
                },
                "offset": {
                    "type": "integer",
                    "description": "Line number to start reading from (1-indexed)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Number of lines to read"
                }
            },
            "required": ["file_path"]
        });
        if self.baseline.is_some() {
            schema["properties"]["file_path"]["description"] =
                json!("Exact repository-relative path");
            schema["properties"]["artifact"] =
                json!({"type":"string","enum":["baseline","candidate"]});
            schema["properties"]["limit"]["minimum"] = json!(1);
            schema["required"] = json!(["file_path", "artifact"]);
        }
        schema
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        let path = input["file_path"].as_str().unwrap_or("?");
        match input["offset"].as_u64() {
            Some(offset) => format!("{path} (from line {offset})"),
            None => path.to_string(),
        }
    }

    async fn execute(
        &self,
        input: Value,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<ToolOutput> {
        let artifact = input["artifact"].as_str().map(str::to_owned);
        let mut params: Params = serde_json::from_value(input)?;
        let mut sandbox_policy = self.sandbox_policy.clone();
        if let Some(base) = &self.baseline {
            anyhow::ensure!(
                !params.file_path.is_empty()
                    && params
                        .file_path
                        .split('/')
                        .all(|s| !matches!(s, "" | "." | "..")
                            && !s.starts_with('~')
                            && !s.contains('\\')),
                "Use a repository-relative path"
            );
            anyhow::ensure!(params.limit != Some(0), "Read at least one line for review");
            match artifact.as_deref() {
                Some("baseline") => {
                    sandbox_policy = Arc::new(SandboxPolicy::workspace_only(base)?);
                    params.file_path = base
                        .join(params.file_path)
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("Non-UTF8 path"))?
                        .into();
                }
                Some("candidate") => {}
                _ => anyhow::bail!("Choose baseline or candidate"),
            }
        }
        tokio::task::spawn_blocking(move || read_file(params, cancel, &sandbox_policy)).await?
    }
}

fn read_file(
    params: Params,
    cancel: tokio_util::sync::CancellationToken,
    sandbox_policy: &SandboxPolicy,
) -> Result<ToolOutput> {
    if cancel.is_cancelled() {
        return Ok(interrupted_output());
    }

    let requested = expand_tilde(&params.file_path);
    if !requested.exists() {
        return Ok(ToolOutput {
            images: Vec::new(),
            sub_agent: None,
            content: format!("File does not exist: {}", params.file_path),
            is_error: true,
        });
    }
    let path = match sandbox_policy.authorize_read(&requested) {
        Ok(path) => path,
        Err(error) => return Ok(super::sandbox_denied_output(error)),
    };
    if !path.is_file() {
        return Ok(ToolOutput {
            images: Vec::new(),
            sub_agent: None,
            content: format!("Not a file: {}", params.file_path),
            is_error: true,
        });
    }

    if let Some(media_type) = sniff_image(&path) {
        return match crate::image_input::load_image(&path) {
            Ok(source) => {
                let size_kb = (source.data.len() as f64 / 1024.0 * 0.75).round() as u64;
                Ok(ToolOutput {
                    sub_agent: None,
                    content: format!(
                        "Read image: {} ({}, {} KB)",
                        params.file_path, media_type, size_kb
                    ),
                    is_error: false,
                    images: vec![source],
                })
            }
            Err(error) => Ok(ToolOutput {
                sub_agent: None,
                content: format!("Failed to read image {}: {error}", params.file_path),
                is_error: true,
                images: Vec::new(),
            }),
        };
    }

    let reader = std::io::BufReader::new(std::fs::File::open(&path)?);
    let start = params.offset.unwrap_or(1).max(1);
    let limit = params.limit.unwrap_or(MAX_READ_LINES).min(MAX_READ_LINES);
    let mut total_lines = 0;
    let mut selected_lines = 0;
    let mut result = String::new();

    for line in reader.lines() {
        if cancel.is_cancelled() {
            return Ok(interrupted_output());
        }

        let line = match line {
            Ok(line) => line,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Ok(ToolOutput {
                    images: Vec::new(),
                    sub_agent: None,
                    content: format!(
                        "File is not valid UTF-8 text and is not a readable image format: {}",
                        params.file_path
                    ),
                    is_error: true,
                });
            }
            Err(error) => return Err(error.into()),
        };
        total_lines += 1;
        if total_lines < start {
            continue;
        }
        if selected_lines >= limit {
            break;
        }
        let _ = writeln!(result, "{total_lines}\t{line}");
        selected_lines += 1;
    }

    if total_lines < start {
        return Ok(ToolOutput {
            images: Vec::new(),
            sub_agent: None,
            content: format!(
                "Offset {} is beyond end of file ({} lines)",
                params.offset.unwrap_or(1),
                total_lines
            ),
            is_error: true,
        });
    }

    Ok(ToolOutput {
        images: Vec::new(),
        sub_agent: None,
        content: result,
        is_error: false,
    })
}

pub fn expand_tilde(path: &str) -> std::path::PathBuf {
    if let Some(stripped) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(stripped);
        }
    }
    std::path::PathBuf::from(path)
}

/// Detect an image file from its magic bytes before any line-based reading.
fn sniff_image(path: &std::path::Path) -> Option<&'static str> {
    use std::io::Read;
    let mut buf = [0u8; 12];
    let mut file = std::fs::File::open(path).ok()?;
    let read = file.read(&mut buf).ok()?;
    crate::image_input::detect_media_type(&buf[..read])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tokio_util::sync::CancellationToken;

    fn tool() -> ReadTool {
        ReadTool::new(Arc::new(SandboxPolicy::unrestricted_for_tests()))
    }

    #[tokio::test]
    async fn read_existing_file() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(tmp, "line one").unwrap();
        writeln!(tmp, "line two").unwrap();
        writeln!(tmp, "line three").unwrap();

        let result = tool()
            .execute(
                json!({"file_path": tmp.path().to_str().unwrap()}),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        assert!(result.content.contains("line one"));
        assert!(result.content.contains("line two"));
        assert!(result.content.contains("1\t"));
    }

    #[tokio::test]
    async fn read_with_offset_and_limit() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        for i in 1..=10 {
            writeln!(tmp, "line {i}").unwrap();
        }

        let result = tool()
            .execute(
                json!({
                    "file_path": tmp.path().to_str().unwrap(),
                    "offset": 3,
                    "limit": 2
                }),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        assert!(result.content.contains("line 3"));
        assert!(result.content.contains("line 4"));
        assert!(!result.content.contains("line 5"));
    }

    #[tokio::test]
    async fn read_image_file_returns_encoded_image() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(b"\x89PNG\r\n\x1a\nfake png bytes").unwrap();

        let result = tool()
            .execute(
                json!({"file_path": tmp.path().to_str().unwrap()}),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].media_type, "image/png");
        assert_eq!(result.images[0].source_type, "base64");
        assert!(result.content.contains("Read image"));
    }

    #[tokio::test]
    async fn binary_non_image_gets_friendly_error() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(&[0x00, 0xff, 0xfe, 0x00, 0x80]).unwrap();

        let result = tool()
            .execute(
                json!({"file_path": tmp.path().to_str().unwrap()}),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("not valid UTF-8"));
        assert!(result.images.is_empty());
    }

    #[tokio::test]
    async fn read_nonexistent_file() {
        let result = tool()
            .execute(
                json!({"file_path": "/tmp/definitely_does_not_exist_12345"}),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("does not exist"));
    }

    #[tokio::test]
    async fn offset_beyond_end_returns_error_instead_of_panicking() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(tmp, "only line").unwrap();

        let result = tool()
            .execute(
                json!({"file_path": tmp.path(), "offset": 99}),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("beyond end of file"));
    }

    #[tokio::test]
    async fn explicit_limit_is_bounded() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        for line in 1..=2_100 {
            writeln!(tmp, "line {line}").unwrap();
        }

        let result = tool()
            .execute(
                json!({"file_path": tmp.path(), "limit": 10_000}),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        assert_eq!(result.content.lines().count(), MAX_READ_LINES);
        assert!(!result.content.contains("line 2001"));
    }

    #[tokio::test]
    async fn cancelled_read_stops_before_io() {
        let cancel = CancellationToken::new();
        cancel.cancel();

        let result = tool()
            .execute(json!({"file_path": "/etc/hosts"}), cancel)
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("Interrupted"));
    }

    #[test]
    fn expand_tilde_works() {
        let path = expand_tilde("~/test.txt");
        assert!(!path.to_str().unwrap().contains('~'));
        assert!(path.to_str().unwrap().contains("test.txt"));
    }

    #[test]
    fn expand_tilde_absolute_unchanged() {
        let path = expand_tilde("/tmp/test.txt");
        assert_eq!(path.to_str().unwrap(), "/tmp/test.txt");
    }
}

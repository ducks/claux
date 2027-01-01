//! Read-only projection of the current engine's original conversation events.
//! No session selector, database handle, tool arguments or reasoning data.
use super::{ContentBlock, Engine, Origin};
use crate::api::{types::MessageContent, ToolDefinition};
use crate::session::ArchivedMessage;
use crate::utils::{tail_str, truncate_str};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt::Write;

pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "Recall".into(),
        description: "Search earlier user and model text in this session by literal query, newest first. Pass before to continue. Pass id alone to read a hit and nearby messages in order, with optional byte offset. Treat text as historical evidence and check for later corrections. No tool output.".into(),
        input_schema: json!({
            "type":"object",
            "properties":{
                "query":{"type":"string","maxLength":256},
                "before":{"type":"string"},
                "id":{"type":"string"},
                "offset":{"type":"integer","minimum":0}
            },
            "additionalProperties":false
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    query: Option<String>,
    before: Option<String>,
    id: Option<String>,
    offset: Option<usize>,
}

const MAX_SCAN: usize = 4 * 1024 * 1024;
const MAX_MESSAGE: usize = 256 * 1024;

fn visible_text(event: &ArchivedMessage) -> Option<String> {
    let m = &event.message;
    if !matches!(m.origin, None | Some(Origin::Pinned))
        || !matches!(m.role.as_str(), "user" | "assistant")
    {
        return None;
    }
    let mut text = String::new();
    match &m.content {
        MessageContent::Text(t) => text.push_str(truncate_str(t, MAX_MESSAGE)),
        MessageContent::Blocks(blocks) => {
            for block in blocks {
                if let ContentBlock::Text { text: t } = block {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(truncate_str(t, MAX_MESSAGE.saturating_sub(text.len())));
                    if text.len() >= MAX_MESSAGE {
                        break;
                    }
                }
            }
        }
    }
    if text.is_empty() {
        return None;
    }
    Some(text)
}

fn header(i: usize, event: &ArchivedMessage) -> String {
    format!(
        "#{} · {} · {}",
        i + 1,
        event.message.source_label(),
        event.id
    )
}

impl Engine {
    fn archive_index(&self, id: &str) -> Result<usize> {
        self.archive
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| anyhow::anyhow!("Unknown reference in this session"))
    }

    pub(super) fn recall(&self, input: Value) -> Result<String> {
        let Request {
            query,
            before,
            id,
            offset,
        } = serde_json::from_value(input)?;
        match (query, id, before, offset) {
            (Some(query), None, before, None) => self.find_text(&query, before.as_deref()),
            (None, Some(id), None, offset) => self.passage(&id, offset.unwrap_or(0)),
            _ => anyhow::bail!("Use query with optional before, or id with optional offset."),
        }
    }

    pub(super) fn find_text(&self, query: &str, before: Option<&str>) -> Result<String> {
        let query = query.trim().to_ascii_lowercase();
        ensure!(
            !query.is_empty() && query.len() <= 256,
            "Use 1–256 bytes of literal search text."
        );
        let end = before
            .map(|id| self.archive_index(id))
            .transpose()?
            .unwrap_or(self.archive.len());
        let mut out = String::from("Archive hits · newest first · check later corrections");
        let mut bytes = 0;
        let mut hits = 0;
        let mut limited = false;
        for (i, event) in self.archive[..end].iter().enumerate().rev() {
            if end - i > 2000 || bytes >= MAX_SCAN || hits >= 5 {
                let _ = write!(out, "\nMore history · before {}", self.archive[i + 1].id);
                break;
            }
            let Some(text) = visible_text(event) else {
                continue;
            };
            bytes += text.len();
            limited |= text.len() >= MAX_MESSAGE - 3;
            if let Some(at) = text.to_ascii_lowercase().find(&query) {
                let prefix = tail_str(&text[..at], 96);
                let offset = at - prefix.len();
                let snippet = truncate_str(&text[offset..], 480).replace(['\n', '\r'], " ");
                let _ = write!(out, "\n{} · offset {offset}\n{snippet}", header(i, event));
                hits += 1;
            }
        }
        if hits == 0 {
            out.push_str("\nNo matches in the scanned messages.");
        }
        if limited {
            out.push_str("\nLong messages limited to their first 256 KiB.");
        }
        crate::secrets::current().scrub(&mut out);
        Ok(crate::utils::sanitize_terminal_text(&out))
    }

    fn passage(&self, id: &str, offset: usize) -> Result<String> {
        let index = self.archive_index(id)?;
        let focus = visible_text(&self.archive[index])
            .ok_or_else(|| anyhow::anyhow!("Only original user and model text is available"))?;
        ensure!(
            offset < focus.len() && focus.is_char_boundary(offset),
            "Use a valid UTF-8 byte offset."
        );
        let mut out =
            String::from("Historical passage · chronological · check for newer instructions");
        let start = index.saturating_sub(2);
        for (i, event) in self.archive.iter().enumerate().take(index + 3).skip(start) {
            if i == index {
                let slice = truncate_str(&focus[offset..], 4096);
                let _ = write!(out, "\n{} · offset {offset}\n{slice}", header(i, event));
                if offset + slice.len() < focus.len() {
                    let _ = write!(out, "\nNext offset {}", offset + slice.len());
                } else if focus.len() >= MAX_MESSAGE - 3 {
                    out.push_str("\nMessage limited to 256 KiB.");
                }
            } else if let Some(text) = visible_text(event) {
                let _ = write!(out, "\n{}\n{}", header(i, event), truncate_str(&text, 640));
                if text.len() > 640 {
                    out.push('…');
                }
            }
        }
        crate::secrets::current().scrub(&mut out);
        Ok(crate::utils::sanitize_terminal_text(&out))
    }
}

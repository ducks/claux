//! Guard the text channel only. The provider's structured events are the
//! sole source of executable calls, including on a correction attempt.
use crate::api::ToolDefinition;

#[cfg(test)]
mod tests;

const OPEN: &str = "<｜tool｜>";
const CLOSE: &str = "</｜tool｜>";

pub(super) const CORRECTION: &str = "Your previous response was rejected because it emitted an incomplete tool call as assistant text. Nothing from that response executed. Reissue the intended call using the structured tool interface and valid JSON arguments. Do not print tool markup or assume the call ran.";

/// Offset of the first unsent byte in this attempt's existing text buffer.
/// Hold a possible marker across arbitrary UTF-8 deltas. Once a candidate
/// starts, only the terminal event can tell us there were no real calls.
#[derive(Default)]
pub(super) struct TextStream {
    sent: usize,
    holding: bool,
}

impl TextStream {
    pub fn next<'a>(&mut self, text: &'a str, committed: bool) -> &'a str {
        if committed {
            return self.flush(text);
        }
        if self.holding {
            return "";
        }
        let rest = &text[self.sent..];
        let n = if let Some(start) = rest.find(OPEN) {
            self.holding = true;
            start
        } else {
            // Only the last OPEN.len()-1 bytes can begin a split marker.
            rest.char_indices()
                .rev()
                .take_while(|(i, _)| rest.len() - i < OPEN.len())
                .find(|(i, c)| *c == '<' && OPEN.starts_with(&rest[*i..]))
                .map_or(rest.len(), |(i, _)| i)
        };
        self.flush(&text[..self.sent + n])
    }

    pub fn flush<'a>(&mut self, text: &'a str) -> &'a str {
        let rest = &text[self.sent..];
        self.sent = text.len();
        rest
    }

    pub fn discard_pending(&self, text: &mut String) {
        text.truncate(self.sent);
    }
}

/// Match the envelope of a truncated call to an advertised tool. Never
/// decode argument values, echo them in errors, or synthesize a ToolUse.
pub(super) fn malformed(text: &str, tools: &[ToolDefinition]) -> bool {
    let Some((before, suffix)) = text.rsplit_once(OPEN) else {
        return false;
    };
    if suffix.contains(CLOSE) || quoted(before) {
        return false;
    }
    let Some((name, body)) = suffix
        .trim_start()
        .strip_prefix("<｜name｜>")
        .and_then(|s| s.split_once("</｜name｜>"))
    else {
        return false;
    };
    let Some(content) = body.trim_start().strip_prefix("<｜content｜>") else {
        return false;
    };
    tools.iter().any(|t| t.name == name.trim()) && content.trim_start().starts_with("<｜arg｜>")
}

fn quoted(before: &str) -> bool {
    let line = before.rsplit('\n').next().unwrap_or_default();
    if line.trim_start().starts_with('>')
        || line.starts_with("    ")
        || line.starts_with('\t')
        || before.trim_end().ends_with(['\'', '"', '“', '‘', '`'])
    {
        return true;
    }
    let mut fence = None;
    for line in before.lines() {
        let s = line.trim_start();
        if let Some(marker) = fence {
            if s.starts_with(marker) {
                fence = None;
            }
        } else {
            fence = ["```", "~~~"]
                .into_iter()
                .find(|marker| s.starts_with(marker));
        }
    }
    if fence.is_some() || line.matches('`').count() % 2 == 1 {
        return true;
    }
    let intro = before.trim_end().rsplit('\n').next().unwrap_or_default();
    intro.split(|c: char| !c.is_alphabetic()).any(|word| {
        [
            "example", "examples", "syntax", "markup", "literal", "quote", "quoted", "snippet",
        ]
        .iter()
        .any(|s| word.eq_ignore_ascii_case(s))
    })
}

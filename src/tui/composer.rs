//! A single draft. The caller decides when and where to submit it.
use super::{
    completion::{self, Completion, CompletionState},
    input,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Default)]
pub(super) struct Composer {
    text: String,
    cursor: usize,
    completion: CompletionState,
}

impl Composer {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn active_completion(&mut self) -> Option<Completion> {
        self.completion.active(&self.text, self.cursor)
    }
    pub fn insert(&mut self, text: &str) {
        input::insert_text(&mut self.text, &mut self.cursor, text);
    }
    pub fn take(&mut self) -> Option<String> {
        if self.text.trim().is_empty() {
            return None;
        }
        Some(std::mem::take(self).text)
    }

    /// Return false for keys the host should handle, including plain Enter.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // While the completion menu is showing it claims a few keys that
        // otherwise scroll or submit. Everything else falls through to normal
        // editing, so typing is never trapped in a "completion mode".
        if let Some(active) = self.active_completion() {
            match (key.modifiers, key.code) {
                (_, KeyCode::Up) => {
                    self.completion.move_selection(-1, active.matches.len());
                    return true;
                }
                (_, KeyCode::Down) => {
                    self.completion.move_selection(1, active.matches.len());
                    return true;
                }
                (_, KeyCode::Tab) | (_, KeyCode::Enter) => {
                    let (input, cursor) =
                        completion::apply(&self.text, self.cursor, active.selected_spec());
                    self.text = input;
                    self.cursor = cursor;
                    self.completion.reset();
                    return true;
                }
                (_, KeyCode::Esc) => {
                    self.completion.dismiss(&active.token);
                    return true;
                }
                _ => {}
            }
        }

        match (key.modifiers, key.code) {
            (_, KeyCode::Backspace) if self.cursor > 0 => {
                input::backspace(&mut self.text, &mut self.cursor);
            }
            (_, KeyCode::Delete) if self.cursor < input::char_count(&self.text) => {
                input::delete(&mut self.text, self.cursor);
            }
            (_, KeyCode::Left) if self.cursor > 0 => {
                self.cursor -= 1;
            }
            (_, KeyCode::Right) if self.cursor < input::char_count(&self.text) => {
                self.cursor += 1;
            }
            (_, KeyCode::Home) | (KeyModifiers::CONTROL, KeyCode::Char('a')) => {
                self.cursor = 0;
            }
            (_, KeyCode::End) | (KeyModifiers::CONTROL, KeyCode::Char('e')) => {
                self.cursor = input::char_count(&self.text);
            }
            (KeyModifiers::CONTROL, KeyCode::Char('u')) => {
                self.text.clear();
                self.cursor = 0;
                self.completion.reset();
            }
            (mods, KeyCode::Char(c)) if !mods.contains(KeyModifiers::CONTROL) => {
                input::insert(&mut self.text, &mut self.cursor, c);
            }
            _ => return false,
        }
        true
    }
}

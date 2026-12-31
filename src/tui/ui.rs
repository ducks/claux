//! Shared UI drawing helpers for the TUI.

use ratatui::{
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap},
    Frame,
};

use super::chat::{ChatApp, ChatMessage, Mode, ToolStatus};
use super::markdown;

/// Rendered lines for `ChatApp::messages`, cached across frames.
///
/// Rendering history means a markdown parse per message plus a word-wrap
/// pass over everything; at a few hundred messages that costs tens of
/// milliseconds, and draw_chat runs on a 50ms tick while streaming. The
/// cache avoids parsing and wrapping unchanged history: it is rebuilt only
/// when the message list changes (`rev`) or the text width changes. Viewport
/// selection still scans cached row counts.
pub struct HistoryCache {
    pub rev: u64,
    pub width: u16,
    pub lines: Vec<Line<'static>>,
    /// Rendered row count of each line at `width`, so the draw path can
    /// select just the visible window without re-wrapping history.
    pub line_rows: Vec<usize>,
    pub rows: usize,
}

/// Exact rendered row count for one line word-wrapped at `width`.
/// WordWrapper wraps logical lines independently, so per-line counts of
/// separate slices add up exactly.
fn count_line_rows(line: &Line<'static>, width: u16) -> usize {
    Paragraph::new(vec![line.clone()])
        .wrap(Wrap { trim: false })
        .line_count(width)
}

/// Keep a one-cell inset for the editor cursor and text wrapping.
pub(super) fn panel() -> Block<'static> {
    Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .padding(Padding::horizontal(1))
}

/// Draw the chat screen.
pub fn draw_chat(f: &mut Frame, app: &mut ChatApp) {
    draw_chat_at(f, app, std::time::Instant::now());
}

pub(super) fn draw_chat_at(f: &mut Frame, app: &mut ChatApp, now: std::time::Instant) {
    let input_height = if let Some(view) = &mut app.permission {
        view.wrap(f.area().width.saturating_sub(2).max(1) as usize);
        let desired = (view.rows.len() + 4).min(u16::MAX as usize) as u16;
        desired.min((f.area().height / 3 * 2).max(5))
    } else {
        let text = editor_text(app);
        let inner_width = f.area().width.saturating_sub(2).max(1) as usize;
        let cursor = if app.mode == Mode::Input {
            app.cursor
        } else {
            super::input::char_count(&text)
        };
        let rows = super::input::visual_layout(&text, cursor, inner_width)
            .lines
            .len() as u16;
        let max_height = (f.area().height / 2).max(3);
        rows.saturating_add(2).min(max_height)
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if app.update_notice.is_some() { 2 } else { 1 }),
            Constraint::Min(1),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(f.area());

    // Header
    let mut header_lines = vec![Line::from(vec![
        Span::styled(
            " claux ",
            Style::default()
                .fg(app.theme.assistant_bold)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("v{}", app.version),
            Style::default().fg(app.theme.dim),
        ),
    ])];
    if let Some(notice) = &app.update_notice {
        header_lines.push(Line::styled(
            format!(" {notice}"),
            Style::default().fg(app.theme.warning),
        ));
    }
    f.render_widget(Paragraph::new(header_lines), chunks[0]);

    // Messages area
    let msg_area = chunks[1];
    let inner_width = msg_area.width.saturating_sub(2).max(1);

    // Rebuild the history cache only when messages or width changed
    let cache_valid = app
        .history_cache
        .as_ref()
        .is_some_and(|c| c.rev == app.messages_rev && c.width == inner_width);
    if !cache_valid {
        let lines = bound_display_lines(history_lines(app));
        let line_rows: Vec<usize> = lines
            .iter()
            .map(|l| count_line_rows(l, inner_width))
            .collect();
        let rows = line_rows.iter().sum();
        app.history_cache = Some(HistoryCache {
            rev: app.messages_rev,
            width: inner_width,
            lines,
            line_rows,
            rows,
        });
    }

    // Streaming buffer (the per-frame tail, rendered fresh each draw)
    let history_empty = app.messages.is_empty();
    let mut tail_lines: Vec<Line> = Vec::new();
    if !app.stream_buffer.is_empty() {
        if !history_empty {
            tail_lines.push(Line::from(""));
        }
        tail_lines.push(Line::from(vec![
            Span::styled("● ", Style::default().fg(app.theme.success)),
            Span::styled(
                format!("{} ", app.model),
                Style::default()
                    .fg(app.theme.success)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        let rendered = markdown::render(&app.stream_buffer, Style::default().fg(app.theme.success));
        for line in rendered {
            let mut indented = vec![Span::raw("  ")];
            indented.extend(line.spans);
            tail_lines.push(Line::from(indented));
        }
        tail_lines.push(Line::from(Span::styled(
            "  ▊",
            Style::default().fg(app.theme.success),
        )));
    }
    let tail_lines = bound_display_lines(tail_lines);
    let tail_rows: Vec<usize> = tail_lines
        .iter()
        .map(|l| count_line_rows(l, inner_width))
        .collect();

    if !app.manual_scroll {
        app.scroll = 0;
    }
    let visible_height = msg_area.height;
    let manual_scroll = app.manual_scroll;
    let user_scroll = app.scroll;

    // Select only the logical lines that intersect the viewport and hand
    // the renderer a local offset. Passing everything makes the render
    // itself O(history): ratatui re-wraps every row above the scroll
    // offset each frame to find the window.
    let (render_lines, local_offset, total_rows) = viewport_lines(
        app.history_cache
            .as_ref()
            .expect("history cache just built"),
        &tail_lines,
        &tail_rows,
        visible_height,
        manual_scroll.then_some(user_scroll),
    );

    app.total_lines = total_rows;

    let messages_widget = Paragraph::new(render_lines)
        .block(Block::default().padding(Padding::horizontal(1)))
        .wrap(Wrap { trim: false })
        .scroll((local_offset, 0));
    f.render_widget(messages_widget, msg_area);

    draw_input_and_status(f, app, &chunks, now);
}

fn viewport_lines(
    cache: &HistoryCache,
    tail_lines: &[Line<'static>],
    tail_rows: &[usize],
    visible_height: u16,
    user_scroll: Option<usize>,
) -> (Vec<Line<'static>>, u16, usize) {
    let total_rows = cache.rows + tail_rows.iter().sum::<usize>();
    let max_scroll = total_rows.saturating_sub(usize::from(visible_height));
    let scroll_offset = if let Some(user_scroll) = user_scroll {
        max_scroll.saturating_sub(user_scroll.min(max_scroll))
    } else {
        max_scroll
    };

    let line_count = cache.lines.len() + tail_lines.len();
    let rows_at = |i: usize| -> usize {
        if i < cache.line_rows.len() {
            cache.line_rows[i]
        } else {
            tail_rows[i - cache.line_rows.len()]
        }
    };

    // Skip whole lines that end above the viewport
    let mut first = 0usize;
    let mut skipped: usize = 0;
    while first < line_count && skipped + rows_at(first) <= scroll_offset {
        skipped += rows_at(first);
        first += 1;
    }
    let local_offset = scroll_offset - skipped;

    // Take lines until the viewport is covered
    let mut render_lines: Vec<Line<'static>> = Vec::new();
    let mut covered: usize = 0;
    let needed = local_offset.saturating_add(usize::from(visible_height));
    let mut i = first;
    while i < line_count && covered < needed {
        let line = if i < cache.lines.len() {
            cache.lines[i].clone()
        } else {
            tail_lines[i - cache.lines.len()].clone()
        };
        covered += rows_at(i);
        render_lines.push(line);
        i += 1;
    }

    (
        render_lines,
        u16::try_from(local_offset).expect("display lines are bounded"),
        total_rows,
    )
}

/// Ratatui scrolls within a logical line using u16. Split only unusually
/// large display lines so a multi-megabyte paste cannot overflow that offset.
/// Preserve spans and all text; the model/session contents are untouched.
fn bound_display_lines(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    const MAX_BYTES: usize = 16_384;
    let mut out = Vec::new();
    for line in lines {
        if line.spans.iter().map(|s| s.content.len()).sum::<usize>() <= MAX_BYTES {
            out.push(line);
            continue;
        }
        let mut current = Line::default().style(line.style);
        let mut bytes = 0;
        for span in line.spans {
            let mut rest = span.content.as_ref();
            while !rest.is_empty() {
                let chunk = crate::utils::truncate_str(rest, MAX_BYTES - bytes);
                if chunk.is_empty() {
                    out.push(current);
                    current = Line::default().style(line.style);
                    bytes = 0;
                    continue;
                }
                current
                    .spans
                    .push(Span::styled(chunk.to_owned(), span.style));
                bytes += chunk.len();
                rest = &rest[chunk.len()..];
            }
        }
        if !current.spans.is_empty() {
            out.push(current);
        }
    }
    out
}

/// Render `app.messages` into styled lines. Called only on cache misses.
fn history_lines(app: &ChatApp) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();

    for msg in &app.messages {
        if !lines.is_empty() {
            lines.push(Line::from(""));
        }

        match msg {
            ChatMessage::Text { role, content } => match role.as_str() {
                "user" => {
                    let bubble_lines: Vec<Line> = content
                        .lines()
                        .map(|line| {
                            Line::from(Span::styled(
                                format!("  {line}"),
                                Style::default()
                                    .fg(app.theme.user_message_fg)
                                    .bg(app.theme.user_message_bg),
                            ))
                        })
                        .collect();

                    lines.push(Line::from(vec![
                        Span::styled("● ", Style::default().fg(app.theme.user)),
                        Span::styled(
                            "You",
                            Style::default()
                                .fg(app.theme.user)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    for line in bubble_lines {
                        lines.push(line);
                    }
                }
                "assistant" => {
                    lines.push(Line::from(vec![
                        Span::styled("● ", Style::default().fg(app.theme.assistant)),
                        Span::styled(
                            format!("{} ", app.model),
                            Style::default()
                                .fg(app.theme.assistant_bold)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                    let rendered = markdown::render(content, Style::default().fg(app.theme.fg));
                    for line in rendered {
                        let mut indented = vec![Span::raw("  ")];
                        indented.extend(line.spans);
                        lines.push(Line::from(indented));
                    }
                }
                "system" => {
                    lines.push(Line::from(Span::styled(
                        "● ",
                        Style::default().fg(app.theme.warning),
                    )));
                    for line in content.lines() {
                        lines.push(Line::from(Span::styled(
                            format!("  {line}"),
                            Style::default().fg(app.theme.warning),
                        )));
                    }
                }
                "error" => {
                    lines.push(Line::from(Span::styled(
                        "● ",
                        Style::default().fg(app.theme.error),
                    )));
                    for line in content.lines() {
                        lines.push(Line::from(Span::styled(
                            format!("  {line}"),
                            Style::default().fg(app.theme.error),
                        )));
                    }
                }
                _ => {
                    lines.push(Line::from(Span::styled(
                        "● ",
                        Style::default().fg(app.theme.dim),
                    )));
                    for line in content.lines() {
                        lines.push(Line::from(Span::styled(
                            format!("  {line}"),
                            Style::default().fg(app.theme.fg),
                        )));
                    }
                }
            },
            ChatMessage::Tool {
                name,
                summary,
                detail,
                status,
                output,
            } => {
                let (indicator, indicator_color) = match status {
                    ToolStatus::Queued => ("◷", app.theme.dim),
                    ToolStatus::Running => ("⟳", app.theme.warning),
                    ToolStatus::Success => ("●", app.theme.tool_success),
                    ToolStatus::Error => ("✗", app.theme.tool_error),
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{indicator} "),
                        Style::default().fg(indicator_color),
                    ),
                    Span::styled(
                        format!("{name} "),
                        Style::default()
                            .fg(app.theme.tool_name)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(summary.clone(), Style::default().fg(app.theme.tool_summary)),
                ]));
                if let Some(detail) = detail {
                    lines.push(Line::from(vec![
                        Span::styled("  └─ ", Style::default().fg(app.theme.dim)),
                        Span::styled(detail.clone(), Style::default().fg(app.theme.dim)),
                    ]));
                }
                if !output.is_empty() {
                    let preview: Vec<_> = output.lines().collect();
                    let start = if app.expand_tool_output {
                        0
                    } else {
                        preview.len().saturating_sub(3)
                    };
                    lines.push(Line::from(Span::styled(
                        if app.expand_tool_output {
                            "  output (Ctrl+O to collapse)"
                        } else {
                            "  output preview (Ctrl+O to expand when idle)"
                        },
                        Style::default().fg(app.theme.dim),
                    )));
                    for line in &preview[start..] {
                        lines.push(Line::from(Span::styled(
                            format!("  │ {line}"),
                            Style::default().fg(app.theme.fg),
                        )));
                    }
                }
            }
        }
    }

    lines
}

/// Draw the slash-command menu floating above the input box.
///
/// Rendered after the main layout so it overlays the transcript rather than
/// displacing it - the input line must not jump around while the user types.
/// Nothing is drawn when no completion is active, so this is a no-op on the
/// overwhelming majority of frames.
fn draw_completion_popup(f: &mut Frame, app: &mut ChatApp, input_area: ratatui::layout::Rect) {
    let Some(active) = app.completion.active(&app.input, app.cursor) else {
        return;
    };

    // Show the whole list when it fits. A fixed cap hid commands outright: with
    // eleven commands and a cap of eight, typing `/` never revealed the last
    // three, and the window only scrolled once the selection moved past the
    // edge - so they were invisible until the user typed enough to filter them
    // in. Bound by the space above the input instead, keeping a couple of rows
    // of conversation visible, and only scroll when the list genuinely cannot
    // fit.
    let room = (input_area.y as usize).saturating_sub(2); // leave some transcript
    let max_rows = room.saturating_sub(2).max(1); // borders
    let visible = active.matches.len().min(max_rows);
    // Keep the selection inside the window when the list is taller than the
    // space available.
    let first = active
        .selected
        .saturating_sub(visible.saturating_sub(1))
        .min(active.matches.len().saturating_sub(visible));

    let width = active
        .matches
        .iter()
        .map(|spec| spec.usage().chars().count() + spec.summary.chars().count() + 4)
        .max()
        .unwrap_or(20)
        .clamp(20, input_area.width.saturating_sub(2) as usize) as u16;
    let height = (visible as u16 + 2).min(input_area.y.max(1)); // borders

    // Sit directly on top of the input box.
    let area = ratatui::layout::Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(height),
        width: width.min(input_area.width),
        height,
    };
    if area.height < 3 || area.width < 10 {
        return; // no room to draw anything legible
    }

    let name_width = active
        .matches
        .iter()
        .map(|spec| spec.usage().chars().count())
        .max()
        .unwrap_or(0);

    let rows: Vec<Line> = active
        .matches
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(idx, spec)| {
            let selected = idx == active.selected;
            let marker = if selected { "› " } else { "  " };
            Line::from(vec![
                Span::styled(
                    format!("{marker}{:<name_width$}", spec.usage()),
                    Style::default().fg(if selected {
                        app.theme.user
                    } else {
                        app.theme.fg
                    }),
                ),
                Span::styled(
                    format!("  {}", spec.summary),
                    Style::default().fg(app.theme.dim),
                ),
            ])
        })
        .collect();

    let popup = Paragraph::new(rows).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(app.theme.dim)),
    );

    f.render_widget(Clear, area);
    f.render_widget(popup, area);
}

/// Draw the input (or permission) box and the status bar.
fn draw_input_and_status(
    f: &mut Frame,
    app: &mut ChatApp,
    chunks: &[ratatui::layout::Rect],
    now: std::time::Instant,
) {
    // Input area
    if let Some(view) = &mut app.permission {
        let area = chunks[2];
        view.page = area.height.saturating_sub(4).max(1) as usize;
        view.first = view.first.min(view.rows.len().saturating_sub(view.page));
        let end = (view.first + view.page).min(view.rows.len());
        let title = if view.rows.len() > view.page {
            format!(
                " Review {}–{} / {} · ↑↓ PgUp PgDn Home End ",
                view.first + 1,
                end,
                view.rows.len()
            )
        } else {
            " Permission required ".into()
        };
        let block = panel()
            .border_style(Style::default().fg(app.theme.warning))
            .title(title);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let rows = view.rows[view.first..end]
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let color = if i + view.first == 0 {
                    app.theme.warning
                } else if row.starts_with('+') {
                    app.theme.success
                } else if row.starts_with('-') {
                    app.theme.error
                } else {
                    app.theme.fg
                };
                Line::styled(row.as_str(), Style::default().fg(color))
            })
            .collect::<Vec<_>>();
        f.render_widget(Paragraph::new(rows), inner);
        let controls = if let Some(text) = &view.redirect {
            let safe = crate::utils::sanitize_terminal_text(text).replace('\n', " ↵ ");
            let wrapped =
                super::input::visual_layout(&format!("Redirect > {safe}"), 0, inner.width as usize);
            wrapped.lines[wrapped.lines.len().saturating_sub(2)..].to_vec()
        } else {
            vec![
                if inner.width < 43 {
                    "y yes n stop s skip r redirect"
                } else {
                    "y allow once   n stop   s skip   r redirect"
                }
                .to_string(),
                view.always.clone(),
            ]
        };
        let h = (controls.len() as u16).min(inner.height);
        let footer = ratatui::layout::Rect::new(inner.x, inner.bottom() - h, inner.width, h);
        f.render_widget(
            Paragraph::new(controls.join("\n")).style(Style::default().fg(app.theme.warning)),
            footer,
        );
        let hint = if view.redirect.is_some() {
            " Enter sends redirect · Esc returns · Ctrl+C stops"
        } else {
            " Esc stops the turn · Enter alone never approves"
        };
        f.render_widget(
            Paragraph::new(hint).style(Style::default().fg(app.theme.dim)),
            chunks[3],
        );
        return;
    } else {
        let input_text = editor_text(app);
        let inner_width = chunks[2].width.saturating_sub(2).max(1) as usize;
        let cursor = if app.mode == Mode::Input {
            app.cursor
        } else {
            super::input::char_count(&input_text)
        };
        let layout = super::input::visual_layout(&input_text, cursor, inner_width);
        let visible_rows = chunks[2].height.saturating_sub(2).max(1) as usize;
        let vertical_scroll = if app.mode == Mode::Input {
            layout.cursor_row.saturating_sub(visible_rows - 1)
        } else {
            layout.lines.len().saturating_sub(visible_rows)
        };
        let input_lines: Vec<Line> = layout
            .lines
            .iter()
            .map(|line| Line::from(line.as_str()))
            .collect();

        let input_widget = Paragraph::new(input_lines)
            .style(Style::default().fg(app.theme.fg))
            .block(
                panel()
                    .border_style(Style::default().fg(if app.mode == Mode::Input {
                        app.theme.user
                    } else if let Some(activity) = &app.activity {
                        if now.saturating_duration_since(activity.updated).as_secs() >= 10 {
                            app.theme.warning
                        } else {
                            app.theme.assistant
                        }
                    } else {
                        app.theme.dim
                    }))
                    .title(activity_title(app, now)),
            )
            .scroll((vertical_scroll as u16, 0));
        f.render_widget(input_widget, chunks[2]);

        if app.mode == Mode::Input {
            draw_completion_popup(f, app, chunks[2]);

            let cursor_y = layout.cursor_row.saturating_sub(vertical_scroll);
            f.set_cursor_position((
                chunks[2].x + layout.cursor_col as u16 + 1,
                chunks[2].y + cursor_y as u16 + 1,
            ));
        }
    }

    // Status bar
    let thinking_indicator = if app.thinking {
        let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let idx = (chrono::Local::now().timestamp_millis() / 100) as usize % spinner.len();
        format!(" {} ", spinner[idx])
    } else {
        " ".to_string()
    };

    let voice_badge = match app.voice_badge.as_deref() {
        Some(badge) => format!("[{badge}] "),
        None => String::new(),
    };
    let status = Paragraph::new(Line::from(vec![
        Span::styled(thinking_indicator, Style::default().fg(app.theme.success)),
        Span::styled(
            voice_badge,
            Style::default().fg(if app.voice_badge.as_deref() == Some("REC") {
                app.theme.tool_error
            } else {
                app.theme.assistant
            }),
        ),
        Span::styled(
            if app.save_error.is_some() {
                " UNSAVED · Ctrl+S retry · keep this chat open ".to_string()
            } else if app.task_error.is_some() || app.task_unavailable > 0 {
                format!(" Task status unavailable · F7 tasks · {} ", app.status)
            } else if app.task_items.iter().any(|task| task.attention()) {
                format!(
                    " {} task(s) need attention · F7 · {} ",
                    app.task_items
                        .iter()
                        .filter(|task| task.attention())
                        .count(),
                    app.status
                )
            } else if !app.jobs.is_empty() {
                format!(
                    " {} background job(s) running · F6 tasks · {} ",
                    app.jobs.iter().filter(|j| j.status.active()).count(),
                    app.status
                )
            } else {
                format!(" {} ", app.status)
            },
            Style::default().fg(if app.save_error.is_some() {
                app.theme.tool_error
            } else {
                app.theme.dim
            }),
        ),
    ]));
    f.render_widget(status, chunks[3]);
    if app.show_jobs && app.mode != Mode::Permission {
        draw_jobs(f, app);
    }
    if app.show_tasks && app.mode != Mode::Permission {
        draw_tasks(f, app);
    }
}

fn draw_tasks(f: &mut Frame, app: &ChatApp) {
    let area = f.area();
    f.render_widget(Clear, area);
    let visible = app.visible_tasks();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length((visible.len().min(8) as u16).max(1)),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .split(area);
    let title = if app.show_all_tasks {
        "All tasks"
    } else {
        "Needs your attention"
    };
    f.render_widget(
        Paragraph::new(format!(
            " {title}\n ↑/↓ select · Enter open · a all/attention · r refresh · Esc/F7 close"
        )),
        rows[0],
    );
    let start = app.selected_task_index.saturating_sub(7);
    let lines: Vec<Line> = visible
        .iter()
        .enumerate()
        .skip(start)
        .take(8)
        .map(|(index, task)| {
            let id: String = task.id.chars().take(8).collect();
            let model = crate::utils::sanitize_terminal_text(&task.model);
            Line::from(Span::styled(
                format!(
                    "{} {}  {}  {}",
                    if index == app.selected_task_index {
                        ">"
                    } else {
                        " "
                    },
                    id,
                    task.label(),
                    model
                ),
                Style::default().fg(if index == app.selected_task_index {
                    app.theme.warning
                } else {
                    app.theme.fg
                }),
            ))
        })
        .collect();
    let empty = if app.show_all_tasks {
        " No tasks yet. Use /task start <instructions>."
    } else {
        " Nothing needs your attention. Press a to see all tasks."
    };
    f.render_widget(
        Paragraph::new(if lines.is_empty() {
            vec![Line::from(empty)]
        } else {
            lines
        }),
        rows[1],
    );
    if let Some(task) = visible.get(app.selected_task_index) {
        let summary = if task.summary.is_empty() {
            match task.stage.as_str() {
                "interrupted" => "Inspect the task and its checkpoint before recovery.",
                "failed" => "Inspect the task's activity and result for details.",
                "working" => "The worker is running.",
                _ => "No report yet.",
            }
        } else {
            &task.summary
        };
        let question = task
            .question
            .as_ref()
            .map(|question| format!("\n\nQuestion: {question}"))
            .unwrap_or_default();
        let detail = crate::utils::sanitize_terminal_text(&format!("{}\n\n{}{}\n\n{} queued follow-up(s)\n\nEnter opens this task and selects it for /task send.", task.label(), summary, question, task.queued));
        f.render_widget(
            Paragraph::new(detail).wrap(Wrap { trim: false }).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" {} ", task.id)),
            ),
            rows[2],
        );
    }
    let notice = if let Some(error) = &app.task_error {
        format!(" Could not refresh tasks: {error}")
    } else if app.task_unavailable > 0 {
        format!(
            " {} task record(s) could not be read.",
            app.task_unavailable
        )
    } else {
        " Tasks keep running when this panel or session closes.".to_string()
    };
    f.render_widget(Paragraph::new(notice).wrap(Wrap { trim: false }), rows[3]);
}

fn draw_jobs(f: &mut Frame, app: &ChatApp) {
    let area = f.area();
    f.render_widget(Clear, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length((app.jobs.len().min(8) as u16).max(1)),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);
    f.render_widget(Paragraph::new(" Background jobs (session-owned; stop on close)\n ↑/↓ select · PgUp/PgDn output · x cancel · Esc/F6 close"), rows[0]);
    let start = app.selected_job.saturating_sub(7);
    let list: Vec<Line> = app
        .jobs
        .iter()
        .enumerate()
        .skip(start)
        .take(8)
        .map(|(i, job)| {
            Line::from(Span::styled(
                format!(
                    "{} {} | {} | {}s | {}",
                    if i == app.selected_job { ">" } else { " " },
                    job.id,
                    job.status.label(),
                    job.elapsed.as_secs(),
                    job.command.replace('\n', " ")
                ),
                Style::default().fg(if i == app.selected_job {
                    app.theme.warning
                } else {
                    app.theme.fg
                }),
            ))
        })
        .collect();
    f.render_widget(
        Paragraph::new(if list.is_empty() {
            vec![Line::from(
                " No jobs yet. Ask Claux to run a command in the background.",
            )]
        } else {
            list
        }),
        rows[1],
    );
    if let Some(job) = app.jobs.get(app.selected_job) {
        let text = if job.output.is_empty() {
            "No output yet."
        } else {
            &job.output
        };
        let output = Paragraph::new(text).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" {} output (bounded) ", job.id)),
        );
        let total = output.line_count(rows[2].width.saturating_sub(2).max(1)) as u16;
        let scroll = total
            .saturating_sub(rows[2].height.saturating_sub(2))
            .saturating_sub(app.job_scroll);
        f.render_widget(output.scroll((scroll, 0)), rows[2]);
    }
    f.render_widget(
        Paragraph::new(" Closing this panel keeps jobs running. Closing the session cancels them."),
        rows[3],
    );
}

fn activity_title(app: &ChatApp, now: std::time::Instant) -> String {
    let Some(activity) = &app.activity else {
        return " > ".to_string();
    };
    let elapsed = now.saturating_duration_since(activity.started);
    let quiet = now.saturating_duration_since(activity.updated).as_secs();
    let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let frame = (elapsed.as_millis() / 100) as usize % spinner.len();
    let silence = if quiet >= 10 {
        format!(" · no updates for {quiet}s")
    } else {
        String::new()
    };
    format!(
        " {} {} · {}s{} ",
        spinner[frame],
        activity.label,
        elapsed.as_secs(),
        silence
    )
}

fn editor_text(app: &ChatApp) -> String {
    if app.mode == Mode::Streaming {
        let steer = app.steer_buf.lock().expect("steer buffer poisoned");
        if steer.is_empty() {
            "... (type to steer, Enter to queue, Ctrl+C to interrupt)".to_string()
        } else {
            steer.clone()
        }
    } else {
        app.input.clone()
    }
}

#[cfg(test)]
mod perf_probe {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn activity_shows_elapsed_and_quiet_time_without_claiming_progress() {
        let mut app = ChatApp::new("test-model", Theme::dark());
        app.set_activity("Running Bash");
        let start = app.activity.as_ref().unwrap().started;
        let title = activity_title(&app, start + std::time::Duration::from_secs(45));
        assert!(title.contains("Running Bash · 45s · no updates for 45s"));
        assert_ne!(
            activity_title(&app, start),
            activity_title(&app, start + std::time::Duration::from_millis(100))
        );

        app.activity.as_mut().unwrap().updated = start + std::time::Duration::from_secs(44);
        let title = activity_title(&app, start + std::time::Duration::from_secs(45));
        assert!(title.contains("Running Bash · 45s"));
        assert!(!title.contains("no updates"));
        app.activity = None;
        assert_eq!(activity_title(&app, start), " > ");
    }

    #[test]
    fn queued_tools_are_distinct_from_running_tools() {
        let mut app = ChatApp::new("test-model", Theme::dark());
        app.add_tool("Bash", "sleep 30", ToolStatus::Queued);
        let queued = history_lines(&app);
        assert_eq!(queued[0].spans[0].content, "◷ ");
        app.set_tool_status_at(0, ToolStatus::Running);
        let running = history_lines(&app);
        assert_eq!(running[0].spans[0].content, "⟳ ");
    }

    #[test]
    fn update_notice_keeps_chat_and_save_warning_visible() {
        let mut app = ChatApp::new("test-model", Theme::dark());
        app.update_notice = Some("Update available: v20991209.0.0 · run claux update".into());
        app.save_error = Some("disk full".into());
        app.add_message("user", "my conversation");
        let buffer = tuishot::render_to_buffer(100, 30, |f| draw_chat(f, &mut app));
        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("run claux update"));
        assert!(text.contains("UNSAVED"));
        assert!(text.contains("my conversation"));
        assert_eq!(app.messages.len(), 1);
    }

    fn large_history_app() -> ChatApp {
        let mut app = ChatApp::new("test-model", Theme::dark());
        for i in 0..150 {
            app.add_message(
                "user",
                &format!(
                    "question {i} about the codebase, with some length to it so wrapping happens"
                ),
            );
            app.add_message(
                "assistant",
                &format!("Here is a **detailed** answer {i} with `inline code`, a list:\n- point one about the design\n- point two with more words that will wrap on narrow terminals\n\nAnd a table:\n| a | b |\n|---|---|\n| {i} | value |\n\nPlus a trailing paragraph that is long enough to wrap at eighty columns for sure, repeating itself to add width and weight to the rendering cost."),
            );
            app.add_tool("Bash", "cargo test", ToolStatus::Success);
        }
        app.stream_buffer = "streaming tail ".repeat(20);
        app.mode = Mode::Streaming;
        app
    }

    #[test]
    fn clear_display_removes_history_and_resumes_following_new_messages() {
        let mut app = ChatApp::new("test-model", Theme::dark());
        app.add_message("user", "old question");
        app.add_message("assistant", "old answer");
        app.add_tool("Bash", "old tool", ToolStatus::Success);
        app.stream_buffer = "old streaming tail".into();
        app.manual_scroll = true;
        app.scroll = 20;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw_chat(f, &mut app)).unwrap();
        assert!(app.history_cache.is_some());

        app.clear_display();
        assert!(app.messages.is_empty());
        assert!(app.history_cache.is_none());
        assert!(app.stream_buffer.is_empty());
        assert_eq!(app.total_lines, 0);
        assert_eq!(app.scroll, 0);
        assert!(!app.manual_scroll);
        terminal.draw(|f| draw_chat(f, &mut app)).unwrap();
        let screen = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>| {
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(!screen(&terminal).contains("old "));

        app.add_message("user", "new question");
        app.add_message("assistant", "new answer");
        terminal.draw(|f| draw_chat(f, &mut app)).unwrap();
        let rendered = screen(&terminal);
        assert!(rendered.contains("new question"));
        assert!(rendered.contains("new answer"));
        assert!(!rendered.contains("old "));

        app.clear_display();
        app.clear_display();
        terminal.draw(|f| draw_chat(f, &mut app)).unwrap();
        assert!(!screen(&terminal).contains("new question"));
    }

    #[test]
    fn history_cache_survives_streaming_and_scrolling_but_invalidates_on_changes() {
        let mut app = large_history_app();
        let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));

        // A sentinel detects rebuilding even if the allocator reuses addresses.
        app.history_cache.as_mut().unwrap().lines[0] = Line::from("cached sentinel");
        app.stream_buffer.push_str("more streamed text");
        app.manual_scroll = true;
        app.scroll = 20;
        let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));
        assert_eq!(
            app.history_cache.as_ref().unwrap().lines[0],
            Line::from("cached sentinel")
        );

        app.add_message("user", "a new message invalidates history");
        let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));
        let cache = app.history_cache.as_ref().unwrap();
        assert_eq!(cache.rev, app.messages_rev);
        assert_eq!(cache.lines, history_lines(&app));
        assert_eq!(cache.width, 118);
        let wide_rows = cache.rows;

        app.history_cache.as_mut().unwrap().lines[0] = Line::from("cached sentinel");
        let _ = tuishot::render_to_buffer(40, 40, |f| draw_chat(f, &mut app));
        let cache = app.history_cache.as_ref().unwrap();
        assert_eq!(cache.width, 38);
        assert_eq!(cache.lines, history_lines(&app));
        assert!(cache.rows > wide_rows);
        assert_eq!(
            cache.line_rows,
            cache
                .lines
                .iter()
                .map(|line| count_line_rows(line, 38))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn viewport_slice_matches_full_history_rendering() {
        use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};

        let app = large_history_app();
        for width in [18, 38, 118] {
            let lines = history_lines(&app);
            let line_rows: Vec<_> = lines
                .iter()
                .map(|line| count_line_rows(line, width))
                .collect();
            let cache = HistoryCache {
                rev: app.messages_rev,
                width,
                rows: line_rows.iter().sum(),
                lines,
                line_rows,
            };
            for tail in [
                Vec::new(),
                vec![
                    Line::from(""),
                    Line::from(
                        "streaming tail with words that wrap across several rows ".repeat(5),
                    ),
                    Line::from("  ▊"),
                ],
            ] {
                let tail_rows: Vec<_> = tail
                    .iter()
                    .map(|line| count_line_rows(line, width))
                    .collect();
                let all_lines: Vec<_> = cache.lines.iter().chain(&tail).cloned().collect();
                let total = Paragraph::new(all_lines.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(width);
                for height in [1, 7, 35] {
                    let max_scroll = total.saturating_sub(usize::from(height));
                    for scroll in [
                        None,
                        Some(0),
                        Some(1),
                        Some(8),
                        Some(max_scroll / 2),
                        Some(max_scroll),
                        Some(usize::MAX),
                    ] {
                        let (selected, local_offset, rows) =
                            viewport_lines(&cache, &tail, &tail_rows, height, scroll);
                        assert_eq!(rows, total);
                        // Every selected logical line intersects the viewport.
                        assert!(!selected.is_empty());
                        assert!(selected.len() <= usize::from(height));
                        let selected_rows: Vec<_> = selected
                            .iter()
                            .map(|line| count_line_rows(line, width))
                            .collect();
                        assert!(usize::from(local_offset) < selected_rows[0]);
                        assert!(
                            selected_rows[..selected_rows.len() - 1]
                                .iter()
                                .sum::<usize>()
                                < usize::from(local_offset) + usize::from(height)
                        );

                        let area = Rect::new(0, 0, width, height);
                        let mut actual = Buffer::empty(area);
                        Paragraph::new(selected)
                            .wrap(Wrap { trim: false })
                            .scroll((local_offset, 0))
                            .render(area, &mut actual);
                        let mut expected = Buffer::empty(area);
                        let offset = max_scroll.saturating_sub(scroll.unwrap_or(0));
                        Paragraph::new(all_lines.clone())
                            .wrap(Wrap { trim: false })
                            .scroll((u16::try_from(offset).unwrap(), 0))
                            .render(area, &mut expected);
                        assert_eq!(
                            actual, expected,
                            "width={width} height={height} scroll={scroll:?}"
                        );
                    }
                }
            }
        }
    }

    // Run manually with: cargo test time_draw_with_large_history -- --ignored --nocapture
    #[test]
    #[ignore = "manual wall-clock benchmark; correctness is covered by deterministic tests"]
    fn time_draw_with_large_history() {
        let mut app = large_history_app();

        // warm up
        let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));

        let n = 20;
        let start = std::time::Instant::now();
        for _ in 0..n {
            let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));
        }
        let per_draw = start.elapsed() / n;
        println!("per-draw: {per_draw:?} for {} messages", app.messages.len());
    }
    #[test]
    fn viewport_handles_more_than_u16_rows() {
        let lines = (0..70_000)
            .map(|i| Line::from(format!("row {i}")))
            .collect::<Vec<_>>();
        let cache = HistoryCache {
            rev: 0,
            width: 80,
            line_rows: vec![1; lines.len()],
            rows: lines.len(),
            lines,
        };
        let (bottom, offset, rows) = viewport_lines(&cache, &[], &[], 5, None);
        assert_eq!(rows, 70_000);
        assert_eq!(offset, 0);
        assert_eq!(bottom[4].to_string(), "row 69999");
        let (top, _, _) = viewport_lines(&cache, &[], &[], 5, Some(usize::MAX));
        assert_eq!(top[0].to_string(), "row 0");
    }

    #[test]
    fn oversized_unicode_display_lines_preserve_text_and_bound_offsets() {
        let text = "界 abc ".repeat(30_000);
        let lines = bound_display_lines(vec![Line::from(Span::styled(
            text.clone(),
            Style::default().fg(ratatui::style::Color::Red),
        ))]);
        assert_eq!(
            lines.iter().map(ToString::to_string).collect::<String>(),
            text
        );
        assert!(lines
            .iter()
            .all(|line| count_line_rows(line, 1) <= u16::MAX as usize));
        assert!(lines
            .iter()
            .flat_map(|line| &line.spans)
            .all(|span| span.style.fg == Some(ratatui::style::Color::Red)));
    }
    #[test]
    #[ignore = "offline scale measurement; run explicitly with --nocapture"]
    fn large_context_render_measurement() {
        let text = "service api depends on dns and tls; preserve the later operator correction.\n"
            .repeat(64);
        let unit_tokens = crate::compact::count_tokens(&text);
        for target in [128_000_usize, 1_000_000, 4_000_000] {
            let mut app = ChatApp::new("fixture", Theme::dark());
            for _ in 0..target.div_ceil(unit_tokens) {
                app.add_message("user", &text);
            }
            let started = std::time::Instant::now();
            let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));
            let first_ms = started.elapsed().as_millis();
            let started = std::time::Instant::now();
            for _ in 0..10 {
                let _ = tuishot::render_to_buffer(120, 40, |f| draw_chat(f, &mut app));
            }
            println!(
                "target_tokens={target} rows={} first_draw_ms={first_ms} cached_draw_us={}",
                app.total_lines,
                started.elapsed().as_micros() / 10
            );
        }
    }
}

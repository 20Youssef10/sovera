// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Pure rendering of [`AppState`].
//!
//! `render_state` performs no I/O and allocates only short-lived widget text,
//! so ratatui's buffer diffing stays cheap. Dialogs are drawn as overlays after
//! the normal layout; the picker uses a deliberately minimal single-list
//! layout.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Row, Table};
use ratatui::Frame;
use sovera_vfs::EntryKind;

use crate::state::{AppState, DialogKind, Mode, TransferRowState};

/// Draws `state` into `frame`.
///
/// This is the same function used by [`crate::TuiApp::render`]; tests can call
/// it directly with a `TestBackend` to snapshot individual screens.
pub fn render_state(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    if state.is_picker() {
        render_picker(frame, area, state);
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    let (Some(header), Some(main), Some(footer)) = (chunks.first(), chunks.get(1), chunks.get(2))
    else {
        return;
    };

    render_header(frame, *header, state);
    if state.is_dual_pane() {
        let columns = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(*main);
        if let (Some(left), Some(right)) = (columns.first(), columns.get(1)) {
            render_pane(frame, *left, state, 0, state.active_pane == 0);
            render_pane(frame, *right, state, 1, state.active_pane == 1);
        }
    } else {
        render_pane(frame, *main, state, state.active_pane, true);
    }
    render_footer(frame, *footer, state);

    if let Some(dialog) = state.dialog() {
        render_dialog(frame, area, state, dialog);
    } else if state.mode == Mode::Input || state.mode == Mode::Command {
        render_input_bar(frame, area, state);
    }
}

/// Draws the one-line header with mode, directory and keymap name.
fn render_header(frame: &mut Frame, area: Rect, state: &AppState) {
    let line = Line::from(vec![
        Span::styled(
            " SOVERA ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("  {}  ", state.current_dir())),
        Span::styled(
            format!(" {:?} ", state.mode()),
            Style::default().fg(Color::Yellow),
        ),
        Span::raw(format!("  keymap:{}", state.keymap_name)),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

/// Draws the footer status line.
fn render_footer(frame: &mut Frame, area: Rect, state: &AppState) {
    let line = Line::from(vec![
        Span::styled(" > ", Style::default().fg(Color::Cyan)),
        Span::raw(state.status()),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

/// The `[start, end)` window of a stateless list that keeps `selected`
/// visible: rendering always begins at item 0, so a long list must be
/// sliced around the cursor instead — otherwise moving past one screenful
/// (or `G` in a large directory) navigates blind, with the selected row
/// simply not drawn. The last page is kept full rather than short.
fn list_window(selected: usize, len: usize, height: u16) -> (usize, usize) {
    if len == 0 || height == 0 {
        return (0, 0);
    }
    let page = usize::try_from(height).unwrap_or(len).max(1);
    let mut start = selected.saturating_add(1).saturating_sub(page);
    let max_start = len.saturating_sub(page);
    if start > max_start {
        start = max_start;
    }
    (start, (start + page).min(len))
}

/// Draws one pane: a bordered tab bar followed by the entry list.
fn render_pane(frame: &mut Frame, area: Rect, state: &AppState, index: usize, active: bool) {
    let Some(pane) = state.pane(index) else {
        return;
    };
    let border_style = if active {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(
            " {} │ {} ",
            if active { "●" } else { "○" },
            pane.root
        ))
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(inner);
    let (Some(tab_area), Some(list_area)) = (rows.first(), rows.get(1)) else {
        return;
    };

    let mut spans = Vec::new();
    for (tab_index, tab) in pane.tabs.iter().enumerate() {
        if tab_index > 0 {
            spans.push(Span::raw(" │ "));
        }
        let style = if tab_index == pane.active_tab {
            Style::default().fg(Color::Black).bg(Color::Cyan)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(
            format!(" {} {} ", tab_index + 1, tab.title),
            style,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), *tab_area);

    if pane.entries.is_empty() {
        frame.render_widget(Paragraph::new(" (empty)"), *list_area);
        return;
    }
    let (start, end) = list_window(pane.selected, pane.entries.len(), list_area.height);
    let items: Vec<ListItem> = pane.entries[start..end]
        .iter()
        .enumerate()
        .map(|(offset, entry)| {
            let entry_index = start + offset;
            let mark = if pane.is_marked(entry) { "*" } else { " " };
            let cursor = if entry_index == pane.selected {
                ">"
            } else {
                " "
            };
            let glyph = match entry.kind {
                EntryKind::Dir => "/",
                EntryKind::Symlink { .. } => "@",
                EntryKind::File => " ",
                EntryKind::Other => "#",
            };
            let style = if entry_index == pane.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![Span::styled(
                format!("{cursor}{mark}{glyph} {}", entry.name),
                style,
            )]))
        })
        .collect();
    frame.render_widget(List::new(items), *list_area);
}

/// Draws the minimal file-picker profile: one list and one hint line.
fn render_picker(frame: &mut Frame, area: Rect, state: &AppState) {
    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    let (Some(list_area), Some(hint_area)) = (rows.first(), rows.get(1)) else {
        return;
    };
    let pane = state.active_pane();
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Select · {} ", pane.root));
    frame.render_widget(&block, *list_area);
    let inner = block.inner(*list_area);
    let (start, end) = list_window(pane.selected, pane.entries.len(), inner.height);
    let items: Vec<ListItem> = pane.entries[start..end]
        .iter()
        .enumerate()
        .map(|(offset, entry)| {
            let index = start + offset;
            let cursor = if index == pane.selected { ">" } else { " " };
            // Marks are selection state the picker returns on Enter, so
            // they must be visible here too (identity-based, see state.rs).
            let mark = if pane.is_marked(entry) { "*" } else { " " };
            let glyph = if entry.kind == EntryKind::Dir {
                "/"
            } else {
                " "
            };
            let style = if index == pane.selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![Span::styled(
                format!("{cursor}{mark}{glyph} {}", entry.name),
                style,
            )]))
        })
        .collect();
    frame.render_widget(List::new(items), inner);
    frame.render_widget(
        Paragraph::new(" Enter: select · Esc: cancel · arrows: move "),
        *hint_area,
    );
}

/// Draws a modal overlay for the active dialog.
fn render_dialog(frame: &mut Frame, area: Rect, state: &AppState, dialog: &DialogKind) {
    frame.render_widget(Clear, area);
    let width = area.width.saturating_sub(8).min(88);
    let height = area.height.saturating_sub(6).min(24);
    let box_area = centered(area, width, height);
    match dialog {
        DialogKind::Rename => render_rename_dialog(frame, box_area, state),
        DialogKind::Transfer => render_transfer_dialog(frame, box_area, state),
        DialogKind::Palette => render_palette_dialog(frame, box_area, state),
        DialogKind::Help => render_help_dialog(frame, box_area, state),
        DialogKind::Confirm => render_confirm_dialog(frame, box_area, state),
        DialogKind::Extensions => render_extensions_dialog(frame, box_area, state),
    }
}

/// Draws the live old → new rename table.
fn render_rename_dialog(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Batch rename ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let (Some(table_area), Some(hint_area)) = (rows.first(), rows.get(1)) else {
        return;
    };
    let (start, end) = list_window(
        state.rename.focus,
        state.rename.rows.len(),
        table_area.height.saturating_sub(1),
    );
    let rows: Vec<Row> = state.rename.rows[start..end]
        .iter()
        .enumerate()
        .map(|(offset, row)| {
            let index = start + offset;
            let flag = if row.conflict {
                "conflict"
            } else if row.new_name == row.old_name {
                "unchanged"
            } else {
                "renamed"
            };
            let style = if index == state.rename.focus {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            Row::new(vec![
                row.old_name.clone(),
                row.new_name.clone(),
                flag.to_owned(),
            ])
            .style(style)
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Percentage(38),
            Constraint::Percentage(38),
            Constraint::Percentage(24),
        ],
    )
    .header(
        Row::new(vec!["Old", "New", "State"]).style(Style::default().add_modifier(Modifier::BOLD)),
    );
    frame.render_widget(table, *table_area);
    let hint = state.rename.error.clone().unwrap_or_else(|| {
        " arrows: select row · type: edit · Enter: apply · Esc: cancel ".to_owned()
    });
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            hint,
            if state.rename.error.is_some() {
                Style::default().fg(Color::Red)
            } else {
                Style::default().fg(Color::DarkGray)
            },
        )])),
        *hint_area,
    );
}

/// Draws per-file transfer rows and the latest `TransferManager` progress.
fn render_transfer_dialog(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Transfer manager ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);
    let (Some(progress_area), Some(table_area), Some(hint_area)) =
        (rows.first(), rows.get(1), rows.get(2))
    else {
        return;
    };
    let progress = match state.transfer.progress {
        Some(progress) => format!(
            " {}/{} bytes · {}/{} files ",
            progress.bytes, progress.total, progress.files_done, progress.files_total
        ),
        None => " queued ".to_owned(),
    };
    frame.render_widget(Paragraph::new(progress), *progress_area);
    let (start, end) = list_window(
        state.transfer.focus,
        state.transfer.rows.len(),
        table_area.height.saturating_sub(1),
    );
    let rows: Vec<Row> = state.transfer.rows[start..end]
        .iter()
        .enumerate()
        .map(|(offset, row)| {
            let index = start + offset;
            let status = match &row.state {
                TransferRowState::Pending => "pending".to_owned(),
                TransferRowState::Done => "done".to_owned(),
                TransferRowState::Failed(message) => format!("failed: {message}"),
            };
            let style = if index == state.transfer.focus {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            Row::new(vec![row.src.to_string(), row.dst.to_string(), status]).style(style)
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Percentage(40),
            Constraint::Percentage(40),
            Constraint::Percentage(20),
        ],
    )
    .header(
        Row::new(vec!["Source", "Destination", "State"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    );
    frame.render_widget(table, *table_area);
    let hint = state
        .transfer
        .error
        .clone()
        .unwrap_or_else(|| " Enter: run · c: cancel · Esc: close ".to_owned());
    frame.render_widget(Paragraph::new(hint), *hint_area);
}

/// Draws the fuzzy command palette and its ranked results.
fn render_palette_dialog(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default().borders(Borders::ALL).title(" Palette ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(inner);
    let (Some(query_area), Some(list_area)) = (rows.first(), rows.get(1)) else {
        return;
    };
    frame.render_widget(
        Paragraph::new(format!(" > {}█", state.palette.query)),
        *query_area,
    );
    let (start, end) = list_window(
        state.palette.selected,
        state.palette.results.len(),
        list_area.height,
    );
    let items: Vec<ListItem> = state.palette.results[start..end]
        .iter()
        .enumerate()
        .filter_map(|(offset, (index, score))| {
            let rank = start + offset;
            state.palette.items.get(*index).map(|label| {
                let style = if rank == state.palette.selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(vec![Span::styled(
                    format!(" {score:>4}  {label}"),
                    style,
                )]))
            })
        })
        .collect();
    frame.render_widget(List::new(items), *list_area);
}

/// Draws a static key reference.
///
/// The bindings listed are the vi preset's; the title names the active
/// preset so users of the other presets are not taught keys that do
/// nothing in their layout. Every preset binds `q` to quit.
fn render_help_dialog(frame: &mut Frame, area: Rect, state: &AppState) {
    let text = concat!(
        " h/j/k/l  move      Enter/l  enter dir    H/L    history\n",
        " gg/G     top/bottom  t/w      tabs         1..9   switch tab\n",
        " space    mark       v        visual        d/y/p cut/yank/paste\n",
        " r/a      rename/new Del/x    trash/delete  .      hidden\n",
        " ;//      find/filter n/N     next/prev      :      command\n",
        " z        frecency   ?        help          F8     dual pane\n",
        " :extensions        Esc      cancel     u      undo\n",
        " q        quit\n",
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Help ({} keys shown) ", state.keymap_name));
    frame.render_widget(Paragraph::new(text).block(block), area);
}

/// Draws the permanent-delete confirmation.
fn render_confirm_dialog(frame: &mut Frame, area: Rect, state: &AppState) {
    let text = format!(
        "\n {}\n\n {} path(s)\n\n y/Enter: confirm · n/Esc: cancel ",
        state.confirm.prompt,
        state.confirm.paths.len()
    );
    let block = Block::default().borders(Borders::ALL).title(" Confirm ");
    frame.render_widget(Paragraph::new(text).block(block), area);
}

/// Draws the installed-extension list: `[x]`/`[ ]` enabled markers, a
/// `[regrant]` suffix when fresh grants are missing, and one key hint line.
/// Rendering is pure; the rows come from the [`AppState::extensions`] snapshot.
fn render_extensions_dialog(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default().borders(Borders::ALL).title(" Extensions ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let (Some(list_area), Some(hint_area)) = (rows.first(), rows.get(1)) else {
        return;
    };
    if state.extensions.is_empty() {
        frame.render_widget(Paragraph::new(" (no extensions installed)"), *list_area);
    } else {
        let (start, end) = list_window(
            state.extensions_selected,
            state.extensions.len(),
            list_area.height,
        );
        let items: Vec<ListItem> = state.extensions[start..end]
            .iter()
            .enumerate()
            .map(|(offset, extension)| {
                let index = start + offset;
                let cursor = if index == state.extensions_selected {
                    ">"
                } else {
                    " "
                };
                let mark = if extension.enabled { "[x]" } else { "[ ]" };
                let regrant = if extension.needs_regrant {
                    " [regrant]"
                } else {
                    ""
                };
                let style = if index == state.extensions_selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(vec![Span::styled(
                    format!(
                        "{cursor}{mark} {} {} {} {regrant}",
                        extension.name,
                        extension.version,
                        tier_label(extension.tier)
                    ),
                    style,
                )]))
            })
            .collect();
        frame.render_widget(List::new(items), *list_area);
    }
    frame.render_widget(
        Paragraph::new(" arrows/jk: move · space: enable/disable · x: remove · Esc: close "),
        *hint_area,
    );
}

/// Stable lowercase label for an extension tier, matching the manifest
/// spelling.
fn tier_label(tier: sovera_ext::ExtensionTier) -> &'static str {
    match tier {
        sovera_ext::ExtensionTier::Wasm => "wasm",
        sovera_ext::ExtensionTier::Script => "script",
        sovera_ext::ExtensionTier::Native => "native",
        sovera_ext::ExtensionTier::Js => "js",
    }
}

/// Draws the one-line Input or Command editor over the footer.
fn render_input_bar(frame: &mut Frame, area: Rect, state: &AppState) {
    let rect = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };
    frame.render_widget(Clear, rect);
    let mut spans = vec![Span::styled(
        " > ",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )];
    // Show the tail of the text (where typing happens) plus a block caret:
    // truncating at the right edge would push the insertion point off
    // screen as soon as the line outgrows the bar.
    let raw = if state.mode == Mode::Command {
        state.command.as_str()
    } else {
        state.input.as_str()
    };
    let available = (area.width as usize).saturating_sub(4).max(1);
    let chars: Vec<char> = raw.chars().collect();
    let skip = chars.len().saturating_sub(available);
    let tail: String = chars[skip..].iter().collect();
    spans.push(Span::raw(tail));
    spans.push(Span::styled("█", Style::default().fg(Color::Cyan)));
    frame.render_widget(Paragraph::new(Line::from(spans)), rect);
}

/// Returns `width` × `height` centred inside `area`, clamped to its bounds.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

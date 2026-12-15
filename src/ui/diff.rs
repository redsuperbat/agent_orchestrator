//! The full-window diff review.

use super::{DIM, SELECTED, popup, row, shorten, title_width};
use crate::{
    app::{DiffView, Load, Notice},
    diff::{Comment, File, Kind, Source},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

pub fn draw(
    f: &mut Frame,
    area: Rect,
    view: &mut DiffView,
    comments: &[Comment],
    notice: Option<&Notice>,
) {
    let [top, body, bottom] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_header(f, top, view);
    let [files, lines] = Layout::horizontal([
        Constraint::Length((area.width / 4).clamp(10, 44)),
        Constraint::Min(0),
    ])
    .spacing(1)
    .areas(body);
    view.height = lines.height as usize;
    match &view.load {
        Load::Loading => f.render_widget("Loading…".fg(DIM), row(body, 0)),
        Load::Failed(e) => f.render_widget(e.as_str().red(), row(body, 0)),
        Load::Ready(all) if all.is_empty() => f.render_widget("No changes".fg(DIM), row(body, 0)),
        Load::Ready(all) => {
            draw_files(f, files, all, view, comments);
            draw_lines(f, lines, view, comments);
        }
    }
    let footer: Line = match notice {
        Some(n) if n.error => n.text.as_str().red().into(),
        _ => {
            let mut text =
                "j/k line · J/K file · v select · c comment · x remove · r reload · q back".into();
            if !comments.is_empty() {
                text = format!("S send {} comments · {text}", comments.len());
            }
            text.fg(DIM).into()
        }
    };
    f.render_widget(footer, bottom);
    if let Some(input) = &view.comment {
        let inner = popup(f, area, " Comment ", 80, 6);
        let [text, hint] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        f.render_widget(input, text);
        f.render_widget("enter add · alt+enter new line · esc cancel".fg(DIM), hint);
    }
}

fn draw_header(f: &mut Frame, area: Rect, view: &DiffView) {
    let turn = match view.source {
        Source::Turn(i) => format!("2 Turn {}/{} [ ]", i + 1, view.turns.len()),
        _ => "2 Turn".into(),
    };
    let tabs = [
        ("1 Uncommitted".into(), view.source == Source::Uncommitted),
        (turn, matches!(view.source, Source::Turn(_))),
        ("3 Branch".to_string(), view.source == Source::Branch),
    ];
    let mut spans: Vec<Span> = Vec::new();
    for (label, active) in tabs {
        spans.push(if active {
            label.blue().bold()
        } else {
            label.fg(DIM)
        });
        spans.push("   ".into());
    }
    spans.push(view.thread.title.as_str().bold());
    f.render_widget(Line::from(spans), row(area, 0));
    let note = match view.source {
        Source::Turn(i) => {
            let prompt = view.turns.get(i).map_or("", |t| t.prompt.as_str());
            let first = prompt.lines().next().unwrap_or_default();
            let shared = if view.shared {
                "Includes edits by other threads in this folder. "
            } else {
                ""
            };
            format!("{shared}{first}")
        }
        _ => String::new(),
    };
    f.render_widget(Line::from(note.fg(DIM)), row(area, 1));
}

fn draw_files(f: &mut Frame, area: Rect, files: &[File], view: &DiffView, comments: &[Comment]) {
    let height = area.height as usize;
    let top = (view.file + 1).saturating_sub(height);
    for (i, file) in files.iter().enumerate().skip(top).take(height) {
        let row = row(area, (i - top) as u16);
        let (added, removed) = (format!(" +{}", file.added), format!(" -{}", file.removed));
        let counts = added.len() + removed.len();
        let mark = comments.iter().any(|c| c.is_on(view.source, file));
        let mark = if mark { "● ".yellow() } else { "".into() };
        let room = (area.width as usize).saturating_sub(counts + mark.width());
        let path = shorten_start(&file.path, room);
        let pad = " ".repeat(room.saturating_sub(title_width(&path)));
        if i == view.file {
            f.buffer_mut().set_style(row, Style::new().bg(SELECTED));
        }
        let line = vec![mark, path.into(), pad.into(), added.green(), removed.red()];
        f.render_widget(Line::from(line), row);
    }
}

fn draw_lines(f: &mut Frame, area: Rect, view: &DiffView, comments: &[Comment]) {
    let Some(file) = view.current() else { return };
    let here: Vec<&Comment> = comments
        .iter()
        .filter(|c| c.is_on(view.source, file))
        .collect();
    let selection = view.selection();
    for (i, line) in file
        .lines
        .iter()
        .enumerate()
        .skip(view.top)
        .take(area.height as usize)
    {
        let row = row(area, (i - view.top) as u16);
        let number = |n: Option<u32>| n.map_or("     ".into(), |n| format!("{n:>5}"));
        let (sign, color) = match line.kind {
            Kind::Added => ("+", Color::Green),
            Kind::Removed => ("-", Color::Red),
            Kind::Hunk => (" ", Color::Cyan),
            Kind::Note => (" ", DIM),
            Kind::Context => (" ", Color::Reset),
        };
        let commented = here.iter().any(|c| c.rows.contains(&i));
        let text: String = line.text.chars().skip(view.left).collect();
        let spans = vec![
            if commented {
                "●".yellow()
            } else {
                " ".into()
            },
            number(line.old).fg(DIM),
            number(line.new).fg(DIM),
            format!(" {sign} {text}").fg(color),
        ];
        if selection.contains(&i) {
            f.buffer_mut().set_style(row, Style::new().bg(SELECTED));
        }
        f.render_widget(Line::from(spans), row);
    }
    // Show the comment on the current line in full, below it.
    if let Some(c) = here.iter().rev().find(|c| c.rows.contains(&view.line)) {
        let below = (view.line - view.top) as u16 + 1;
        let text = Paragraph::new(c.text.as_str()).wrap(Wrap { trim: false });
        let room = area.width.saturating_sub(12).max(1) as usize;
        // Wrapping at words can take a little more than the bare width does.
        let rows = c.text.lines().map(|l| title_width(l) * 5 / 4 / room + 1);
        let height = (rows.sum::<usize>() as u16).min(area.height);
        let y = below.min(area.height.saturating_sub(height));
        let area = Rect {
            x: area.x + 12.min(area.width),
            y: area.y + y,
            width: area.width.saturating_sub(12),
            height,
        };
        f.render_widget(ratatui::widgets::Clear, area);
        f.render_widget(text.yellow(), area);
    }
}

/// Cut a path at its start, as its end says more.
fn shorten_start(path: &str, width: usize) -> String {
    if title_width(path) <= width {
        return path.into();
    }
    let reversed: String = path.chars().rev().collect();
    shorten(&reversed, width).chars().rev().collect()
}

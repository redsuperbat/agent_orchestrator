//! Drawing the sidebar and its dialogs.

mod diff;

use crate::{
    app::{App, Archive, Delete, Field, Form, Import, Load, Modal, Row, snooze_options},
    db::{self, Group, Lifecycle, Status, Thread},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};
use std::time::{SystemTime, UNIX_EPOCH};

const SELECTED: Color = Color::Indexed(237);
const DIM: Color = Color::DarkGray;
/// Marks a thread with an open terminal. The spaces are part of its colored background.
const TERMINAL: &str = " >_ ";
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const KEYS: &[(&str, &str)] = &[
    ("j k", "select a thread and show it"),
    ("click", "select a thread and show it; the wheel scrolls"),
    ("enter", "go to the agent; resumes it when stopped"),
    ("tab", "next thread that needs you"),
    ("n", "new thread"),
    ("N", "new thread without a project"),
    ("i", "import a Claude session as a thread"),
    ("a", "add a project"),
    ("d", "review changes"),
    ("l", "lazygit"),
    ("e", "run $EDITOR in the folder"),
    ("t", "open the thread's terminal, or go to it"),
    ("r", "resume"),
    ("x", "stop the agent"),
    ("R", "name it after what it is working on"),
    ("E", "edit the name"),
    ("s", "settle: done with it; again to undo"),
    ("z", "snooze; again to wake"),
    ("v", "list snoozed, settled and archived threads too"),
    ("/", "search titles, branches, projects and prompts"),
    ("D", "archive the thread; again to delete it"),
    ("q", "quit; agents and terminals keep running"),
];

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    // The diff remembers how many rows fit, for paging.
    if let Some(Modal::Diff(view)) = &mut app.modal {
        let comments = app.comments.get(&view.thread.id).map_or(&[][..], |c| c);
        diff::draw(f, area, view, comments, app.notice.as_ref());
        return;
    }
    let [list, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(area);
    draw_list(f, app, list);
    draw_footer(f, app, footer);
    match &app.modal {
        Some(Modal::Help) => draw_help(f, area),
        Some(Modal::AddProject(input)) => {
            let inner = popup(f, area, " Add a project ", 70, 3);
            f.render_widget(Line::from("Folder").fg(DIM), row(inner, 0));
            f.render_widget(input, row(inner, 1));
            f.render_widget(hint(app, "enter add · esc cancel"), row(inner, 2));
        }
        Some(Modal::NewThread(form)) => draw_form(f, area, app, form),
        Some(Modal::Import(i)) => draw_import(f, area, app, i),
        Some(Modal::Archive(a)) => draw_archive(f, area, a),
        Some(Modal::Delete(d)) => draw_delete(f, area, d),
        _ => {}
    }
}

/// The last error, or else which keys work here.
fn hint<'a>(app: &'a App, keys: &'a str) -> Line<'a> {
    match &app.notice {
        Some(n) if n.error => n.text.as_str().red().into(),
        _ => keys.fg(DIM).into(),
    }
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    app.lines.clear();
    let rows = app.rows();
    if app.is_empty() {
        let text = vec![
            "No projects yet".bold().into(),
            Line::from("Press a to add one, or n to").fg(DIM),
            Line::from("start a thread without one.").fg(DIM),
        ];
        f.render_widget(Paragraph::new(text), area.inner(Margin::new(1, 0)));
        return;
    }
    let now = db::now();
    let width = area.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    // What a click on each line selects.
    let mut targets = Vec::new();
    let mut selected = 0;
    let mut above = None;
    for r in &rows {
        let heading = heading(app, *r, now);
        if let Some(text) = heading.filter(|_| heading != above) {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(format!(" {text}")).fg(DIM));
        }
        above = heading;
        let row = match *r {
            Row::Project(i) => {
                let name = shorten(&app.projects[i].name, width.saturating_sub(1));
                vec![format!(" {name}").bold().into()]
            }
            Row::Thread(i) => thread_lines(app, &app.threads[i], now, width),
        };
        let style = if app.is_selected(*r) {
            selected = lines.len();
            Style::new().bg(SELECTED)
        } else {
            Style::new()
        };
        targets.resize(lines.len(), None);
        lines.extend(row.into_iter().map(|line| line.style(style)));
        targets.resize(lines.len(), Some(app.sel(*r)));
    }
    let hidden = |l| app.threads.iter().filter(|t| t.lifecycle == l).count();
    let (snoozed, settled) = (hidden(Lifecycle::Snoozed), hidden(Lifecycle::Settled));
    let archived = hidden(Lifecycle::Archived);
    if !app.show_all && app.filter.is_none() && snoozed + settled + archived > 0 {
        lines.push(Line::default());
        if snoozed + settled > 0 {
            let text = format!(" {snoozed} snoozed · {settled} settled · v");
            lines.push(Line::from(text).fg(DIM));
        }
        if archived > 0 {
            lines.push(Line::from(format!(" {archived} archived · v")).fg(DIM));
        }
    }
    let height = area.height as usize;
    let mut top = app.top.min(lines.len().saturating_sub(height));
    if !app.scrolled {
        // Keep the selected line on screen, with its heading and a little below it.
        let lowest = (selected + 4).min(lines.len()).saturating_sub(height);
        top = top
            .min(selected.saturating_sub(2))
            .max(lowest)
            .min(selected);
    }
    app.top = top;
    app.lines = targets.into_iter().skip(top).take(height).collect();
    let visible: Vec<Line> = lines.into_iter().skip(top).take(height).collect();
    for (i, line) in visible.into_iter().enumerate() {
        // Rendering line by line paints the selection across the full width.
        let row = row(area, i as u16);
        f.buffer_mut().set_style(row, line.style);
        f.render_widget(line, row);
    }
}

/// What the part of the list with this row is called. The user's turn needs no name.
fn heading(app: &App, row: Row, now: i64) -> Option<&'static str> {
    match row {
        Row::Project(_) => Some("Projects without open threads"),
        Row::Thread(i) => match app.threads[i].group(now) {
            Group::Blocked | Group::YourTurn => None,
            Group::Working => Some("Working"),
            Group::Snoozed => Some("Snoozed"),
            Group::Settled => Some("Settled"),
            Group::Archived => Some("Archived"),
        },
    }
}

/// The thread's name, and below it where it works and whether it has a terminal.
fn thread_lines(app: &App, t: &Thread, now: i64, width: usize) -> Vec<Line<'static>> {
    let (icon, color) = match t.lifecycle {
        _ if app.removing.contains(&t.id) => (spinner(), DIM),
        Lifecycle::Settled | Lifecycle::Archived => ("·", DIM),
        Lifecycle::Snoozed => ("z", Color::Magenta),
        Lifecycle::Active => icon(t, now),
    };
    let age = if app.naming.contains(&t.id) {
        spinner().into()
    } else {
        ago(now - t.updated_at)
    };
    let room = width.saturating_sub(title_width(&age) + 5);
    let title = shorten(&t.title, room);
    let pad = room.saturating_sub(title_width(&title));
    let mut style = Style::new();
    if t.needs_you(now) {
        style = style.add_modifier(Modifier::BOLD);
    } else if t.status == Status::Stopped || t.lifecycle != Lifecycle::Active {
        style = style.fg(DIM);
    }
    let name = vec![
        Span::raw(" "),
        icon.fg(color),
        " ".into(),
        Span::styled(title, style),
        " ".repeat(pad + 1).into(),
        age.fg(DIM),
    ];
    let project = app.projects.iter().find(|p| p.id == t.project_id);
    let mut place = project.map(|p| p.name.clone()).unwrap_or_default();
    if let Some(branch) = &t.branch {
        place += &format!(" · {branch}");
    }
    let mark = if app.has_terminal(t) { TERMINAL } else { "" };
    let room = width.saturating_sub(title_width(mark) + 5);
    let place = shorten(&place, room);
    let pad = room.saturating_sub(title_width(&place));
    let place = vec![
        format!("   {place}{}", " ".repeat(pad + 1)).fg(DIM),
        mark.fg(Color::Black).bg(Color::Cyan).bold(),
    ];
    vec![name.into(), place.into()]
}

fn icon(t: &Thread, now: i64) -> (&'static str, Color) {
    match t.status {
        Status::Waiting => ("!", Color::Yellow),
        Status::Starting if t.needs_you(now) => ("!", Color::Yellow),
        Status::Working | Status::Starting => (spinner(), Color::Blue),
        Status::Background => ("◷", Color::Blue),
        Status::Done if t.unread => ("✓", Color::Green),
        Status::Done => ("✓", DIM),
        Status::Failed => ("✕", Color::Red),
        Status::Interrupted => ("⊘", Color::Red),
        Status::Ready => ("●", DIM),
        Status::Stopped => ("○", DIM),
    }
}

fn spinner() -> &'static str {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    SPINNER[(now.unwrap_or_default().as_millis() / 100) as usize % SPINNER.len()]
}

fn ago(secs: i64) -> String {
    match secs.max(0) {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    match &app.modal {
        Some(Modal::Search(input)) => return draw_input(f, area, "/", input),
        Some(Modal::Rename(input)) => return draw_input(f, area, "name: ", input),
        Some(Modal::Snooze) => {
            let options = snooze_options().unwrap_or_default();
            let height = options.len() as u16 + 1;
            let area = Rect {
                y: area.bottom().saturating_sub(height),
                height: height.min(area.bottom()),
                ..area
            };
            f.render_widget(Clear, area);
            f.render_widget(Line::from(" Snooze for").bold(), row(area, 0));
            for (i, (key, label, _)) in options.iter().enumerate() {
                let line = Line::from(vec![format!(" {key} ").blue(), (*label).into()]);
                f.render_widget(line, row(area, i as u16 + 1));
            }
            return;
        }
        _ => {}
    }
    let (text, color) = match (&app.notice, &app.filter) {
        (Some(n), _) if n.error => (n.text.clone(), Color::Red),
        (Some(n), _) => (n.text.clone(), Color::Green),
        (None, Some((text, _))) => (format!("/{text} · esc clears"), Color::Blue),
        (None, None) => ("n new · d diff · ? keys".into(), DIM),
    };
    let text = Paragraph::new(text).fg(color).wrap(Wrap { trim: true });
    f.render_widget(text, area.inner(Margin::new(1, 0)));
}

fn draw_input(
    f: &mut Frame,
    area: Rect,
    label: &'static str,
    input: &ratatui_textarea::TextArea<'static>,
) {
    let width = Constraint::Length(label.len() as u16 + 1);
    let [left, right] = Layout::horizontal([width, Constraint::Min(0)]).areas(row(area, 0));
    f.render_widget(format!(" {label}").blue(), left);
    f.render_widget(input, right);
}

fn draw_help(f: &mut Frame, area: Rect) {
    let inner = popup(f, area, " Keys ", 64, KEYS.len() as u16);
    for (i, (key, what)) in KEYS.iter().enumerate() {
        let line = Line::from(vec![format!("{key:>6}  ").blue(), (*what).into()]);
        f.render_widget(line, row(inner, i as u16));
    }
}

fn draw_form(f: &mut Frame, area: Rect, app: &App, form: &Form) {
    let fields = form.fields();
    let prompt_height = 6;
    let height = prompt_height + fields.len() as u16 + 3;
    let inner = popup(f, area, " New thread ", 84, height);
    let mut y = 0;
    for field in fields {
        let active = form.field == field;
        let label = match field {
            Field::Prompt => "Prompt",
            Field::Project => "Project",
            Field::Mode => "Mode",
            Field::Place => "Work in",
            Field::Branch => "Branch",
            Field::Base => "From",
            Field::Chrome => "Chrome",
        };
        let height = if field == Field::Prompt {
            prompt_height
        } else {
            1
        };
        let area = Rect {
            y: inner.y + y,
            height: height.min(inner.height.saturating_sub(y)),
            ..inner
        };
        let [left, right] =
            Layout::horizontal([Constraint::Length(10), Constraint::Min(0)]).areas(area);
        let label = if active {
            label.blue().bold()
        } else {
            label.fg(DIM)
        };
        f.render_widget(label, left);
        let choice = |text: String| {
            if active {
                Line::from(vec!["‹ ".blue(), text.into(), " ›".blue()])
            } else {
                text.into()
            }
        };
        let mut text = |input: &ratatui_textarea::TextArea<'static>, empty: &'static str| {
            if active {
                f.render_widget(input, right);
            } else if input.is_empty() {
                f.render_widget(empty.fg(DIM), right);
            } else {
                f.render_widget(Paragraph::new(input.lines().join("\n")), right);
            }
        };
        match field {
            Field::Prompt => text(&form.prompt, "optional"),
            Field::Branch => text(&form.branch, "named after the prompt"),
            Field::Base => text(&form.base, ""),
            Field::Project => {
                f.render_widget(choice(app.projects[form.project].name.clone()), right);
            }
            Field::Mode => f.render_widget(choice(form.mode.label().into()), right),
            Field::Place => {
                let place = if form.worktree == Some(true) {
                    "a new worktree"
                } else {
                    "the project's folder"
                };
                f.render_widget(choice(place.into()), right);
            }
            Field::Chrome => {
                let chrome = if form.chrome {
                    "on: can use your browser"
                } else {
                    "as in Claude's settings"
                };
                f.render_widget(choice(chrome.into()), right);
            }
        }
        y += height + u16::from(field == Field::Prompt);
    }
    let bottom = row(inner, inner.height.saturating_sub(1));
    let keys = "enter start · alt+enter new line · tab next field · ←→ change · esc cancel";
    let line: Line = match &form.error {
        Some(e) => e.as_str().red().into(),
        None => keys.fg(DIM).into(),
    };
    f.render_widget(line, bottom);
}

fn draw_import(f: &mut Frame, area: Rect, app: &App, import: &Import) {
    let title = format!(" Import a Claude session into {} ", import.project.name);
    let inner = popup(f, area, &title, 100, area.height.saturating_sub(8).min(30));
    let [search, _, list, _, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    draw_input(f, search, "search: ", &import.filter);
    let keys = "type to search · ↑↓ select · enter import · esc cancel";
    f.render_widget(hint(app, keys), bottom);

    let sessions = import.matches();
    let note = match &import.load {
        Load::Loading => "Loading…".fg(DIM),
        Load::Failed(e) => e.as_str().red(),
        Load::Ready(all) if all.is_empty() => "No sessions to import".fg(DIM),
        Load::Ready(_) if sessions.is_empty() => "No matches".fg(DIM),
        Load::Ready(_) => "".into(),
    };
    f.render_widget(note, list);
    let now = db::now();
    let top = (import.at + 1).saturating_sub(list.height as usize);
    for (i, s) in sessions.iter().enumerate().skip(top) {
        let y = (i - top) as u16;
        if y >= list.height {
            break;
        }
        let row = row(list, y);
        let width = row.width as usize;
        // Only worth showing when it isn't the project's own folder.
        let folder = if s.cwd == import.project.path {
            String::new()
        } else {
            let name = std::path::Path::new(&s.cwd).file_name();
            let name = name.unwrap_or_default().to_string_lossy();
            format!("  {}", shorten(&name, width / 3))
        };
        let room = width.saturating_sub(6 + title_width(&folder));
        let title = shorten(&s.title, room);
        let pad = room.saturating_sub(title_width(&title));
        let line = Line::from(vec![
            format!("{:>4}  ", ago(now - s.updated_at)).fg(DIM),
            title.into(),
            " ".repeat(pad).into(),
            folder.fg(DIM),
        ]);
        if i == import.at {
            f.buffer_mut().set_style(row, Style::new().bg(SELECTED));
        }
        f.render_widget(line, row);
    }
}

fn draw_archive(f: &mut Frame, area: Rect, a: &Archive) {
    let mut lines: Vec<Line> = vec![format!("Archive \"{}\"?", a.thread.title).bold().into()];
    if a.frees_worktree {
        lines.push("Removes its worktree until you bring the thread back:".into());
        lines.push(a.thread.cwd.clone().fg(DIM).into());
        lines.push("Commits and uncommitted changes are kept. Files git ignores are not.".into());
    }
    lines.push("To bring it back, list it with v and press enter.".into());
    lines.push(Line::default());
    lines.push("enter archive · esc go back".fg(DIM).into());
    let inner = popup(f, area, " Archive ", 84, lines.len() as u16);
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_delete(f: &mut Frame, area: Rect, d: &Delete) {
    let title = format!("Delete \"{}\" for good?", d.thread.title);
    let mut lines: Vec<Line> = vec![title.bold().into()];
    if d.thread.owns_worktree {
        let branch = d.thread.branch.as_deref().unwrap_or_default();
        lines.push(format!("Also deletes its worktree and branch {branch}:").into());
        lines.push(d.thread.cwd.clone().fg(DIM).into());
    }
    if d.owns_folder {
        lines.push("Also deletes its folder:".into());
        lines.push(d.thread.cwd.clone().fg(DIM).into());
    }
    let shown = 12;
    if !d.losses.is_empty() {
        lines.push(Line::default());
        lines.push(
            "This work exists nowhere else and would be lost:"
                .red()
                .into(),
        );
        lines.extend(d.losses.iter().take(shown).map(|l| format!("  {l}").into()));
        if d.losses.len() > shown {
            lines.push(format!("  and {} more", d.losses.len() - shown).into());
        }
    }
    lines.push(Line::default());
    let typed = !d.losses.is_empty();
    lines.push(if typed {
        "Type delete and press enter · esc go back".fg(DIM).into()
    } else {
        "enter delete · esc go back".fg(DIM).into()
    });
    let height = lines.len() as u16 + u16::from(typed);
    let inner = popup(f, area, " Delete ", 84, height);
    f.render_widget(Paragraph::new(lines), inner);
    if typed {
        f.render_widget(&d.input, row(inner, height - 1));
    }
}

/// Draw an empty box in the middle, and return the space inside it.
fn popup(f: &mut Frame, area: Rect, title: &str, width: u16, height: u16) -> Rect {
    let area = area.centered(
        Constraint::Length((width + 4).min(area.width)),
        Constraint::Length((height + 2).min(area.height)),
    );
    f.render_widget(Clear, area);
    f.render_widget(
        Block::bordered().title(title.bold()).border_style(DIM),
        area,
    );
    area.inner(Margin::new(2, 1))
}

/// One line of an area; empty when it is too short.
fn row(area: Rect, y: u16) -> Rect {
    Rect {
        y: area.y.saturating_add(y),
        height: u16::from(y < area.height),
        ..area
    }
}

fn title_width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Cut to `width` columns, ending in "…" when something is cut.
fn shorten(s: &str, width: usize) -> String {
    if title_width(s) <= width {
        return s.into();
    }
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if title_width(&out) >= width {
            out.pop();
            break;
        }
    }
    out + "…"
}

/// Text as lines, at most `max`, without control characters.
pub fn plain_lines(text: &str, max: usize) -> Vec<Line<'static>> {
    let clean = |l: &str| l.replace('\t', "    ").replace(char::is_control, "");
    let mut lines: Vec<Line> = text.lines().take(max).map(|l| clean(l).into()).collect();
    if text.lines().count() > max {
        lines.push("…".into());
    }
    lines
}

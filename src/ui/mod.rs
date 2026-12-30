//! Drawing the sidebar and its dialogs.

use crate::{
    app::{
        App, Archive, CopyList, Field, Folders, Form, Import, Load, Modal, Row, Unarchive,
        snooze_options,
    },
    db::{self, Group, Lifecycle, Project, Status, Thread},
    pr, repos, vim,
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
    ("a", "add a project from the git repositories found"),
    ("l", "lazygit"),
    ("e", "run $EDITOR in the folder"),
    ("c", "edit ao's config in $EDITOR"),
    ("t", "open the thread's terminal, or go to it"),
    ("p", "open the thread's pull request in the browser"),
    ("f", "have the agent follow up, such as on its pull request"),
    ("r", "resume"),
    ("x", "stop the agent"),
    ("R", "name it after what it is working on"),
    ("E", "edit the name"),
    ("m", "move the thread to another folder"),
    ("C", "turn Claude in Chrome on or off"),
    ("s", "settle: done with it; again to undo"),
    ("z", "snooze; again to wake"),
    ("y", "copy the thread's id, name, branch, folder…"),
    ("Y", "clone the thread with its conversation"),
    ("v", "list snoozed and settled threads too"),
    ("/", "search titles, branches, projects and prompts"),
    ("d", "archive the thread, or an empty project"),
    ("A", "search archived threads, to bring one back"),
    ("q", "quit; agents and terminals keep running"),
];

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let [list, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(area);
    draw_list(f, app, list);
    draw_footer(f, app, footer);
    match &app.modal {
        Some(Modal::Help) => draw_help(f, area),
        Some(Modal::AddProject(add)) => draw_folders(f, area, app, " Add a project ", "add", add),
        Some(Modal::Move(m)) => {
            let title = format!(" Move \"{}\" to ", shorten(&m.thread.title, 60));
            draw_folders(f, area, app, &title, "move", &m.folders);
        }
        Some(Modal::NewThread(form)) => draw_form(f, area, app, form),
        Some(Modal::Import(i)) => draw_import(f, area, app, i),
        Some(Modal::Archive(a)) => draw_archive(f, area, a),
        Some(Modal::ArchiveProject(p)) => draw_archive_project(f, area, p),
        Some(Modal::Unarchive(u)) => draw_unarchive(f, area, app, u),
        Some(Modal::Copy(c)) => draw_copy(f, area, app, c),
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
    if !app.show_all && app.filter.is_none() && snoozed + settled > 0 {
        lines.push(Line::default());
        let text = format!(" {snoozed} snoozed · {settled} settled · v");
        lines.push(Line::from(text).fg(DIM));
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
            Group::Blocked | Group::YourTurn | Group::Archived => None,
            Group::Working => Some("Working"),
            Group::Scheduled => Some("Scheduled"),
            Group::Snoozed => Some("Snoozed"),
            Group::Settled => Some("Settled"),
        },
    }
}

/// The thread's name, and below it where it works, its pull request, and whether it has a
/// terminal.
fn thread_lines(app: &App, t: &Thread, now: i64, width: usize) -> Vec<Line<'static>> {
    let (icon, color) = match t.lifecycle {
        Lifecycle::Settled | Lifecycle::Archived => ("·", DIM),
        Lifecycle::Snoozed => ("z", Color::Magenta),
        Lifecycle::Active if t.start_at.is_some() => ("◇", Color::Blue),
        Lifecycle::Active => icon(t, now),
    };
    let age = if app.naming.contains(&t.id) {
        spinner().into()
    } else if let Some(at) = t.start_at {
        format!("in {}", ago(at - now))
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
    let mark = if app.has_terminal(t) { TERMINAL } else { "" };
    let mut pr = t.pr_url.as_deref().map(pr::label).unwrap_or_default();
    let state = t.pr_url.as_ref().and_then(|url| app.pr_states.get(url));
    if !pr.is_empty() && !mark.is_empty() {
        pr.push(' ');
    }
    let room = width.saturating_sub(title_width(&pr) + title_width(mark) + 5);
    // What it has to follow up on takes the place of where the thread works.
    let (place, color) = match &t.follow_up {
        Some(labels) => (labels.clone(), Color::Yellow),
        None => (app.place(t), DIM),
    };
    let place = shorten(&place, room);
    let pad = room.saturating_sub(title_width(&place));
    let place = vec![
        format!("   {place}{}", " ".repeat(pad + 1)).fg(color),
        Span::styled(pr, pr_style(state)),
        mark.fg(Color::Black).bg(Color::Cyan).bold(),
    ];
    vec![name.into(), place.into()]
}

/// None when it isn't known how the pull request stands.
fn pr_style(state: Option<&pr::State>) -> Style {
    let color = match state {
        Some(pr::State::Draft) => Color::White,
        Some(pr::State::Running) => Color::Yellow,
        Some(pr::State::Failing) => Color::Red,
        Some(pr::State::Ready) => Color::Green,
        Some(pr::State::Blocked) => Color::Blue,
        Some(pr::State::Merged) => Color::Magenta,
        Some(pr::State::Closed) => return Style::new().fg(DIM).crossed_out(),
        None => DIM,
    };
    Style::new().fg(color)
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
        (None, None) if app.selected_thread().is_some_and(|t| t.follow_up.is_some()) => {
            ("f follow up · ? keys".into(), Color::Yellow)
        }
        (None, None) => ("n new · d archive · ? keys".into(), DIM),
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
    let prompt_height = 12;
    let height = prompt_height + fields.len() as u16 + 3;
    let inner = popup(f, area, " New thread ", 100, height);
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
            Field::Start => "Start",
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
        if active && field == Field::Prompt {
            let mode = form.vim.mode.label().fg(DIM);
            f.render_widget(mode, row(left, 1));
        }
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
                let text = Paragraph::new(input.lines().join("\n"));
                f.render_widget(text.wrap(Wrap { trim: false }), right);
            }
        };
        match field {
            Field::Prompt => {
                text(&form.prompt, "optional");
                if let Some(block) = form.vim.block(&form.prompt).filter(|_| active) {
                    mark_block(f, right, &form.prompt, block);
                }
                draw_menu(f, right, form);
            }
            Field::Branch => text(&form.branch, "named after the prompt"),
            Field::Base => text(&form.base, ""),
            Field::Start => text(&form.start, "right away"),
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
    let keys = match (form.field, form.vim.mode) {
        _ if form.menu().is_some() => "tab complete · enter start · ↑↓ choose · esc normal mode",
        (Field::Prompt, vim::Mode::Insert) => {
            "enter start · alt+enter new line · esc normal mode · tab next field"
        }
        (Field::Prompt, vim::Mode::Normal) => {
            "enter start · i insert · esc cancel · tab next field"
        }
        (Field::Prompt, vim::Mode::VisualBlock) => {
            "y copy · d delete · c change · I A insert on each line · esc stop selecting"
        }
        (Field::Prompt, vim::Mode::Visual | vim::Mode::VisualLine) => {
            "y copy · d delete · c change · esc stop selecting"
        }
        (Field::Start, _) => {
            "18:00 · tomorrow 9:00 · 2026-12-31 09:00 · 2h · enter start · esc cancel"
        }
        _ => "enter start · tab next field · ←→ change · esc cancel",
    };
    let line: Line = match &form.error {
        Some(e) => e.as_str().red().into(),
        None => keys.fg(DIM).into(),
    };
    f.render_widget(line, bottom);
}

/// The skills and commands that complete what is typed after a `/`, under the prompt's first line.
fn draw_menu(f: &mut Frame, prompt: Rect, form: &Form) {
    let Some((found, at)) = form.menu() else {
        return;
    };
    let rows = found
        .len()
        .min(8)
        .min(prompt.height.saturating_sub(1).into());
    let area = Rect {
        y: prompt.y + 1,
        height: rows as u16,
        ..prompt
    };
    f.render_widget(Clear, area);
    let top = (at + 1).saturating_sub(rows);
    let shown = &found[top..top + rows];
    let names = shown.iter().map(|c| title_width(&c.name) + 1).max();
    let name_width = names.unwrap_or(0).min(40);
    let width = usize::from(area.width);
    for (i, c) in shown.iter().enumerate() {
        let name = shorten(&format!("/{}", c.name), name_width);
        let name = format!("{name:<name_width$}  ");
        let about = shorten(&c.about, width.saturating_sub(title_width(&name)));
        let mut line = Line::from(vec![name.blue(), about.fg(DIM)]);
        if top + i == at {
            line = line.bg(SELECTED);
        }
        f.render_widget(line, row(area, i as u16));
    }
}

fn draw_import(f: &mut Frame, area: Rect, app: &App, import: &Import) {
    let sessions = import.matches();
    let note = match &import.load {
        Load::Loading => "Loading…".fg(DIM),
        Load::Failed(e) => e.as_str().red(),
        Load::Ready(all) if all.is_empty() => "No sessions to import".fg(DIM),
        Load::Ready(_) if sessions.is_empty() => "No matches".fg(DIM),
        Load::Ready(_) => "".into(),
    };
    let choices = sessions.iter().map(|s| {
        // Only worth showing when it isn't the project's own folder.
        let folder = if s.cwd == import.project.path {
            String::new()
        } else {
            let name = std::path::Path::new(&s.cwd).file_name();
            name.unwrap_or_default().to_string_lossy().into_owned()
        };
        (ago(db::now() - s.updated_at), s.title.as_str(), folder)
    });
    let title = format!(" Import a Claude session into {} ", import.project.name);
    let keys = "type to search · ↑↓ select · enter import · esc cancel";
    let keys = hint(app, keys);
    draw_picker(
        f,
        area,
        &title,
        &import.filter,
        note,
        choices,
        import.at,
        keys,
    );
}

/// Draw a list of folders to pick one from, or type another. `verb` is what enter does.
fn draw_folders(f: &mut Frame, area: Rect, app: &App, title: &str, verb: &str, folders: &Folders) {
    let none = folders.matches().next().is_none();
    let note = match () {
        _ if !none => "".into(),
        _ if folders.loading => "Looking for git repositories…".fg(DIM),
        _ if folders.filter.is_empty() => "No git repositories: type a folder".fg(DIM),
        _ => "No matches: type a folder, starting with / or ~".fg(DIM),
    };
    let paths: Vec<String> = folders.matches().map(|r| repos::short(r)).collect();
    let choices = paths
        .iter()
        .map(|p| (String::new(), p.as_str(), String::new()));
    let keys = format!("type to search, or a folder · ↑↓ select · enter {verb} · esc cancel");
    let keys = hint(app, &keys);
    let (filter, at) = (&folders.filter, folders.at);
    draw_picker(f, area, title, filter, note, choices, at, keys);
}

fn draw_unarchive(f: &mut Frame, area: Rect, app: &App, list: &Unarchive) {
    let note = match list.matches().next() {
        None => "No matches".fg(DIM),
        Some(_) => "".into(),
    };
    let choices = list.matches();
    let now = db::now();
    let choices = choices.map(|t| (ago(now - t.updated_at), t.title.as_str(), app.place(t)));
    let keys = "type to search · ↑↓ select · enter bring back · esc cancel";
    let keys = hint(app, keys);
    let title = " Archived threads ";
    draw_picker(f, area, title, &list.filter, note, choices, list.at, keys);
}

fn draw_copy(f: &mut Frame, area: Rect, app: &App, list: &CopyList) {
    let note = match list.matches().next() {
        None => "No matches".fg(DIM),
        Some(_) => "".into(),
    };
    let width = list.matches().map(|(label, _)| label.len()).max();
    let width = width.unwrap_or(0);
    let choices = list.matches();
    let choices =
        choices.map(|(label, text)| (format!("{label:<width$}"), text.as_str(), "".into()));
    let keys = hint(app, "type to search · ↑↓ select · enter copy · esc cancel");
    draw_picker(
        f,
        area,
        " Copy ",
        &list.filter,
        note,
        choices,
        list.at,
        keys,
    );
}

/// Draw a list that is searched by typing. Each choice has a short note before it, such as how
/// old it is, a name, and where it belongs.
#[allow(clippy::too_many_arguments)]
fn draw_picker<'a>(
    f: &mut Frame,
    area: Rect,
    title: &str,
    filter: &ratatui_textarea::TextArea<'static>,
    note: Span,
    choices: impl Iterator<Item = (String, &'a str, String)>,
    at: usize,
    keys: Line,
) {
    let inner = popup(f, area, title, 100, area.height.saturating_sub(8).min(30));
    let [search, _, list, _, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    draw_input(f, search, "search: ", filter);
    f.render_widget(keys, bottom);
    f.render_widget(note, list);
    let height = list.height as usize;
    let top = (at + 1).saturating_sub(height);
    for (i, (before, name, place)) in choices.enumerate().skip(top).take(height) {
        let row = row(list, (i - top) as u16);
        let width = row.width as usize;
        let place = match place.as_str() {
            "" => String::new(),
            place => format!("  {}", shorten(place, width / 3)),
        };
        let before = format!("{before:>4}  ");
        let room = width.saturating_sub(title_width(&before) + title_width(&place));
        let name = shorten(name, room);
        let pad = room.saturating_sub(title_width(&name));
        let line = Line::from(vec![
            before.fg(DIM),
            name.into(),
            " ".repeat(pad).into(),
            place.fg(DIM),
        ]);
        if i == at {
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
    lines.push("To bring it back, find it with A.".into());
    lines.push(Line::default());
    lines.push("enter archive · esc go back".fg(DIM).into());
    let inner = popup(f, area, " Archive ", 84, lines.len() as u16);
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_archive_project(f: &mut Frame, area: Rect, p: &Project) {
    let lines: Vec<Line> = vec![
        format!("Archive the project \"{}\"?", p.name).bold().into(),
        "Takes it off the list. Its files are untouched:".into(),
        p.path.clone().fg(DIM).into(),
        "To bring it back, add its folder again with a.".into(),
        Line::default(),
        "enter archive · esc go back".fg(DIM).into(),
    ];
    let inner = popup(f, area, " Archive ", 84, lines.len() as u16);
    f.render_widget(Paragraph::new(lines), inner);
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
/// Mark a block selection, which the text area can't draw itself.
fn mark_block(
    f: &mut Frame,
    area: Rect,
    input: &ratatui_textarea::TextArea<'static>,
    (top, bottom, left, right): (usize, usize, usize, usize),
) {
    let (scroll_row, scroll_col) = input.scroll_offset();
    let at = |y: u16, x: u16| {
        let row = usize::from(scroll_row) + usize::from(y);
        let col = usize::from(scroll_col) + usize::from(x);
        input.screen_to_data(row, col)
    };
    let mut previous = None;
    for y in 0..area.height {
        // Below the text, each row is its last one again.
        let start = at(y, 0);
        if previous == Some(start) {
            break;
        }
        previous = Some(start);
        for x in 0..area.width {
            let here = at(y, x);
            // Past the end of a line, every column is its end, so a character is where the next
            // column is another one.
            let (row, col) = (here.0, here.1);
            if here != at(y, x + 1)
                && (top..=bottom).contains(&row)
                && (left..=right).contains(&col)
            {
                let cell = &mut f.buffer_mut()[(area.x + x, area.y + y)];
                cell.set_style(Style::new().add_modifier(Modifier::REVERSED));
            }
        }
    }
}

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

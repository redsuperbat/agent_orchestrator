//! `ao card`: fills the pane beside the sidebar while no agent is shown there.

use crate::{
    config,
    db::{Db, Status},
    schedule, ui,
};
use color_eyre::Result;
use ratatui::{
    crossterm::event,
    layout::Margin,
    style::{Color, Stylize},
    text::Line,
    widgets::{Paragraph, Wrap},
};
use std::time::Duration;

pub fn run() -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    ratatui::run(|terminal| {
        loop {
            let lines = lines(&db)?;
            terminal.draw(|f| {
                let area = f.area().inner(Margin::new(3, 1));
                f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
            })?;
            let seen = db.version()?;
            // Keys do nothing here; a resize redraws.
            while !event::poll(Duration::from_millis(150))? {
                if db.version()? != seen {
                    break;
                }
            }
            while event::poll(Duration::ZERO)? {
                event::read()?;
            }
        }
    })
}

fn lines(db: &Db) -> Result<Vec<Line<'static>>> {
    let Some(t) = db.selected()?.and_then(|id| db.thread(&id).ok().flatten()) else {
        return Ok(vec![
            "No thread selected".bold().into(),
            "".into(),
            "Press n in the sidebar to start one.".dark_gray().into(),
        ]);
    };
    let project = db.project_of(&t.id)?;
    let mut lines: Vec<Line> = vec![
        t.title.clone().bold().into(),
        format!("{} · {}", project.name, t.cwd).dark_gray().into(),
    ];
    if let Some(branch) = &t.branch {
        lines.push(format!("branch {branch}").dark_gray().into());
    }
    lines.push("".into());
    if let Some(labels) = &t.follow_up {
        let text = format!(
            "To follow up: {labels}. Press f in the sidebar to have the agent take care of it."
        );
        lines.push(text.fg(Color::Yellow).into());
        lines.push("".into());
    }
    if let Some(at) = t.start_at {
        let at = schedule::describe(at);
        let hint = format!("Starts at {at}. Press enter to start it now, or d to archive it.");
        lines.push(hint.fg(Color::Yellow).into());
        lines.push("".into());
        lines.push("Prompt".bold().into());
        let prompt = t.initial_prompt.as_deref().unwrap_or_default();
        lines.extend(ui::plain_lines(prompt, 60));
    } else if t.status == Status::Stopped {
        let hint = if t.conversation().is_some() {
            "Stopped. Press enter to resume the conversation."
        } else {
            "Not started. Press enter to start."
        };
        lines.push(hint.fg(Color::Yellow).into());
        lines.push("".into());
    }
    if let Some(turn) = db.turns(&t.id)?.pop() {
        lines.push("You".bold().into());
        lines.extend(ui::plain_lines(&turn.prompt, 12));
        if let Some(message) = &turn.last_message {
            lines.push("".into());
            lines.push("Claude".bold().into());
            lines.extend(ui::plain_lines(message, 60));
        }
    }
    Ok(lines)
}

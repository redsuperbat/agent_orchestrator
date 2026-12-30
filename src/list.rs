//! `ao thread list`.

use crate::{
    config,
    db::{self, Db, Group, Lifecycle, Status, Thread},
    schedule, tmux,
};
use color_eyre::Result;
use std::collections::HashMap;

/// List the threads in the sidebar's order: ID, status, project and name.
#[derive(clap::Args)]
pub struct Args {
    /// List snoozed, settled and archived threads too.
    #[arg(short, long)]
    all: bool,
}

pub fn run(args: &Args) -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    // Read before the panes: an agent that starts in between would look gone.
    let mut threads = db.threads()?;
    // Without a sidebar, nobody writes down that an agent is gone. Only its own tmux server knows.
    if tmux::own_pane().is_ok() {
        let running = tmux::agents()?;
        let is_gone = |t: &&mut Thread| t.pane_id.as_ref().is_some_and(|p| !running.contains(p));
        for t in threads.iter_mut().filter(is_gone) {
            t.status = Status::Stopped;
        }
    }
    let total = threads.len();
    threads.retain(|t| args.all || t.lifecycle == Lifecycle::Active);
    if threads.is_empty() {
        println!(
            "{}",
            match total {
                0 => "No threads yet",
                _ => "No open threads: --all lists the others",
            }
        );
        return Ok(());
    }
    let now = db::now();
    threads.sort_by_key(|t| t.order(now));
    let projects: HashMap<i64, String> =
        db.projects()?.into_iter().map(|p| (p.id, p.name)).collect();
    let project = |t: &Thread| projects.get(&t.project_id).map_or("", String::as_str);
    let width = threads.iter().map(|t| project(t).chars().count()).max();
    let width = width.unwrap_or(0).max("PROJECT".len());
    println!("{:8}  {:11}  {:width$}  NAME", "ID", "STATUS", "PROJECT");
    for t in &threads {
        let status = match t.lifecycle {
            Lifecycle::Active if t.group(now) == Group::Scheduled => "scheduled",
            Lifecycle::Active => t.status.as_str(),
            lifecycle => lifecycle.as_str(),
        };
        let (id, project) = (t.short_id(), project(t));
        let start = t.start_at.map(schedule::describe);
        let start = start.map_or(String::new(), |at| format!("  (starts {at})"));
        println!("{id}  {status:11}  {project:width$}  {}{start}", t.title);
    }
    Ok(())
}

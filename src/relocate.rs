//! Moving threads to another folder, from the sidebar or with `ao thread move`.

use crate::{
    archive, config,
    db::{Db, Lifecycle, Project, Thread},
    git, new, tmux,
};
use color_eyre::{
    Result,
    eyre::{Context, bail, eyre},
};
use std::path::Path;

/// Have a thread work in another folder.
///
/// The conversation goes on there: an agent that runs is started again in the new folder. The
/// thread moves to the project the folder is in, if there is one. No files are moved, and a
/// worktree that ao made for the thread stays where it is.
#[derive(clap::Args)]
pub struct Args {
    /// The thread's name or ID, as `ao thread list` shows them.
    thread: String,
    /// The folder to work in, which has to exist.
    folder: String,
}

pub fn run(args: &Args) -> Result<()> {
    let size = tmux::own_size()?;
    let db = Db::open(&config::data_dir())?;
    let t = archive::find(&db.threads()?, &args.thread, |t| {
        t.lifecycle != Lifecycle::Archived
    })?;
    let running = tmux::agents()?;
    let pane = t.pane_id.as_ref().filter(|p| running.contains(p));
    let dir = folder(&args.folder)?;
    check(&t, pane.is_some(), &dir)?;
    if let Some(pane) = pane {
        tmux::kill(pane);
        db.stopped(&t.id)?;
    }
    let project = relocate(&db, &t, &dir)?;
    if pane.is_some() {
        let t = db
            .thread(&t.id)?
            .ok_or_else(|| eyre!("the thread is gone"))?;
        new::launch(&db, &t, &size)?;
    }
    println!("Moved \"{}\" to {dir}", t.title);
    if project.id != t.project_id {
        println!("in the project \"{}\"", project.name);
    }
    if t.owns_worktree && Path::new(&t.cwd).exists() {
        println!("Its worktree is yours to remove now: {}", t.cwd);
    }
    Ok(())
}

/// The full path of an existing folder.
pub fn folder(typed: &str) -> Result<String> {
    let path = std::fs::canonicalize(config::expand_home(typed))
        .wrap_err_with(|| format!("there is no folder {typed}"))?;
    if !path.is_dir() {
        bail!("{typed} is not a folder");
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Why this thread's agent can't be started again now, to run in another way.
pub fn check_restart(t: &Thread, runs: bool) -> Result<()> {
    if t.lifecycle == Lifecycle::Archived {
        bail!("\"{}\" is archived: restore it first", t.title);
    }
    if runs && t.is_busy() {
        bail!("the agent is busy: let it finish, or stop it with x in the sidebar");
    }
    Ok(())
}

/// Why this thread can't move to this folder now, checked before its agent is stopped.
pub fn check(t: &Thread, runs: bool, dir: &str) -> Result<()> {
    check_restart(t, runs)?;
    if t.cwd == dir {
        bail!("it works in {dir} already");
    }
    Ok(())
}

/// Write down that a stopped thread works in this folder from now on. Returns its project.
pub fn relocate(db: &Db, t: &Thread, dir: &str) -> Result<Project> {
    let project = match project_of(&db.projects()?, dir) {
        Some(p) => p,
        None => db.project_of(&t.id)?,
    };
    db.relocate(&t.id, project.id, dir)?;
    Ok(project)
}

/// The project a folder is in, or else the one it is another worktree of.
fn project_of(projects: &[Project], dir: &str) -> Option<Project> {
    let around = projects
        .iter()
        .filter(|p| Path::new(dir).starts_with(&p.path));
    if let Some(p) = around.max_by_key(|p| p.path.len()) {
        return Some(p.clone());
    }
    // git lists the main checkout first.
    let main = git::worktrees(dir).into_iter().next()?;
    projects.iter().find(|p| p.path == main).cloned()
}

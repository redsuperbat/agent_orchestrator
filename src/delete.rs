//! `ao thread delete`.

use crate::{
    archive, config,
    db::{Db, Lifecycle, Project, Thread},
    git, new,
};
use color_eyre::{
    Result,
    eyre::{Context, bail},
};
use std::{path::Path, time::Duration};

/// How much of the work that would be lost is listed.
const SHOWN: usize = 12;

/// Delete an archived thread for good.
///
/// Its worktree and branch go too, or the folder it got for having no project. When that would lose
/// work that exists nowhere else, this says what and deletes nothing.
#[derive(clap::Args)]
pub struct Args {
    /// The thread's name or ID, as `ao thread list --all` shows them.
    thread: String,
    /// Delete it even when work is lost.
    #[arg(long)]
    force: bool,
}

pub fn run(args: &Args) -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    let threads = db.threads()?;
    let is_archived = |t: &Thread| t.lifecycle == Lifecycle::Archived;
    let t = archive::find(&threads, &args.thread, is_archived)?;
    if !is_archived(&t) {
        bail!(
            "\"{}\" is not archived: only archived threads can be deleted",
            t.title
        );
    }
    if t.owns_worktree && Path::new(&t.cwd).exists() && !archive::frees_worktree(&t, &threads) {
        bail!("another thread works in its worktree, {}", t.cwd);
    }
    let project = db.project_of(&t.id)?;
    // An imported session can be in another thread's folder, or below it.
    let mut others = threads.iter().filter(|o| o.id != t.id);
    let owns_folder = project.id == new::scratch_project(&db)?
        && Path::new(&t.cwd).parent() == Some(Path::new(&project.path))
        && Path::new(&t.cwd).exists()
        && !others.any(|o| Path::new(&o.cwd).starts_with(&t.cwd));
    if !args.force {
        let lost = if owns_folder {
            entries(&t.cwd)?
        } else if t.owns_worktree {
            losses(&t, &project)?
        } else {
            Vec::new()
        };
        if !lost.is_empty() {
            let mut list: String = lost
                .iter()
                .take(SHOWN)
                .map(|l| format!("\n  {l}"))
                .collect();
            if lost.len() > SHOWN {
                list += &format!("\n  and {} more", lost.len() - SHOWN);
            }
            bail!(
                "this work exists nowhere else and would be lost:{list}\n\
                 --force deletes \"{}\" anyway",
                t.title
            );
        }
    }
    if owns_folder {
        delete_folder(&t.cwd)?;
    } else {
        delete_files(&t, &project)?;
    }
    db.delete_thread(&t.id)?;
    println!("Deleted \"{}\"", t.title);
    Ok(())
}

/// What deleting a thread with a worktree would lose for good.
fn losses(t: &Thread, project: &Project) -> Result<Vec<String>> {
    let branch = t.branch.as_deref().unwrap_or("HEAD");
    if Path::new(&t.cwd).exists() {
        return git::losses(&t.cwd, branch);
    }
    let top = git::toplevel(&project.path);
    match top.and_then(|top| Some((git::archived(&top, &t.id)?, top))) {
        Some((archived, top)) => archived.losses(&top, branch),
        None => Ok(Vec::new()),
    }
}

fn delete_files(t: &Thread, project: &Project) -> Result<()> {
    let Some(top) = git::toplevel(&project.path) else {
        if t.owns_worktree && Path::new(&t.cwd).exists() {
            bail!("{} is no longer a git repository", project.path);
        }
        return Ok(());
    };
    if let (true, Some(branch)) = (t.owns_worktree, &t.branch) {
        git::remove_worktree(&top, &t.cwd)?;
        git::delete_branch(&top, branch)?;
    }
    git::forget(&top, &t.id);
    Ok(())
}

/// What is in a folder; `/` marks the folders in it.
fn entries(dir: &str) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let end = if entry.file_type()?.is_dir() { "/" } else { "" };
        names.push(format!("{}{end}", entry.file_name().to_string_lossy()));
    }
    names.sort();
    Ok(names)
}

fn delete_folder(dir: &str) -> Result<()> {
    // The agent was just told to quit and may still write a last file.
    let mut tries = 0;
    while Path::new(dir).exists() {
        match std::fs::remove_dir_all(dir) {
            Err(e) if tries == 4 => return Err(e).wrap_err_with(|| format!("deleting {dir}")),
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
            Ok(()) => {}
        }
        tries += 1;
    }
    Ok(())
}

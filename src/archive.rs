//! Archiving threads, from the sidebar or with `ao thread archive`.

use crate::{
    config,
    db::{Db, Lifecycle, Project, Status, Thread},
    git,
    hook::THREAD_VAR,
    tmux,
};
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use std::{
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

/// Stop a thread's agent and archive it. `ao thread restore` brings it back.
///
/// Its terminal is closed. A worktree that ao made is removed until the thread comes back: commits
/// and uncommitted changes are kept, files that git ignores are not.
#[derive(clap::Args)]
pub struct Args {
    /// The thread's name or ID, as `ao thread list` shows them [default: the thread this runs in].
    thread: Option<String>,
}

pub fn run(args: &Args) -> Result<()> {
    // Without tmux, an agent that still runs would look gone.
    tmux::own_pane()?;
    let db = Db::open(&config::data_dir())?;
    let threads = db.threads()?;
    let own = std::env::var(THREAD_VAR).ok();
    let t = match (&args.thread, &own) {
        (Some(wanted), _) => find(&threads, wanted, |t| t.lifecycle != Lifecycle::Archived)?,
        (None, Some(id)) => db.thread(id)?.ok_or_else(|| eyre!("the thread is gone"))?,
        (None, None) => bail!("this runs in no thread: name the one to archive"),
    };
    if t.lifecycle == Lifecycle::Archived {
        bail!("\"{}\" is archived already", t.title);
    }
    let project = db.project_of(&t.id)?;
    // This can be running in the worktree that is about to go.
    let _ = std::env::set_current_dir(&project.path);
    let frees_worktree = frees_worktree(&t, &threads);
    if frees_worktree {
        // Asked first, so the agent isn't stopped for nothing.
        toplevel(&project)?;
        git::check_archive(&t.cwd)?;
    }
    if own.as_ref() == Some(&t.id) {
        // Ending the thread ends this process too, so another one has to finish the work.
        Command::new(std::env::current_exe()?)
            .args(["thread", "archive", &t.id])
            .env_remove(THREAD_VAR)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        println!("Archiving this thread, \"{}\"", t.title);
        return Ok(());
    }
    tmux::end(&t.id)?;
    db.end_turn(&t.id, Status::Stopped, None)?;
    db.stopped(&t.id)?;
    // Written down first, as in the sidebar.
    db.archive(&t.id, t.needs_setup || frees_worktree)?;
    if frees_worktree {
        let (saved, result) = put_away_worktree(&t, &project);
        if !saved {
            undo(&db, &t)?;
        }
        result?;
    }
    println!("Archived \"{}\"", t.title);
    Ok(())
}

/// The thread with this name, or whose ID starts with it. Others are only meant when none of the
/// `likely` ones has the name.
pub fn find(threads: &[Thread], wanted: &str, likely: impl Fn(&Thread) -> bool) -> Result<Thread> {
    let name = wanted.trim().to_lowercase();
    let mut found: Vec<&Thread> = threads
        .iter()
        .filter(|t| t.title.to_lowercase() == name)
        .collect();
    if found.is_empty() && name.len() >= 4 {
        found = threads.iter().filter(|t| t.id.starts_with(&name)).collect();
    }
    if found.iter().any(|t| likely(t)) {
        found.retain(|t| likely(t));
    }
    match found[..] {
        [t] => Ok(t.clone()),
        [] => bail!("there is no thread {wanted}: `ao thread list --all` shows them"),
        _ => {
            let line = |t: &&Thread| format!("\n  {}  {}  {}", t.short_id(), t.title, t.cwd);
            let list: String = found.iter().map(line).collect();
            bail!("several threads are called {wanted}: give the ID instead{list}")
        }
    }
}

/// Whether archiving this thread removes its worktree.
pub fn frees_worktree(t: &Thread, threads: &[Thread]) -> bool {
    // An imported session can be in another thread's worktree.
    let mut others = threads.iter().filter(|o| o.id != t.id);
    t.owns_worktree
        && Path::new(&t.cwd).exists()
        && !others
            .any(|o| o.lifecycle != Lifecycle::Archived && Path::new(&o.cwd).starts_with(&t.cwd))
}

/// Fails while an archived thread's worktree is still being removed: the sidebar archives first and
/// then takes its time.
pub fn check_put_away(t: &Thread, threads: &[Thread]) -> Result<()> {
    if t.lifecycle == Lifecycle::Archived && t.needs_setup && frees_worktree(t, threads) {
        bail!("{} is still being removed: try again later", t.cwd);
    }
    Ok(())
}

/// Save a thread's worktree in the repository and remove it. Also tells whether it was saved.
pub fn put_away_worktree(t: &Thread, project: &Project) -> (bool, Result<()>) {
    let save = || {
        let top = toplevel(project)?;
        git::archive(&top, &t.cwd, &t.id)?;
        Ok(top)
    };
    match save() {
        Ok(top) => (true, git::remove_worktree(&top, &t.cwd)),
        Err(e) => (false, Err(e)),
    }
}

/// Take a thread out of the archive again, as its worktree couldn't be saved. `t` is how it was
/// before.
pub fn undo(db: &Db, t: &Thread) -> Result<()> {
    db.activate(&t.id)?;
    if !t.needs_setup {
        db.setup_done(&t.id)?;
    }
    Ok(())
}

fn toplevel(project: &Project) -> Result<String> {
    git::toplevel(&project.path)
        .ok_or_else(|| eyre!("{} is no longer a git repository", project.path))
}

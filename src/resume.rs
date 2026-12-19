//! `ao thread resume` and `ao thread restore`.

use crate::{
    archive, config,
    db::{Db, Lifecycle, Thread},
    new, tmux,
};
use color_eyre::{Result, eyre::bail};

/// Start a stopped thread's agent again, in the background.
///
/// The conversation goes on where it was. An archived thread is restored, as with `ao thread
/// restore`.
#[derive(clap::Args)]
pub struct Args {
    /// The thread's name or ID, as `ao thread list --all` shows them.
    thread: String,
}

/// Bring back an archived thread, and start its agent in the background.
///
/// The conversation goes on where it was. The thread is listed again, and gets back the worktree
/// that archiving removed, with its uncommitted changes.
#[derive(clap::Args)]
pub struct RestoreArgs {
    /// The archived thread's name or ID, as `ao thread list --all` shows them.
    thread: String,
}

pub fn run(args: &Args) -> Result<()> {
    start(&args.thread, false)
}

pub fn restore(args: &RestoreArgs) -> Result<()> {
    start(&args.thread, true)
}

fn start(wanted: &str, archived_only: bool) -> Result<()> {
    let size = tmux::own_size()?;
    let db = Db::open(&config::data_dir())?;
    let threads = db.threads()?;
    let running = tmux::agents()?;
    let runs = |t: &Thread| t.pane_id.as_ref().is_some_and(|p| running.contains(p));
    let is_archived = |t: &Thread| t.lifecycle == Lifecycle::Archived;
    let t = if archived_only {
        archive::find(&threads, wanted, is_archived)?
    } else {
        archive::find(&threads, wanted, |t| !runs(t))?
    };
    if archived_only && !is_archived(&t) {
        bail!("\"{}\" is not archived", t.title);
    }
    if runs(&t) {
        bail!("\"{}\" is already running", t.title);
    }
    archive::check_put_away(&t, &threads)?;
    new::launch(&db, &t, &size)?;
    let done = if archived_only { "Restored" } else { "Resumed" };
    println!("{done} \"{}\" in {}", t.title, t.cwd);
    Ok(())
}

//! `ao thread resume`.

use crate::{
    archive, config,
    db::{Db, Lifecycle, Thread},
    new, tmux,
};
use color_eyre::{Result, eyre::bail};

/// Start a stopped or archived thread's agent again, in the background.
///
/// The conversation goes on where it was. An archived thread is listed again, and gets back the
/// worktree that archiving removed, with its uncommitted changes.
#[derive(clap::Args)]
pub struct Args {
    /// The thread's name or ID, as `ao thread list --all` shows them.
    thread: String,
}

pub fn run(args: &Args) -> Result<()> {
    let size = tmux::own_size()?;
    let db = Db::open(&config::data_dir())?;
    let threads = db.threads()?;
    let running = tmux::agents()?;
    let runs = |t: &Thread| t.pane_id.as_ref().is_some_and(|p| running.contains(p));
    let t = archive::find(&threads, &args.thread, |t| !runs(t))?;
    if runs(&t) {
        bail!("\"{}\" is already running", t.title);
    }
    // The sidebar archives first and then takes its time to remove the files.
    if t.lifecycle == Lifecycle::Archived && t.needs_setup && archive::frees_worktree(&t, &threads)
    {
        bail!("{} is still being removed: try again later", t.cwd);
    }
    new::launch(&db, &t, &size)?;
    println!("Resumed \"{}\" in {}", t.title, t.cwd);
    Ok(())
}

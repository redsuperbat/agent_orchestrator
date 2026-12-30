//! Turning Claude in Chrome on or off for a thread, from the sidebar or with `ao thread chrome`.

use crate::{
    archive, config,
    db::{Db, Lifecycle},
    new, relocate, tmux,
};
use color_eyre::{Result, eyre::eyre};

/// Turn on Claude in Chrome for a thread, so its agent can use the browser.
///
/// An agent that runs is started again and the conversation goes on, so it has to be done with its
/// turn. A stopped one has it from when it is resumed.
#[derive(clap::Args)]
pub struct Args {
    /// The thread's name or ID, as `ao thread list` shows them.
    thread: String,
    /// Leave it to Claude's own settings again.
    #[arg(long)]
    off: bool,
}

pub fn run(args: &Args) -> Result<()> {
    let size = tmux::own_size()?;
    let db = Db::open(&config::data_dir())?;
    let t = archive::find(&db.threads()?, &args.thread, |t| {
        t.lifecycle != Lifecycle::Archived
    })?;
    let on = !args.off;
    if t.chrome == on {
        println!("{} already", describe(&t.title, on));
        return Ok(());
    }
    let running = tmux::agents()?;
    let pane = t.pane_id.as_ref().filter(|p| running.contains(p));
    relocate::check_restart(&t, pane.is_some())?;
    if let Some(pane) = pane {
        tmux::kill(pane);
        db.stopped(&t.id)?;
    }
    db.set_chrome(&t.id, on)?;
    if pane.is_some() {
        let t = db
            .thread(&t.id)?
            .ok_or_else(|| eyre!("the thread is gone"))?;
        new::launch(&db, &t, &size)?;
    }
    println!("{}", describe(&t.title, on));
    Ok(())
}

fn describe(title: &str, on: bool) -> String {
    if on {
        format!("\"{title}\" can use Chrome")
    } else {
        format!("\"{title}\" follows Claude's own settings for Chrome")
    }
}

//! `ao hook`: Claude runs this on every event, with the details on stdin.

use crate::{
    claude::{self, Event},
    config,
    db::{Db, Status, Thread},
    git,
};
use color_eyre::Result;
use std::io::Read;

/// Set in the agent's pane, so a hook knows which thread it belongs to.
pub const THREAD_VAR: &str = "AO_THREAD_ID";

/// Never fails and never prints: Claude reads the output, and a failure would show up in the
/// user's session. Problems go to a log file instead.
pub fn run() {
    if let Err(e) = try_run() {
        use std::io::Write;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(config::data_dir().join("hook.log"));
        if let Ok(mut log) = log {
            let _ = writeln!(log, "{} {e:#}", jiff::Timestamp::now());
        }
    }
}

fn try_run() -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let Ok(id) = std::env::var(THREAD_VAR) else {
        return Ok(());
    };
    let db = Db::open(&config::data_dir())?;
    let Some(thread) = db.thread(&id)? else {
        return Ok(());
    };
    // An old process can still report while its replacement starts.
    let pane = std::env::var("TMUX_PANE").ok();
    if thread.pane_id.is_some() && thread.pane_id != pane {
        return Ok(());
    }
    apply(&db, &thread, &serde_json::from_str(&input)?)
}

fn apply(db: &Db, t: &Thread, event: &Event) -> Result<()> {
    // The status is saved before the snapshot, which can take a moment.
    if event.hook_event_name == "UserPromptSubmit" && event.agent_id.is_none() {
        let turn = match claude::task_news(&event.prompt) {
            Some(news) => db.start_turn(t, &event.session_id, news, false)?,
            None => {
                let prompt = claude::without_tags(&event.prompt);
                db.start_turn(t, &event.session_id, &prompt, true)?
            }
        };
        if let Some(tree) = git::snapshot(&t.cwd) {
            git::keep(&t.cwd, &t.id, turn, "start", &tree);
            db.set_start_tree(turn, &tree)?;
        }
        return Ok(());
    }
    let Some(status) = event.status(t.status) else {
        return Ok(());
    };
    let unread = match status {
        Status::Done | Status::Failed => true,
        Status::Stopped => t.unread,
        _ => false,
    };
    db.set_status(&t.id, status, unread)?;
    // The turn itself is done, whatever still runs in the background.
    let outcome = match status {
        Status::Background => Status::Done,
        status => status,
    };
    if matches!(
        outcome,
        Status::Done | Status::Failed | Status::Interrupted | Status::Stopped
    ) {
        let message = event.last_assistant_message.as_deref();
        let turn = db.end_turn(&t.id, outcome, message)?;
        // Interrupts and exits allow little time; their diff falls back to what comes next.
        if let Some(turn) = turn
            && matches!(outcome, Status::Done | Status::Failed)
            && let Some(tree) = git::snapshot(&t.cwd)
        {
            git::keep(&t.cwd, &t.id, turn, "end", &tree);
            db.set_end_tree(turn, &tree)?;
        }
    }
    Ok(())
}

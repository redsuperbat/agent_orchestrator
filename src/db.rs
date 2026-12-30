//! Projects, threads and turns in SQLite. The UI and every hook process open it separately.

use crate::{
    follow_up::Item,
    session::{self, Session},
};
use color_eyre::{Result, eyre::bail};
use rusqlite::{
    Connection, OptionalExtension, Row, params,
    types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef},
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};

/// An enum stored as text.
macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
        pub enum $name { $(#[serde(rename = $text)] $variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl ToSql for $name {
            fn to_sql(&self, to: Assign) -> rusqlite::Result<()> {
                self.as_str().to_sql(to)
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(FromSqlError::InvalidType),
                }
            }
        }
    };
}

text_enum!(
    /// Claude Code's permission modes, by the name `--permission-mode` takes.
    Mode {
        Bypass => "bypassPermissions",
        Auto => "auto",
        AcceptEdits => "acceptEdits",
        Manual => "manual",
        Plan => "plan",
    }
);

impl Mode {
    pub const ALL: [Self; 5] = [
        Self::Bypass,
        Self::Auto,
        Self::AcceptEdits,
        Self::Manual,
        Self::Plan,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bypass => "bypass: never asks",
            Self::Auto => "auto: asks about risky actions",
            Self::AcceptEdits => "accept edits: asks before commands",
            Self::Manual => "manual: asks before edits and commands",
            Self::Plan => "plan: plans before changing anything",
        }
    }
}

text_enum!(
    /// What the thread's agent is doing.
    Status {
        Starting => "starting",
        Ready => "ready",
        Working => "working",
        // The turn is over, but something in the background will start another.
        Background => "background",
        Waiting => "waiting",
        Done => "done",
        Interrupted => "interrupted",
        Failed => "failed",
        Stopped => "stopped",
    }
);

text_enum!(
    /// Where the user has put the thread, whatever its agent is doing.
    Lifecycle {
        Active => "active",
        Snoozed => "snoozed",
        Settled => "settled",
        // Its worktree may be gone; launching it brings that back.
        Archived => "archived",
    }
);

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub path: String,
    /// Left out of the list until it is added again or gets a thread that isn't archived.
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub id: String,
    pub project_id: i64,
    pub title: String,
    /// The user named it, so it isn't named automatically.
    pub title_custom: bool,
    pub mode: Mode,
    /// Claude in Chrome is turned on for it.
    pub chrome: bool,
    /// The last Claude session that got a prompt; only those can be resumed.
    pub session_id: Option<String>,
    /// The session of the thread this one is a clone of. Claude copies it when the clone starts,
    /// but saves the copy only once that gets a prompt.
    pub forked_from: Option<String>,
    pub pane_id: Option<String>,
    pub cwd: String,
    /// The branch created for this thread's worktree.
    pub branch: Option<String>,
    pub base_ref: Option<String>,
    /// The address of the last pull request its agent worked on.
    pub pr_url: Option<String>,
    /// The labels of its pending follow-ups, which the agent hasn't been asked to take care of:
    /// `conflicts, checks failed`.
    pub follow_up: Option<String>,
    /// Follow-ups that ao started by itself since the user last had a say in the thread.
    pub auto_follow_ups: i64,
    pub owns_worktree: bool,
    /// The worktree still has to be created and set up.
    pub needs_setup: bool,
    pub initial_prompt: Option<String>,
    /// When ao is to start its agent for the first time. None once that was started.
    pub start_at: Option<i64>,
    pub status: Status,
    pub status_at: i64,
    pub unread: bool,
    pub lifecycle: Lifecycle,
    pub snooze_until: Option<i64>,
    /// When it last came back to the user, or got its prompt while the agent works on one.
    pub updated_at: i64,
}

/// The parts of the list, from top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// The agent can't go on without the user.
    Blocked,
    YourTurn,
    Working,
    /// Its agent starts later.
    Scheduled,
    Snoozed,
    Settled,
    Archived,
}

/// A turn this old says enough to name the thread after it.
const NAME_AFTER_SECS: i64 = 20;

/// Claude's trust dialog runs no hook, so a thread starting for this long probably shows it.
const STARTING_SECS: i64 = 10;

impl Thread {
    /// Enough of the ID to tell threads apart. The commands take it.
    pub fn short_id(&self) -> &str {
        &self.id[..8]
    }

    /// The session that holds its conversation: for a clone without a prompt of its own, still the
    /// one it was cloned from.
    pub fn conversation(&self) -> Option<&String> {
        self.session_id.as_ref().or(self.forked_from.as_ref())
    }

    /// The agent is doing something, or about to.
    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            Status::Working | Status::Background | Status::Waiting | Status::Starting
        )
    }

    pub fn needs_you(&self, now: i64) -> bool {
        match self.status {
            Status::Waiting => true,
            Status::Starting => now - self.status_at >= STARTING_SECS && !self.needs_setup,
            Status::Working | Status::Background => false,
            _ if self.follow_up.is_some() => true,
            Status::Done | Status::Failed => self.unread,
            _ => false,
        }
    }

    pub fn group(&self, now: i64) -> Group {
        match self.status {
            _ if self.lifecycle == Lifecycle::Archived => Group::Archived,
            _ if self.lifecycle == Lifecycle::Settled => Group::Settled,
            _ if self.lifecycle == Lifecycle::Snoozed => Group::Snoozed,
            _ if self.start_at.is_some() => Group::Scheduled,
            Status::Waiting => Group::Blocked,
            Status::Starting if self.needs_you(now) => Group::Blocked,
            Status::Working | Status::Background => Group::Working,
            // Without a prompt it will be the user's turn right away.
            Status::Starting if self.initial_prompt.is_some() => Group::Working,
            _ => Group::YourTurn,
        }
    }

    /// Order in the list: the latest first in each group, and the next to start or wake among the
    /// scheduled and snoozed.
    pub fn order(&self, now: i64) -> (Group, i64) {
        let group = self.group(now);
        let next = match group {
            Group::Scheduled => self.start_at,
            Group::Snoozed => self.snooze_until,
            _ => None,
        };
        let at = next.unwrap_or(-self.updated_at);
        (group, at)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: i64,
    pub prompt: String,
    pub last_message: Option<String>,
}

pub struct NewThread<'a> {
    pub project_id: i64,
    pub title: &'a str,
    pub mode: Mode,
    pub chrome: bool,
    pub cwd: &'a str,
    pub branch: Option<&'a str>,
    pub base_ref: Option<&'a str>,
    pub owns_worktree: bool,
    pub prompt: Option<&'a str>,
    pub start_at: Option<i64>,
}

const SCHEMA: &str = "
CREATE TABLE projects (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);
CREATE TABLE threads (
    id TEXT PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    title TEXT NOT NULL,
    title_custom INTEGER NOT NULL DEFAULT 0,
    mode TEXT NOT NULL,
    session_id TEXT,
    pane_id TEXT,
    cwd TEXT NOT NULL,
    branch TEXT,
    base_ref TEXT,
    owns_worktree INTEGER NOT NULL DEFAULT 0,
    needs_setup INTEGER NOT NULL DEFAULT 0,
    initial_prompt TEXT,
    status TEXT NOT NULL,
    status_at INTEGER NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0,
    lifecycle TEXT NOT NULL DEFAULT 'active',
    snooze_until INTEGER,
    snoozed_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE turns (
    id INTEGER PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    prompt TEXT NOT NULL,
    last_message TEXT,
    start_tree TEXT,
    end_tree TEXT,
    outcome TEXT,
    started_at INTEGER NOT NULL,
    ended_at INTEGER
);
CREATE INDEX turns_by_thread ON turns(thread_id, id);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// When each thread was last named after its conversation. The ones from before this wait for
/// their next turn, instead of all being named at once.
const NAMED_AT: &str = "
ALTER TABLE threads ADD COLUMN named_at INTEGER NOT NULL DEFAULT 0;
UPDATE threads SET named_at = unixepoch();
";

const CHROME: &str = "ALTER TABLE threads ADD COLUMN chrome INTEGER NOT NULL DEFAULT 0;";

const PR_URL: &str = "ALTER TABLE threads ADD COLUMN pr_url TEXT;";

/// The sources that reported on a thread, and what they found: pending until the agent is asked
/// to take care of it or it goes away, and kept after that so it isn't followed up again.
const FOLLOW_UPS: &str = "
CREATE TABLE follow_up_sources (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    source TEXT NOT NULL,
    PRIMARY KEY (thread_id, source)
);
CREATE TABLE follow_ups (
    id INTEGER PRIMARY KEY,
    thread_id TEXT NOT NULL,
    source TEXT NOT NULL,
    key TEXT NOT NULL,
    label TEXT NOT NULL,
    task TEXT NOT NULL,
    pending INTEGER NOT NULL,
    UNIQUE (thread_id, source, key),
    FOREIGN KEY (thread_id, source) REFERENCES follow_up_sources ON DELETE CASCADE
);
ALTER TABLE threads ADD COLUMN auto_follow_ups INTEGER NOT NULL DEFAULT 0;
";

/// The new thread prompt the user is writing for each project, until they start the thread.
const DRAFT: &str = "ALTER TABLE projects ADD COLUMN draft TEXT;";

/// Projects put away from the list. A thread that is added to one, or brought back in it, brings
/// it back too, whichever way that happens.
const PROJECT_ARCHIVED: &str = "
ALTER TABLE projects ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
CREATE TRIGGER thread_added_brings_back_its_project AFTER INSERT ON threads
WHEN NEW.lifecycle != 'archived'
BEGIN UPDATE projects SET archived = 0 WHERE id = NEW.project_id AND archived; END;
CREATE TRIGGER thread_back_brings_back_its_project AFTER UPDATE OF lifecycle ON threads
WHEN NEW.lifecycle != 'archived'
BEGIN UPDATE projects SET archived = 0 WHERE id = NEW.project_id AND archived; END;
";

const FORKED_FROM: &str = "ALTER TABLE threads ADD COLUMN forked_from TEXT;";

const START_AT: &str = "ALTER TABLE threads ADD COLUMN start_at INTEGER;";

/// One entry per schema version; append, never edit.
const MIGRATIONS: &[&str] = &[
    SCHEMA,
    NAMED_AT,
    CHROME,
    PR_URL,
    FOLLOW_UPS,
    DRAFT,
    PROJECT_ARCHIVED,
    FORKED_FROM,
    START_AT,
];

/// Follow-ups that are done with and kept, per thread and source. Older ones are of commits long
/// gone, and the like.
const DONE_KEPT: i64 = 50;

const THREAD_COLUMNS: &str = "id, project_id, title, title_custom, mode, chrome, session_id, forked_from, pane_id, cwd, \
    branch, base_ref, pr_url, auto_follow_ups, owns_worktree, needs_setup, initial_prompt, start_at, status, status_at, \
    unread, lifecycle, snooze_until, updated_at, \
    (SELECT group_concat(f.label, ', ' ORDER BY f.id) FROM follow_ups f \
     WHERE f.thread_id = threads.id AND f.pending) AS follow_up";

fn thread(row: &Row) -> rusqlite::Result<Thread> {
    Ok(Thread {
        id: row.get("id")?,
        project_id: row.get("project_id")?,
        title: row.get("title")?,
        title_custom: row.get("title_custom")?,
        mode: row.get("mode")?,
        chrome: row.get("chrome")?,
        session_id: row.get("session_id")?,
        forked_from: row.get("forked_from")?,
        pane_id: row.get("pane_id")?,
        cwd: row.get("cwd")?,
        branch: row.get("branch")?,
        base_ref: row.get("base_ref")?,
        pr_url: row.get("pr_url")?,
        follow_up: row.get("follow_up")?,
        auto_follow_ups: row.get("auto_follow_ups")?,
        owns_worktree: row.get("owns_worktree")?,
        needs_setup: row.get("needs_setup")?,
        initial_prompt: row.get("initial_prompt")?,
        start_at: row.get("start_at")?,
        status: row.get("status")?,
        status_at: row.get("status_at")?,
        unread: row.get("unread")?,
        lifecycle: row.get("lifecycle")?,
        snooze_until: row.get("snooze_until")?,
        updated_at: row.get("updated_at")?,
    })
}

fn project(r: &rusqlite::Row) -> rusqlite::Result<Project> {
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        path: r.get(2)?,
        archived: r.get(3)?,
    })
}

pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

pub struct Db(Connection);

impl Db {
    /// Open the database, creating it readable by the user only: it holds prompts.
    pub fn open(dir: &Path) -> Result<Self> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::create_dir_all(dir)?;
        let path = dir.join("state.db");
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "wal")?;
        Self::init(db)
    }

    fn init(mut db: Connection) -> Result<Self> {
        db.pragma_update(None, "foreign_keys", true)?;
        let version =
            |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
        if version(&db)? != MIGRATIONS.len() as i64 {
            // Check again inside the transaction: another process may be migrating too.
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let done = version(&tx)? as usize;
            if done > MIGRATIONS.len() {
                bail!("the database was made by a newer version of ao");
            }
            for sql in &MIGRATIONS[done..] {
                tx.execute_batch(sql)?;
            }
            tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
            tx.commit()?;
        }
        Ok(Self(db))
    }

    /// Changes whenever another process writes to the database.
    pub fn version(&self) -> Result<i64> {
        Ok(self
            .0
            .pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    // Projects

    /// Archived ones too.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let mut q = self.0.prepare_cached(
            "SELECT id, name, path, archived FROM projects ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = q.query_map([], project)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Add a project, or return the one already at this path, brought back if it was archived.
    pub fn add_project(&self, name: &str, path: &str) -> Result<i64> {
        self.0.execute(
            "INSERT INTO projects (name, path, created_at) VALUES (?, ?, ?) \
             ON CONFLICT (path) DO UPDATE SET archived = 0 WHERE archived",
            params![name, path, now()],
        )?;
        Ok(self
            .0
            .query_row("SELECT id FROM projects WHERE path = ?", [path], |r| {
                r.get(0)
            })?)
    }

    /// The new thread prompt left unstarted in the project, or empty.
    pub fn draft(&self, project_id: i64) -> Result<String> {
        let draft: Option<Option<String>> = self
            .0
            .query_row(
                "SELECT draft FROM projects WHERE id = ?",
                [project_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(draft.flatten().unwrap_or_default())
    }

    /// Keep the prompt for later; an empty one is forgotten.
    pub fn set_draft(&self, project_id: i64, draft: &str) -> Result<()> {
        let draft = Some(draft).filter(|d| !d.trim().is_empty());
        self.0.execute(
            "UPDATE projects SET draft = ? WHERE id = ?",
            params![draft, project_id],
        )?;
        Ok(())
    }

    pub fn archive_project(&self, id: i64) -> Result<()> {
        self.0
            .execute("UPDATE projects SET archived = 1 WHERE id = ?", [id])?;
        Ok(())
    }

    // Threads

    /// Newest first.
    pub fn threads(&self) -> Result<Vec<Thread>> {
        let mut q = self.0.prepare_cached(&format!(
            "SELECT {THREAD_COLUMNS} FROM threads ORDER BY rowid DESC"
        ))?;
        let rows = q.query_map([], thread)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn thread(&self, id: &str) -> Result<Option<Thread>> {
        Ok(self
            .0
            .prepare_cached(&format!(
                "SELECT {THREAD_COLUMNS} FROM threads WHERE id = ?"
            ))?
            .query_row([id], thread)
            .optional()?)
    }

    pub fn project_of(&self, thread_id: &str) -> Result<Project> {
        Ok(self.0.query_row(
            "SELECT p.id, p.name, p.path, p.archived FROM projects p \
             JOIN threads t ON t.project_id = p.id WHERE t.id = ?",
            [thread_id],
            project,
        )?)
    }

    pub fn add_thread(&self, t: &NewThread) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now();
        self.0.execute(
            "INSERT INTO threads (id, project_id, title, mode, cwd, branch, base_ref, owns_worktree, \
             needs_setup, initial_prompt, status, status_at, created_at, updated_at, chrome, \
             start_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, 'stopped', ?10, ?10, ?10, ?11, ?12)",
            params![
                id,
                t.project_id,
                t.title,
                t.mode,
                t.cwd,
                t.branch,
                t.base_ref,
                t.owns_worktree,
                t.prompt,
                now,
                t.chrome,
                t.start_at
            ],
        )?;
        Ok(id)
    }

    /// Add a stopped thread that continues a session Claude already has.
    pub fn import_thread(
        &self,
        project_id: i64,
        mode: Mode,
        s: &Session,
        turns: &[session::Turn],
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO threads (id, project_id, title, title_custom, mode, session_id, cwd, status, \
             status_at, created_at, updated_at, named_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'stopped', ?8, ?9, ?8, ?9)",
            params![
                id,
                project_id,
                s.title,
                s.title_custom,
                mode,
                s.id,
                s.cwd,
                s.updated_at,
                now()
            ],
        )?;
        for t in turns {
            tx.execute(
                "INSERT INTO turns (thread_id, prompt, last_message, outcome, started_at, ended_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    id,
                    t.prompt,
                    t.last_message,
                    Status::Done,
                    t.started_at,
                    t.ended_at
                ],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Add a stopped copy of a thread, with its prompts and answers so far, that continues a copy
    /// of its conversation. It works in the same folder, but a worktree there stays the
    /// original's.
    pub fn clone_thread(&self, t: &Thread) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now();
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO threads (id, project_id, title, title_custom, mode, chrome, forked_from, \
             cwd, branch, pr_url, status, status_at, created_at, updated_at, named_at) \
             SELECT ?1, project_id, title || ' (copy)', title_custom, mode, chrome, \
             coalesce(session_id, forked_from), cwd, branch, pr_url, 'stopped', ?2, ?2, ?2, ?2 \
             FROM threads WHERE id = ?3",
            params![id, now, t.id],
        )?;
        // A turn that still runs goes on in the original only.
        tx.execute(
            "INSERT INTO turns (thread_id, prompt, last_message, start_tree, end_tree, outcome, \
             started_at, ended_at) \
             SELECT ?1, prompt, last_message, start_tree, end_tree, \
             iif(ended_at IS NULL, 'interrupted', outcome), started_at, coalesce(ended_at, ?2) \
             FROM turns WHERE thread_id = ?3 ORDER BY id",
            params![id, now, t.id],
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn delete_thread(&self, id: &str) -> Result<()> {
        self.0.execute("DELETE FROM threads WHERE id = ?", [id])?;
        Ok(())
    }

    pub fn rename(&self, id: &str, title: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET title = ?, title_custom = 1 WHERE id = ?",
            [title, id],
        )?;
        Ok(())
    }

    /// Name a thread after its conversation, unless it got another name since `t` was read.
    pub fn set_generated_title(&self, t: &Thread, title: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET title = ?, title_custom = 0 \
             WHERE id = ? AND title = ? AND title_custom = ?",
            params![title, t.id, t.title, t.title_custom],
        )?;
        Ok(())
    }

    pub fn naming(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET named_at = ? WHERE id = ?",
            params![now(), id],
        )?;
        Ok(())
    }

    /// A thread whose name may be out of date: its last turn ended after it was named, or started
    /// after that and has been running for a while. Leaves out those the user named.
    pub fn next_to_name(&self) -> Result<Option<String>> {
        Ok(self
            .0
            .prepare_cached(
                "SELECT t.id FROM threads t JOIN turns u \
                 ON u.id = (SELECT max(id) FROM turns WHERE thread_id = t.id) \
                 WHERE NOT t.title_custom AND t.lifecycle NOT IN ('settled', 'archived') \
                 AND CASE WHEN u.ended_at IS NULL \
                 THEN u.started_at <= ?1 - ?2 \
                 AND t.named_at <= u.started_at \
                 ELSE t.named_at < u.ended_at END \
                 ORDER BY t.named_at LIMIT 1",
            )?
            .query_row(params![now(), NAME_AFTER_SECS], |r| r.get(0))
            .optional()?)
    }

    /// The agent is about to start; its pane isn't known yet. A scheduled one no longer waits for
    /// its time.
    pub fn launching(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET pane_id = NULL, status = 'starting', status_at = ?1, unread = 0, \
             updated_at = CASE lifecycle WHEN 'active' THEN updated_at ELSE ?1 END, \
             lifecycle = 'active', snooze_until = NULL, start_at = NULL WHERE id = ?2",
            params![now(), id],
        )?;
        Ok(())
    }

    pub fn set_pane(&self, id: &str, pane: &str) -> Result<()> {
        self.0
            .execute("UPDATE threads SET pane_id = ? WHERE id = ?", [pane, id])?;
        Ok(())
    }

    pub fn stopped(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET pane_id = NULL, status = 'stopped', status_at = ?1, \
             updated_at = CASE WHEN status IN ('working', 'background') THEN ?1 \
             ELSE updated_at END WHERE id = ?2",
            params![now(), id],
        )?;
        Ok(())
    }

    /// Returns whether it is another one than before.
    pub fn set_pr(&self, id: &str, url: &str) -> Result<bool> {
        let changed = self.0.execute(
            "UPDATE threads SET pr_url = ?1 WHERE id = ?2 AND pr_url IS NOT ?1",
            [url, id],
        )?;
        Ok(changed > 0)
    }

    // Follow-ups

    /// Note all that a source finds for the thread now. New items are pending, and bring the
    /// thread back to the user, also from snoozed or settled. What the source found the first
    /// time counts as old, and pending items it no longer finds were taken care of. Returns
    /// whether anything was new.
    pub fn report_follow_ups(&self, id: &str, source: &str, items: &[Item]) -> Result<bool> {
        let tx = self.0.unchecked_transaction()?;
        let first = tx.execute(
            "INSERT INTO follow_up_sources (thread_id, source) VALUES (?, ?) \
             ON CONFLICT DO NOTHING",
            [id, source],
        )? > 0;
        let pending: Vec<String> = tx
            .prepare_cached(
                "SELECT key FROM follow_ups WHERE thread_id = ? AND source = ? AND pending",
            )?
            .query_map([id, source], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for key in pending
            .iter()
            .filter(|k| !items.iter().any(|i| i.key == **k))
        {
            tx.execute(
                "UPDATE follow_ups SET pending = 0 WHERE thread_id = ? AND source = ? AND key = ?",
                [id, source, key],
            )?;
        }
        let mut raised = false;
        for item in items {
            raised |= tx.execute(
                "INSERT INTO follow_ups (thread_id, source, key, label, task, pending) \
                 VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                params![id, source, item.key, item.label, item.task, !first],
            )? > 0
                && !first;
        }
        tx.execute(
            "DELETE FROM follow_ups WHERE thread_id = ?1 AND source = ?2 AND NOT pending \
             AND id NOT IN (SELECT id FROM follow_ups WHERE thread_id = ?1 AND source = ?2 \
             AND NOT pending ORDER BY id DESC LIMIT ?3)",
            params![id, source, DONE_KEPT],
        )?;
        if raised {
            tx.execute(
                "UPDATE threads SET \
                 updated_at = iif(status IN ('working', 'background'), updated_at, ?1), \
                 snooze_until = iif(lifecycle IN ('snoozed', 'settled'), NULL, snooze_until), \
                 lifecycle = iif(lifecycle IN ('snoozed', 'settled'), 'active', lifecycle) \
                 WHERE id = ?2",
                params![now(), id],
            )?;
        }
        tx.commit()?;
        Ok(raised)
    }

    /// Forget what a source found, such as when the thread moved on to another pull request: the
    /// next report counts as its first.
    pub fn forget_follow_ups(&self, id: &str, source: &str) -> Result<()> {
        self.0.execute(
            "DELETE FROM follow_up_sources WHERE thread_id = ? AND source = ?",
            [id, source],
        )?;
        Ok(())
    }

    /// The tasks of the pending follow-ups, in the order they turned up.
    pub fn follow_up_tasks(&self, id: &str) -> Result<Vec<String>> {
        let mut q = self.0.prepare_cached(
            "SELECT task FROM follow_ups WHERE thread_id = ? AND pending ORDER BY id",
        )?;
        let rows = q.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The agent is to get this prompt from ao: it starts with it, unless it reports it before.
    pub fn expect_prompt(&self, id: &str, prompt: Option<&str>) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET initial_prompt = ? WHERE id = ?",
            params![prompt, id],
        )?;
        Ok(())
    }

    /// The agent was asked to take care of the pending follow-ups. `auto` says that ao asked by
    /// itself, not the user.
    pub fn followed_up(&self, id: &str, auto: bool) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET auto_follow_ups = iif(?, auto_follow_ups + 1, 0) WHERE id = ?",
            params![auto, id],
        )?;
        self.done_following_up(id)
    }

    /// Leave the pending follow-ups to the user: they took over.
    fn done_following_up(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE follow_ups SET pending = 0 WHERE thread_id = ? AND pending",
            [id],
        )?;
        Ok(())
    }

    /// The thread works in this folder from now on, which isn't a worktree of its own. That brings
    /// back the project, if it was archived.
    pub fn relocate(&self, id: &str, project_id: i64, cwd: &str) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "UPDATE threads SET project_id = ?, cwd = ?, branch = NULL, base_ref = NULL, \
             owns_worktree = 0, needs_setup = 0 WHERE id = ?",
            params![project_id, cwd, id],
        )?;
        tx.execute(
            "UPDATE projects SET archived = 0 WHERE id = ? AND archived",
            [project_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Whether the agent gets Claude in Chrome when it starts from now on.
    pub fn set_chrome(&self, id: &str, on: bool) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET chrome = ? WHERE id = ?",
            params![on, id],
        )?;
        Ok(())
    }

    pub fn setup_done(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET needs_setup = 0, status_at = ? WHERE id = ?",
            params![now(), id],
        )?;
        Ok(())
    }

    pub fn set_status(&self, id: &str, status: Status, unread: bool) -> Result<()> {
        // Going on after an approval, or closing an agent that was done, doesn't bring it back.
        self.0.execute(
            "UPDATE threads SET status = ?1, status_at = ?2, unread = ?3, \
             updated_at = CASE WHEN ?1 IN ('waiting', 'done', 'failed', 'interrupted') \
             OR (?1 = 'stopped' AND status IN ('working', 'background')) THEN ?2 \
             ELSE updated_at END WHERE id = ?4",
            params![status, now(), unread, id],
        )?;
        Ok(())
    }

    pub fn mark_read(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET unread = 0 WHERE id = ? AND unread",
            [id],
        )?;
        Ok(())
    }

    pub fn settle(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET lifecycle = 'settled', snooze_until = NULL, unread = 0, \
             updated_at = ? WHERE id = ?",
            params![now(), id],
        )?;
        self.done_following_up(id)
    }

    /// `needs_setup` is whether its worktree has to be made again when it comes back. A scheduled
    /// thread won't start by itself anymore.
    pub fn archive(&self, id: &str, needs_setup: bool) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET lifecycle = 'archived', snooze_until = NULL, start_at = NULL, unread = 0, \
             needs_setup = ?, updated_at = ? WHERE id = ?",
            params![needs_setup, now(), id],
        )?;
        Ok(())
    }

    pub fn snooze(&self, id: &str, until: i64) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET lifecycle = 'snoozed', snooze_until = ?, snoozed_at = ?, unread = 0 \
             WHERE id = ?",
            params![until, now(), id],
        )?;
        Ok(())
    }

    pub fn activate(&self, id: &str) -> Result<()> {
        self.0.execute(
            "UPDATE threads SET lifecycle = 'active', snooze_until = NULL, updated_at = ? \
             WHERE id = ?",
            params![now(), id],
        )?;
        Ok(())
    }

    /// Wake snoozed threads whose time is up, or that came to need the user since.
    pub fn wake(&self, now: i64) -> Result<usize> {
        Ok(self.0.execute(
            "UPDATE threads SET lifecycle = 'active', snooze_until = NULL, updated_at = ?1 \
             WHERE lifecycle = 'snoozed' \
             AND (snooze_until <= ?1 OR unread OR (status = 'waiting' AND status_at > snoozed_at))",
            [now],
        )?)
    }

    /// Threads with a prompt containing `text`.
    pub fn search_prompts(&self, text: &str) -> Result<HashSet<String>> {
        let escaped = text
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let mut q = self.0.prepare_cached(
            "SELECT DISTINCT thread_id FROM turns WHERE prompt LIKE ? ESCAPE '\\'",
        )?;
        let rows = q.query_map([format!("%{escaped}%")], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The prompts of each archived thread, one after the other.
    pub fn archived_prompts(&self) -> Result<HashMap<String, String>> {
        let mut q = self.0.prepare_cached(
            "SELECT thread_id, group_concat(prompt, char(10)) FROM turns \
             JOIN threads t ON t.id = thread_id WHERE t.lifecycle = 'archived' GROUP BY thread_id",
        )?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // Turns

    /// A prompt was sent: the session can be resumed from now on. One from the user ends the
    /// pending follow-ups: they took over. Only the one ao gave the agent may be its own, and can
    /// still be queued when a background task starts a turn.
    pub fn start_turn(
        &self,
        t: &Thread,
        session_id: &str,
        prompt: &str,
        by_user: bool,
    ) -> Result<()> {
        let now = now();
        let title = (!t.title_custom)
            .then(|| title_from(prompt))
            .flatten()
            .filter(|_| self.turn_count(&t.id).is_ok_and(|n| n == 0));
        self.0.execute(
            "UPDATE threads SET session_id = ?1, \
             initial_prompt = iif(?5, NULL, initial_prompt), status = 'working', \
             status_at = ?2, updated_at = iif(?5, ?2, updated_at), unread = 0, \
             auto_follow_ups = iif(?5 AND initial_prompt IS NOT ?6, 0, auto_follow_ups), \
             title = coalesce(?3, title) WHERE id = ?4",
            params![session_id, now, title, t.id, by_user, prompt],
        )?;
        self.0.execute(
            "INSERT INTO turns (thread_id, prompt, started_at) VALUES (?, ?, ?)",
            params![t.id, prompt, now],
        )?;
        if by_user {
            self.done_following_up(&t.id)?;
        }
        Ok(())
    }

    fn turn_count(&self, thread_id: &str) -> Result<i64> {
        Ok(self.0.query_row(
            "SELECT count(*) FROM turns WHERE thread_id = ?",
            [thread_id],
            |r| r.get(0),
        )?)
    }

    /// Close the running turn, if there is one.
    pub fn end_turn(&self, thread_id: &str, outcome: Status, message: Option<&str>) -> Result<()> {
        self.0.execute(
            "UPDATE turns SET outcome = ?, last_message = ?, ended_at = ? WHERE ended_at IS NULL \
             AND id = (SELECT max(id) FROM turns WHERE thread_id = ?)",
            params![outcome, message, now(), thread_id],
        )?;
        Ok(())
    }

    /// Oldest first.
    pub fn turns(&self, thread_id: &str) -> Result<Vec<Turn>> {
        let mut q = self.0.prepare_cached(
            "SELECT id, prompt, last_message FROM turns WHERE thread_id = ? \
             ORDER BY id",
        )?;
        let rows = q.query_map([thread_id], |r| {
            Ok(Turn {
                id: r.get(0)?,
                prompt: r.get(1)?,
                last_message: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // What the sidebar has selected, for the card beside it

    pub fn set_selected(&self, thread_id: Option<&str>) -> Result<()> {
        self.0.execute(
            "INSERT INTO meta (key, value) VALUES ('selected', ?) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [thread_id.unwrap_or_default()],
        )?;
        Ok(())
    }

    pub fn selected(&self) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row("SELECT value FROM meta WHERE key = 'selected'", [], |r| {
                r.get(0)
            })
            .optional()?
            .filter(|id: &String| !id.is_empty()))
    }
}

/// A thread title from its first prompt, or None for commands and generated prompts.
pub fn title_from(prompt: &str) -> Option<String> {
    let line = prompt.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.starts_with(['/', '<', '!']) {
        return None;
    }
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    Some(title)
}

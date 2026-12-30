//! The sidebar's state, and what its keys do.

use crate::{
    archive, claude, clipboard,
    config::{self, Config},
    db::{self, Db, Lifecycle, Mode, Project, Status, Thread},
    follow_up, fuzzy, git,
    new::{self, New, Worktree},
    pr, relocate, repos, schedule,
    session::{self, Session},
    slash,
    tmux::{self, Screen},
    ui,
    vim::{self, Vim},
};
use color_eyre::{
    Result,
    eyre::{Context, bail, eyre},
};
use ratatui::{
    DefaultTerminal,
    crossterm::{
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
            MouseEventKind,
        },
        execute,
    },
};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant, SystemTime},
};

const TICK: Duration = Duration::from_millis(100);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How often GitHub is asked about the pull requests.
const PR_INTERVAL: Duration = Duration::from_secs(30);
const NOTICE_TIME: Duration = Duration::from_secs(6);
/// Follow-ups ao starts by itself in a row, before it leaves the next one to the user. Each fix
/// can make another commit that fails again.
const AUTO_FOLLOW_UPS: i64 = 3;
/// Lines the list moves for each step of the mouse wheel.
const WHEEL: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub enum Sel {
    Project(i64),
    Thread(String),
}

/// A line in the list, by index into `projects` or `threads`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row {
    Thread(usize),
    /// Only projects without visible threads have a line, below all threads.
    Project(usize),
}

pub enum Modal {
    Help,
    Search(TextArea<'static>),
    Rename(TextArea<'static>),
    AddProject(Box<Folders>),
    Move(Box<Move>),
    Snooze,
    Copy(Box<CopyList>),
    NewThread(Box<Form>),
    Import(Box<Import>),
    Archive(Box<Archive>),
    ArchiveProject(Project),
    Unarchive(Box<Unarchive>),
}

impl Modal {
    /// Whether it takes the whole window instead of fitting in the sidebar.
    fn is_wide(&self) -> bool {
        !matches!(self, Self::Search(_) | Self::Rename(_) | Self::Snooze)
    }
}

pub struct Archive {
    pub thread: Thread,
    /// Its worktree is removed until it comes back.
    pub frees_worktree: bool,
}

/// What there is to copy about the selected thread or project.
pub struct CopyList {
    /// Labels and texts.
    options: Vec<(&'static str, String)>,
    /// What each of them is found by.
    texts: Vec<fuzzy::Text>,
    pub filter: TextArea<'static>,
    /// The options that match the filter, best first.
    found: Vec<usize>,
    /// The selected one, among those.
    pub at: usize,
}

impl CopyList {
    pub fn matches(&self) -> impl Iterator<Item = &(&'static str, String)> {
        self.found.iter().map(|i| &self.options[*i])
    }

    fn search(&mut self) {
        self.found = fuzzy::search(&self.texts, &text(&self.filter));
        self.at = 0;
    }
}

/// Where to move a thread.
pub struct Move {
    pub thread: Thread,
    pub folders: Folders,
}

/// Folders to pick one from, for a new project or to move a thread to.
pub struct Folders {
    pub filter: TextArea<'static>,
    /// The likely ones first, then the git repositories found, by path.
    repos: Vec<String>,
    /// What each of them is found by.
    texts: Vec<fuzzy::Text>,
    /// Still looking for more.
    pub loading: bool,
    /// The ones that match the filter, best first.
    found: Vec<usize>,
    /// The selected one, among those.
    pub at: usize,
}

impl Folders {
    fn new(repos: Vec<String>) -> Self {
        let mut add = Self {
            filter: input(""),
            repos: Vec::new(),
            texts: Vec::new(),
            loading: true,
            found: Vec::new(),
            at: 0,
        };
        add.extend(repos);
        add
    }

    pub fn matches(&self) -> impl Iterator<Item = &String> {
        self.found.iter().map(|i| &self.repos[*i])
    }

    /// The folder that is typed in, which doesn't have to be a repository, or else the selected
    /// one.
    fn chosen(&self) -> Result<String> {
        let typed = text(&self.filter);
        if typed.starts_with(['/', '~', '.'])
            && let Ok(dir) = relocate::folder(&typed)
        {
            return Ok(dir);
        }
        match self.matches().nth(self.at) {
            Some(repo) => Ok(repo.clone()),
            None if self.filter.is_empty() => bail!("there are no repositories"),
            None => bail!("nothing matches, and there is no such folder"),
        }
    }

    fn search(&mut self) {
        self.found = fuzzy::search(&self.texts, &text(&self.filter));
        self.at = 0;
    }

    /// Add these to the list, keeping the selection.
    fn extend(&mut self, repos: Vec<String>) {
        let selected = self.matches().nth(self.at).cloned();
        let new: Vec<String> = repos
            .into_iter()
            .filter(|r| !self.repos.contains(r))
            .collect();
        for repo in new {
            // Paths have almost any letters in them.
            let name = Path::new(&repo).file_name().unwrap_or_default();
            let text = fuzzy::Text::new(&name.to_string_lossy(), &repos::short(&repo));
            self.texts.push(text);
            self.repos.push(repo);
        }
        self.search();
        let at = self.matches().position(|r| Some(r) == selected.as_ref());
        self.at = at.unwrap_or(0);
    }
}

/// The list of archived threads to bring one back from.
pub struct Unarchive {
    /// The latest first.
    threads: Vec<Thread>,
    /// What each of them is found by.
    texts: Vec<fuzzy::Text>,
    pub filter: TextArea<'static>,
    /// The threads that match the filter, best first.
    found: Vec<usize>,
    /// The selected one, among those.
    pub at: usize,
}

impl Unarchive {
    pub fn matches(&self) -> impl Iterator<Item = &Thread> {
        self.found.iter().map(|i| &self.threads[*i])
    }

    fn search(&mut self) {
        self.found = fuzzy::search(&self.texts, &text(&self.filter));
        self.at = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Prompt,
    Project,
    Mode,
    Place,
    Branch,
    Base,
    Start,
    Chrome,
}

pub struct Form {
    pub field: Field,
    pub project: usize,
    pub mode: Mode,
    /// None when the project isn't a git repository.
    pub worktree: Option<bool>,
    pub chrome: bool,
    pub prompt: TextArea<'static>,
    /// Vim's modes, for the prompt.
    pub vim: Vim,
    pub branch: TextArea<'static>,
    pub base: TextArea<'static>,
    /// When to start; empty for now.
    pub start: TextArea<'static>,
    pub error: Option<String>,
    /// The project the prompt is kept in as a draft, and the prompt as kept.
    kept: (i64, String),
    /// The skills and commands the project's sessions can run, and what they are found by.
    commands: Vec<slash::Command>,
    texts: Vec<fuzzy::Text>,
    /// The command chosen in the menu, and what was typed when it was.
    picked: (String, usize),
}

impl Form {
    pub fn fields(&self) -> Vec<Field> {
        let mut fields = vec![Field::Prompt, Field::Project, Field::Mode];
        if let Some(worktree) = self.worktree {
            fields.push(Field::Place);
            if worktree {
                fields.extend([Field::Branch, Field::Base]);
            }
        }
        fields.extend([Field::Start, Field::Chrome]);
        fields
    }

    fn step(&mut self, by: isize) {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        self.field = fields[step(at, by, fields.len())];
    }

    fn set_project(&mut self, index: usize, projects: &[Project]) {
        self.project = index;
        let path = &projects[index].path;
        let base = git::toplevel(path).map(|_| new::base(path));
        self.worktree = base.is_some().then(|| self.worktree.unwrap_or(false));
        self.base = input(&base.unwrap_or_default());
        self.commands = slash::find(Path::new(path));
        let texts = self
            .commands
            .iter()
            .map(|c| fuzzy::Text::new(&c.name, &c.about));
        self.texts = texts.collect();
    }

    /// What follows the `/` at the start of the prompt, as Claude Code would offer to complete it:
    /// while typing in that word.
    fn typed_command(&self) -> Option<String> {
        if self.field != Field::Prompt || self.vim.mode != vim::Mode::Insert {
            return None;
        }
        let cursor = self.prompt.cursor();
        let (row, col) = (cursor.0, cursor.1);
        let typed: String = self.prompt.lines()[0].chars().take(col).collect();
        let word = typed.strip_prefix('/').filter(|_| row == 0)?;
        (!word.contains(char::is_whitespace)).then(|| word.to_string())
    }

    /// The skills and commands that match what is typed after the `/`, best first, and the chosen
    /// one among them. None when there is no menu to show.
    pub fn menu(&self) -> Option<(Vec<&slash::Command>, usize)> {
        let typed = self.typed_command()?;
        let found = fuzzy::search(&self.texts, &typed);
        let last = found.len().checked_sub(1)?;
        let at = if self.picked.0 == typed {
            self.picked.1.min(last)
        } else {
            0
        };
        Some((found.iter().map(|i| &self.commands[*i]).collect(), at))
    }

    /// Put the command in place of the word at the start of the prompt.
    fn complete(&mut self, name: &str) {
        let line = &self.prompt.lines()[0];
        let word = line.find(char::is_whitespace).unwrap_or(line.len());
        let (chars, spaced) = (line[..word].chars().count(), word < line.len());
        self.prompt.move_cursor(CursorMove::Jump(0, 0));
        self.prompt.delete_str(chars);
        self.prompt.insert_str(format!("/{name}"));
        if spaced {
            self.prompt.move_cursor(CursorMove::Forward);
        } else {
            self.prompt.insert_char(' ');
        }
    }
}

/// The list of Claude sessions to import one from.
pub struct Import {
    pub project: Project,
    pub filter: TextArea<'static>,
    pub load: Load<Session>,
    /// The selected one, among those that match the filter.
    pub at: usize,
}

impl Import {
    pub fn matches(&self) -> Vec<&Session> {
        let Load::Ready(sessions) = &self.load else {
            return Vec::new();
        };
        let wanted = text(&self.filter).to_lowercase();
        let has = |s: &str| s.to_lowercase().contains(&wanted);
        let sessions = sessions.iter();
        sessions.filter(|s| has(&s.title) || has(&s.cwd)).collect()
    }
}

pub enum Load<T> {
    Loading,
    Failed(String),
    Ready(Vec<T>),
}

impl<T> From<Result<Vec<T>>> for Load<T> {
    fn from(result: Result<Vec<T>>) -> Self {
        match result {
            Ok(items) => Self::Ready(items),
            Err(e) => Self::Failed(format!("{e:#}")),
        }
    }
}

/// Results from work done in the background.
enum Job {
    Repos(Vec<String>),
    Sessions {
        project: i64,
        result: Result<Vec<Session>>,
    },
    Archived {
        /// As it was before.
        thread: Box<Thread>,
        /// Whether its worktree can be brought back.
        saved: bool,
        result: Result<()>,
    },
    Named {
        /// As it was when asked.
        thread: Box<Thread>,
        result: Result<String>,
    },
    PullRequests {
        watch: pr::Watch,
        found: Vec<pr::Found>,
    },
    PrStates {
        standings: HashMap<String, pr::Standing>,
        result: Result<()>,
    },
    /// The browser was asked to show a page.
    Opened(Result<()>),
}

pub struct Notice {
    pub text: String,
    pub error: bool,
    at: Instant,
}

pub struct App {
    db: Db,
    cfg: Config,
    /// When the config file last changed, as of the last look. None when there is none.
    cfg_changed: Option<SystemTime>,
    screen: Screen,
    /// The ones that aren't archived.
    pub projects: Vec<Project>,
    /// The built-in project that holds the threads without one. It is always last in `projects`.
    scratch: i64,
    /// Only for the names of their archived threads.
    archived_projects: Vec<Project>,
    pub threads: Vec<Thread>,
    pub selected: Option<Sel>,
    /// List snoozed and settled threads too. Archived ones are never listed.
    pub show_all: bool,
    /// What is searched for, and the threads whose prompts match.
    pub filter: Option<(String, HashSet<String>)>,
    /// The list's first line on screen, as of the last draw.
    pub top: usize,
    /// The wheel moved the list, so the selected line may be off screen.
    pub scrolled: bool,
    /// What is on each line of the screen, as of the last draw.
    pub lines: Vec<Option<Sel>>,
    pub modal: Option<Modal>,
    pub notice: Option<Notice>,
    /// Threads Claude is thinking of a name for.
    pub naming: HashSet<String>,
    /// None while it looks for pull requests in the background.
    watch: Option<pr::Watch>,
    /// How the pull requests stood when last asked, by address.
    pub pr_states: HashMap<String, pr::State>,
    /// When that was last asked.
    prs_asked: Option<Instant>,
    asking_prs: bool,
    /// The user knows that asking fails.
    prs_failed: bool,
    jobs: (Sender<Job>, Receiver<Job>),
    /// Someone is looking at our window.
    viewed: bool,
    /// Threads that needed the user at the last look, to ring once for each.
    needing: HashSet<String>,
    /// Threads whose agent gets its follow-ups as soon as it can take a prompt.
    held: HashSet<String>,
    quit: bool,
}

impl App {
    pub fn new(db: Db, cfg: Config, screen: Screen) -> Result<Self> {
        let selected = db.selected()?.map(Sel::Thread);
        let scratch = new::scratch_project(&db)?;
        let mut app = Self {
            db,
            cfg,
            cfg_changed: config_changed(),
            screen,
            projects: Vec::new(),
            scratch,
            archived_projects: Vec::new(),
            threads: Vec::new(),
            selected,
            show_all: false,
            filter: None,
            top: 0,
            scrolled: false,
            lines: Vec::new(),
            modal: None,
            notice: None,
            naming: HashSet::new(),
            watch: Some(pr::Watch::default()),
            pr_states: HashMap::new(),
            prs_asked: None,
            asking_prs: false,
            prs_failed: false,
            jobs: mpsc::channel(),
            viewed: true,
            needing: HashSet::new(),
            held: HashSet::new(),
            quit: false,
        };
        app.poll()?;
        app.start_stopped()?;
        app.needing = app.needing_now();
        Ok(app)
    }

    /// Start every agent that isn't running, unless its thread is archived or scheduled: after the
    /// tmux server restarted, none are.
    fn start_stopped(&mut self) -> Result<()> {
        let stopped: Vec<Thread> = self
            .threads
            .iter()
            .filter(|t| t.lifecycle != Lifecycle::Archived && t.pane_id.is_none())
            .filter(|t| t.start_at.is_none())
            .cloned()
            .collect();
        self.start_all(&stopped)
    }

    /// Start the scheduled threads whose time has come, also when that was while ao was closed.
    fn start_due(&mut self) -> Result<()> {
        let now = db::now();
        let is_due = |t: &&Thread| t.start_at.is_some_and(|at| at <= now);
        let due: Vec<Thread> = self.threads.iter().filter(is_due).cloned().collect();
        if due.is_empty() {
            return Ok(());
        }
        self.start_all(&due)
    }

    /// Start these threads' agents, whichever is selected.
    fn start_all(&mut self, threads: &[Thread]) -> Result<()> {
        let size = self.screen.agent_size()?;
        let failed: Vec<String> = threads
            .iter()
            .filter_map(|t| new::launch(&self.db, t, &size).err().map(|e| (t, e)))
            .map(|(t, e)| format!("could not start \"{}\": {e:#}", t.title))
            .collect();
        self.refresh()?;
        if !failed.is_empty() {
            self.fail(&eyre!("{}", failed.join("; ")));
        }
        Ok(())
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
        let result = self.main_loop(terminal);
        execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        )?;
        result
    }

    fn main_loop(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let mut polled = Instant::now();
        let mut version = self.db.version()?;
        while !self.quit {
            terminal.draw(|f| ui::draw(f, self))?;
            // One draw per batch of input, so holding a key down doesn't lag behind.
            let mut wait = TICK;
            while event::poll(wait)? {
                wait = Duration::ZERO;
                let event = event::read()?;
                if let Err(e) = self.handle(event) {
                    self.fail(&e);
                }
            }
            while let Ok(job) = self.jobs.1.try_recv() {
                if let Err(e) = self.finish(job) {
                    self.fail(&e);
                }
            }
            let now = self.db.version()?;
            if now != version || polled.elapsed() >= POLL_INTERVAL {
                version = now;
                polled = Instant::now();
                if let Err(e) = self.poll() {
                    self.fail(&e);
                }
            }
            if self
                .notice
                .as_ref()
                .is_some_and(|n| n.at.elapsed() > NOTICE_TIME)
            {
                self.notice = None;
            }
        }
        Ok(())
    }

    pub fn close(&mut self) {
        let _ = self.screen.zoom(false);
        self.screen.close();
    }

    /// Take up the config file's changes, such as those made with `c`.
    fn reload_config(&mut self) {
        let changed = config_changed();
        if changed == self.cfg_changed {
            return;
        }
        self.cfg_changed = changed;
        match Config::load() {
            Ok(cfg) => {
                if cfg.sidebar_width != self.cfg.sidebar_width {
                    self.screen.set_width(cfg.sidebar_width);
                }
                self.cfg = cfg;
                self.say("Config reloaded");
            }
            // The last good one stays. The sidebar has no room for where in the file.
            Err(e) => {
                let toml = e.root_cause().downcast_ref::<toml::de::Error>();
                let why = toml.map_or_else(|| format!("{e:#}"), |t| t.message().to_string());
                self.fail(&eyre!("config.toml: {why}"));
            }
        }
    }

    fn say(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            text: text.into(),
            error: false,
            at: Instant::now(),
        });
    }

    fn fail(&mut self, e: &color_eyre::Report) {
        self.notice = Some(Notice {
            text: format!("{e:#}"),
            error: true,
            at: Instant::now(),
        });
    }

    // State

    /// Compare with tmux, which knows what really runs, then show the result.
    fn poll(&mut self) -> Result<()> {
        self.reload_config();
        // Read before the panes: `ao thread create` can start an agent in between, which would look gone.
        let threads = self.db.threads()?;
        let (panes, viewed) = self.screen.poll()?;
        self.viewed = viewed;
        for t in threads {
            let pane = panes.iter().find(|p| p.thread.as_ref() == Some(&t.id));
            match (&t.pane_id, pane) {
                (Some(_), Some(p)) if p.dead => {
                    self.screen.kill(&p.id)?;
                    self.db.stopped(&t.id)?;
                }
                (None, Some(p)) if p.dead => self.screen.kill(&p.id)?,
                // Started by an ao that didn't get to write it down.
                (id, Some(p)) if id.as_ref() != Some(&p.id) => self.db.set_pane(&t.id, &p.id)?,
                (Some(_), None) => self.db.stopped(&t.id)?,
                _ => {}
            }
        }
        self.db.wake(db::now())?;
        self.refresh()?;
        self.start_due()?;
        let needing = self.needing_now();
        let shown = self.selected_thread().map(|t| t.id.clone());
        let new = needing.difference(&self.needing);
        if new
            .into_iter()
            .any(|id| !(self.viewed && shown.as_ref() == Some(id)))
        {
            // tmux marks the window, or passes it on to the terminal.
            std::io::stdout().write_all(b"\x07")?;
            std::io::stdout().flush()?;
        }
        self.needing = needing;
        if !self.held.is_empty() {
            let held: Vec<String> = self.held.iter().cloned().collect();
            self.auto_follow_up(&held)?;
        }
        self.find_prs();
        self.ask_prs();
        self.name_next()
    }

    /// Look in the listed threads' sessions for pull requests. The first look reads all of them,
    /// which can take a moment.
    fn find_prs(&mut self) {
        let Some(mut watch) = self.watch.take() else {
            return;
        };
        let listed = |t: &&Thread| t.lifecycle != Lifecycle::Archived;
        let threads: Vec<Thread> = self.threads.iter().filter(listed).cloned().collect();
        let done = self.jobs.0.clone();
        std::thread::spawn(move || {
            let found = watch.look(&threads);
            let _ = done.send(Job::PullRequests { watch, found });
        });
    }

    /// Ask GitHub how the listed threads' pull requests stand, every now and then.
    fn ask_prs(&mut self) {
        if self.asking_prs || self.prs_asked.is_some_and(|at| at.elapsed() < PR_INTERVAL) {
            return;
        }
        let listed = self.threads.iter();
        let listed = listed.filter(|t| t.lifecycle != Lifecycle::Archived);
        let urls: HashSet<&String> = listed.filter_map(|t| t.pr_url.as_ref()).collect();
        // Merged is for good.
        let open = |url: &&String| self.pr_states.get(*url) != Some(&pr::State::Merged);
        let urls: Vec<String> = urls.into_iter().filter(open).cloned().collect();
        if urls.is_empty() {
            return;
        }
        self.asking_prs = true;
        self.prs_asked = Some(Instant::now());
        let done = self.jobs.0.clone();
        std::thread::spawn(move || {
            let (standings, result) = pr::states(&urls);
            let _ = done.send(Job::PrStates { standings, result });
        });
    }

    fn needing_now(&self) -> HashSet<String> {
        let now = db::now();
        let needing = self.threads.iter().filter(|t| t.needs_you(now));
        needing.map(|t| t.id.clone()).collect()
    }

    /// Read everything again, and show the selected thread's agent.
    fn refresh(&mut self) -> Result<()> {
        let before = self.rows();
        let at = before.iter().position(|r| self.is_selected(*r));
        let projects = self.db.projects()?;
        (self.archived_projects, self.projects) = projects.into_iter().partition(|p| p.archived);
        self.projects.sort_by_key(|p| p.id == self.scratch);
        self.threads = self.db.threads()?;
        let now = db::now();
        self.threads.sort_by_key(|t| t.order(now));
        // When the selected thread left the list, take the one that moved into its place.
        let rows = self.rows();
        if !rows.iter().any(|r| self.is_selected(*r)) {
            let at = at.unwrap_or(0);
            let next = rows.get(at).or(rows.last());
            self.selected = next.map(|r| self.sel(*r));
        }
        self.show()
    }

    fn show(&mut self) -> Result<()> {
        let thread = self.selected_thread().cloned();
        let id = thread.as_ref().map(|t| t.id.as_str());
        if self.db.selected()?.as_deref() != id {
            self.db.set_selected(id)?;
        }
        // Swapping panes would end a zoom.
        if !self.modal.as_ref().is_some_and(Modal::is_wide) {
            let agent = thread.as_ref().and_then(|t| t.pane_id.as_deref());
            self.screen.show(id, agent)?;
            if self.viewed && thread.as_ref().is_some_and(|t| t.unread) {
                let id = thread.map(|t| t.id).unwrap_or_default();
                self.db.mark_read(&id)?;
                for t in self.threads.iter_mut().filter(|t| t.id == id) {
                    t.unread = false;
                }
            }
        }
        Ok(())
    }

    fn is_visible(&self, t: &Thread) -> bool {
        if t.lifecycle == Lifecycle::Archived {
            return false;
        }
        match &self.filter {
            Some((text, hits)) if !text.is_empty() => {
                let text = text.to_lowercase();
                let has = |s: &str| s.to_lowercase().contains(&text);
                let project = self.projects.iter().find(|p| p.id == t.project_id);
                has(&t.title)
                    || t.branch.as_deref().is_some_and(has)
                    || project.is_some_and(|p| has(&p.name))
                    || hits.contains(&t.id)
            }
            _ => self.show_all || t.lifecycle == Lifecycle::Active,
        }
    }

    /// There is nothing to list.
    pub fn is_empty(&self) -> bool {
        let mut threads = self.threads.iter();
        threads.all(|t| t.lifecycle == Lifecycle::Archived)
            && self.projects.iter().all(|p| p.id == self.scratch)
    }

    pub fn rows(&self) -> Vec<Row> {
        let searching = self
            .filter
            .as_ref()
            .is_some_and(|(text, _)| !text.is_empty());
        let threads = self.threads.iter().enumerate();
        let visible: Vec<_> = threads.filter(|(_, t)| self.is_visible(t)).collect();
        let mut rows: Vec<Row> = visible.iter().map(|(i, _)| Row::Thread(*i)).collect();
        if !searching {
            let used: HashSet<i64> = visible.iter().map(|(_, t)| t.project_id).collect();
            let projects = self.projects.iter().enumerate();
            rows.extend(
                projects
                    .filter(|(_, p)| p.id != self.scratch && !used.contains(&p.id))
                    .map(|(i, _)| Row::Project(i)),
            );
        }
        rows
    }

    pub fn is_selected(&self, row: Row) -> bool {
        match (&self.selected, row) {
            (Some(Sel::Project(id)), Row::Project(i)) => self.projects[i].id == *id,
            (Some(Sel::Thread(id)), Row::Thread(i)) => self.threads[i].id == *id,
            _ => false,
        }
    }

    pub fn sel(&self, row: Row) -> Sel {
        match row {
            Row::Thread(i) => Sel::Thread(self.threads[i].id.clone()),
            Row::Project(i) => Sel::Project(self.projects[i].id),
        }
    }

    pub fn selected_thread(&self) -> Option<&Thread> {
        let Some(Sel::Thread(id)) = &self.selected else {
            return None;
        };
        self.threads.iter().find(|t| t.id == *id)
    }

    /// The thread's project, and its branch if it has its own.
    pub fn place(&self, t: &Thread) -> String {
        let mut projects = self.projects.iter().chain(&self.archived_projects);
        let project = projects.find(|p| p.id == t.project_id);
        let mut place = project.map(|p| p.name.clone()).unwrap_or_default();
        if let Some(branch) = &t.branch {
            place += &format!(" · {branch}");
        }
        place
    }

    fn thread(&self) -> Result<Thread> {
        self.selected_thread()
            .cloned()
            .ok_or_else(|| eyre!("no thread selected"))
    }

    fn select(&mut self, sel: Sel) -> Result<()> {
        self.selected = Some(sel);
        self.scrolled = false;
        self.show()
    }

    fn move_by(&mut self, by: isize) -> Result<()> {
        let rows = self.rows();
        if rows.is_empty() {
            return Ok(());
        }
        let at = rows.iter().position(|r| self.is_selected(*r));
        let to = at.map_or(0, |at| at.saturating_add_signed(by).min(rows.len() - 1));
        self.select(self.sel(rows[to]))
    }

    /// The next thread that needs the user, in any project.
    fn next_needing(&mut self) -> Result<()> {
        let now = db::now();
        let rows = self.rows();
        let at = rows.iter().position(|r| self.is_selected(*r)).unwrap_or(0);
        let order = rows.iter().skip(at + 1).chain(rows.iter().take(at + 1));
        let next = order.copied().find(|r| {
            matches!(r, Row::Thread(i) if self.threads[*i].needs_you(now)
                || self.threads[*i].status == Status::Interrupted)
        });
        match next {
            Some(row) => self.select(self.sel(row)),
            None => {
                self.say("Nothing needs you");
                Ok(())
            }
        }
    }

    // Keys and the mouse

    fn handle(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Paste(text) => {
                if let Some(input) = self.text_input() {
                    // Terminals paste line breaks as carriage returns.
                    input.insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
                    self.update_search()?;
                }
                match &mut self.modal {
                    Some(Modal::Import(i)) => i.at = 0,
                    Some(Modal::AddProject(a)) => a.search(),
                    Some(Modal::Move(m)) => m.folders.search(),
                    Some(Modal::Unarchive(u)) => u.search(),
                    Some(Modal::Copy(c)) => c.search(),
                    _ => {}
                }
                Ok(())
            }
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            event => match event.as_key_press_event() {
                Some(key) => self.handle_key(key),
                None => Ok(()),
            },
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        match (&self.modal, mouse.kind) {
            (None | Some(Modal::Search(_)), MouseEventKind::Down(MouseButton::Left)) => {
                match self.lines.get(mouse.row as usize).cloned().flatten() {
                    Some(sel) => self.select(sel),
                    None => Ok(()),
                }
            }
            (None | Some(Modal::Search(_)), MouseEventKind::ScrollDown) => {
                self.top += WHEEL;
                self.scrolled = true;
                Ok(())
            }
            (None | Some(Modal::Search(_)), MouseEventKind::ScrollUp) => {
                self.top = self.top.saturating_sub(WHEEL);
                self.scrolled = true;
                Ok(())
            }
            // Terminals turn the wheel into these keys for programs that don't take the mouse.
            (
                Some(
                    Modal::Import(_)
                    | Modal::Unarchive(_)
                    | Modal::Copy(_)
                    | Modal::AddProject(_)
                    | Modal::Move(_),
                ),
                MouseEventKind::ScrollDown,
            ) => self.handle_key(KeyCode::Down.into()),
            (
                Some(
                    Modal::Import(_)
                    | Modal::Unarchive(_)
                    | Modal::Copy(_)
                    | Modal::AddProject(_)
                    | Modal::Move(_),
                ),
                MouseEventKind::ScrollUp,
            ) => self.handle_key(KeyCode::Up.into()),
            _ => Ok(()),
        }
    }

    fn text_input(&mut self) -> Option<&mut TextArea<'static>> {
        match self.modal.as_mut()? {
            Modal::Search(i) | Modal::Rename(i) => Some(i),
            Modal::AddProject(a) => Some(&mut a.filter),
            Modal::Move(m) => Some(&mut m.folders.filter),
            Modal::NewThread(f) => match f.field {
                Field::Prompt => Some(&mut f.prompt),
                Field::Branch => Some(&mut f.branch),
                Field::Base => Some(&mut f.base),
                Field::Start => Some(&mut f.start),
                _ => None,
            },
            Modal::Import(i) => Some(&mut i.filter),
            Modal::Unarchive(u) => Some(&mut u.filter),
            Modal::Copy(c) => Some(&mut c.filter),
            _ => None,
        }
    }

    fn open(&mut self, modal: Modal) -> Result<()> {
        self.screen.zoom(modal.is_wide())?;
        self.modal = Some(modal);
        Ok(())
    }

    fn close_modal(&mut self) -> Result<()> {
        self.modal = None;
        self.screen.zoom(false)?;
        self.show()
    }

    fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        self.scrolled = false;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            if self.modal.is_some() {
                self.filter = None;
                return self.close_modal();
            }
            self.quit = true;
            return Ok(());
        }
        match self.modal {
            None => self.list_key(key),
            Some(Modal::Help) => self.close_modal(),
            Some(Modal::Search(_)) => self.search_key(key),
            Some(Modal::Rename(_)) => self.rename_key(key),
            Some(Modal::AddProject(_)) => self.project_key(key),
            Some(Modal::Move(_)) => self.move_key(key),
            Some(Modal::Snooze) => self.snooze_key(key),
            Some(Modal::Copy(_)) => self.copy_key(key),
            Some(Modal::NewThread(_)) => self.form_key(key),
            Some(Modal::Import(_)) => self.import_key(key),
            Some(Modal::Archive(_)) => self.archive_key(key),
            Some(Modal::ArchiveProject(_)) => self.archive_project_key(key),
            Some(Modal::Unarchive(_)) => self.unarchive_key(key),
        }
    }

    fn list_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1)?,
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1)?,
            KeyCode::Char('g') | KeyCode::Home => self.move_by(isize::MIN)?,
            KeyCode::Char('G') | KeyCode::End => self.move_by(isize::MAX)?,
            KeyCode::Tab => self.next_needing()?,
            KeyCode::Enter => self.enter()?,
            KeyCode::Esc if self.filter.is_some() => {
                self.filter = None;
                self.refresh()?;
            }
            KeyCode::Char('n') => self.new_thread(self.current_project())?,
            KeyCode::Char('N') => self.new_thread(self.projects.len() - 1)?,
            KeyCode::Char('i') => self.import()?,
            KeyCode::Char('a') => self.add_project()?,
            KeyCode::Char('r') => {
                let t = self.thread()?;
                if t.pane_id.is_some() {
                    bail!("it is already running");
                }
                self.launch(&t)?;
            }
            KeyCode::Char('x') => {
                let t = self.thread()?;
                self.stop(&t)?;
            }
            KeyCode::Char('R') => {
                let t = self.thread()?;
                self.name(t)?;
            }
            KeyCode::Char('E') => {
                let title = self.thread()?.title;
                self.open(Modal::Rename(input(&title)))?;
            }
            KeyCode::Char('m') => self.move_thread()?,
            KeyCode::Char('C') => self.toggle_chrome()?,
            KeyCode::Char('s') => self.settle()?,
            KeyCode::Char('z') => {
                let t = self.thread()?;
                if t.lifecycle == Lifecycle::Snoozed {
                    self.db.activate(&t.id)?;
                    self.refresh()?;
                } else {
                    self.open(Modal::Snooze)?;
                }
            }
            KeyCode::Char('y') => self.copy()?,
            KeyCode::Char('Y') => self.clone_thread()?,
            KeyCode::Char('v') => {
                self.show_all = !self.show_all;
                self.refresh()?;
            }
            KeyCode::Char('/') => {
                let text = self.filter.take().map(|(text, _)| text).unwrap_or_default();
                self.open(Modal::Search(input(&text)))?;
                self.update_search()?;
            }
            KeyCode::Char('d') => self.archive()?,
            KeyCode::Char('A') => self.unarchive()?,
            KeyCode::Char('l') => {
                let t = self.thread()?;
                let dir = git::toplevel(&t.cwd)
                    .ok_or_else(|| eyre!("not in a git repository: {}", t.cwd))?;
                self.screen.popup(&dir, &["lazygit"])?;
            }
            KeyCode::Char('e') => self.open_editor()?,
            KeyCode::Char('c') => self.edit_config()?,
            KeyCode::Char('t') => self.open_terminal()?,
            KeyCode::Char('p') => self.open_pr()?,
            KeyCode::Char('f') => {
                let t = self.thread()?;
                self.follow_up(&t, false)?;
                self.selected = Some(Sel::Thread(t.id));
                self.refresh()?;
            }
            KeyCode::Char('?') => self.open(Modal::Help)?,
            _ => {}
        }
        Ok(())
    }

    // Threads

    fn enter(&mut self) -> Result<()> {
        if let Some(Sel::Project(_)) = self.selected {
            return self.new_thread(self.current_project());
        }
        let t = self.thread()?;
        if t.pane_id.is_none() {
            self.launch(&t)?;
        }
        self.screen.focus_agent()
    }

    /// Open the thread's folder, or the selected project's, by running the user's editor in it.
    fn open_editor(&self) -> Result<()> {
        let dir = match self.selected {
            Some(Sel::Project(_)) => self.projects[self.current_project()].path.clone(),
            _ => self.thread()?.cwd,
        };
        check_folder(&dir)?;
        self.edit(&dir, &[])
    }

    /// Open ao's config file in the user's editor. The changes count as soon as it is saved.
    fn edit_config(&self) -> Result<()> {
        let dir = config::config_dir();
        std::fs::create_dir_all(&dir)
            .wrap_err_with(|| format!("could not create {}", dir.display()))?;
        let path = config::path();
        self.edit(&dir.to_string_lossy(), &[&path.to_string_lossy()])
    }

    /// Run the user's editor in a popup, in this folder and with these files.
    fn edit(&self, dir: &str, files: &[&str]) -> Result<()> {
        let editor = std::env::var("EDITOR").unwrap_or_default();
        if editor.trim().is_empty() {
            bail!("$EDITOR is not set");
        }
        // Through a shell, as it can have arguments. An error stays on screen.
        let command = format!("{editor} \"$@\" || {{ echo 'Press enter to close.'; read -r _; }}");
        let mut program = vec!["sh", "-c", &command, "sh"];
        program.extend(files);
        self.screen.popup(dir, &program)
    }

    /// Show the thread's pull request in the browser.
    fn open_pr(&mut self) -> Result<()> {
        let url = self.thread()?.pr_url;
        let url = url.ok_or_else(|| eyre!("the thread has no pull request"))?;
        self.say(format!("Opening {}", pr::label(&url)));
        let done = self.jobs.0.clone();
        std::thread::spawn(move || {
            let _ = done.send(Job::Opened(pr::open(&url)));
        });
        Ok(())
    }

    /// Have the agent take care of the thread's pending follow-ups: send it a prompt that says what
    /// to do. A busy one gets it typed in, and any other is restarted with it. `auto` says that ao
    /// does this by itself.
    fn follow_up(&mut self, t: &Thread, auto: bool) -> Result<()> {
        let tasks = self.db.follow_up_tasks(&t.id)?;
        if tasks.is_empty() {
            bail!("nothing to follow up on");
        }
        let prompt = follow_up::prompt(&tasks);
        match (t.status, &t.pane_id) {
            (Status::Waiting, _) => bail!("the agent waits for your answer first"),
            (Status::Starting, _) => bail!("the agent is still starting"),
            // Restarting it would end its work.
            (Status::Working | Status::Background, Some(pane)) => {
                // Its hook can report the prompt before we are back.
                self.db.expect_prompt(&t.id, Some(&prompt))?;
                if let Err(e) = tmux::send(pane, &prompt) {
                    self.db.expect_prompt(&t.id, None)?;
                    return Err(e);
                }
                self.db.followed_up(&t.id, auto)?;
                self.say("Told the agent to follow up");
                return Ok(());
            }
            _ => {}
        }
        self.db.expect_prompt(&t.id, Some(&prompt))?;
        self.db.followed_up(&t.id, auto)?;
        // The prompt goes in when the agent starts, so nothing the user typed gets mixed in.
        self.stop(t)?;
        let t = self
            .db
            .thread(&t.id)?
            .ok_or_else(|| eyre!("the thread is gone"))?;
        new::launch(&self.db, &t, &self.screen.agent_size()?)?;
        self.say("Asked the agent to follow up");
        Ok(())
    }

    /// Follow up by itself on these threads, which have news, unless the user may be typing in the
    /// agent, or it ran out of tries. One that can't take a prompt yet gets it later.
    fn auto_follow_up(&mut self, ids: &[String]) -> Result<()> {
        if !self.cfg.auto_follow_up {
            self.held.clear();
            return Ok(());
        }
        let shown = self.selected_thread().map(|t| t.id.clone());
        for id in ids {
            let held = self.held.remove(id);
            let Some(t) = self.db.thread(id)? else {
                continue;
            };
            let watched = self.viewed && shown.as_ref() == Some(id);
            // A clone has its original's pull request, and one agent is enough to take care of it.
            let is_others = t.forked_from.is_some()
                && self.threads.iter().any(|o| {
                    o.id != t.id && o.lifecycle != Lifecycle::Archived && o.pr_url == t.pr_url
                });
            if t.follow_up.is_none() || is_others || t.auto_follow_ups >= AUTO_FOLLOW_UPS {
                continue;
            }
            // The user can be there to give the answer that the agent waits for.
            if matches!(t.status, Status::Waiting | Status::Starting) || watched && held {
                self.held.insert(id.clone());
                continue;
            }
            if watched {
                continue;
            }
            if let Err(e) = self.follow_up(&t, true) {
                self.fail(&e.wrap_err(format!("could not follow up on \"{}\"", t.title)));
            }
        }
        self.refresh()
    }

    pub fn has_terminal(&self, t: &Thread) -> bool {
        self.screen.has_terminal(&t.id)
    }

    /// Go to the thread's terminal, below its agent.
    fn open_terminal(&mut self) -> Result<()> {
        // Its shell may have ended just now.
        self.poll()?;
        let t = self.thread()?;
        check_folder(&t.cwd)?;
        self.screen.focus_terminal(&t.id, &t.cwd)
    }

    fn launch(&mut self, t: &Thread) -> Result<()> {
        new::launch(&self.db, t, &self.screen.agent_size()?)?;
        self.selected = Some(Sel::Thread(t.id.clone()));
        self.refresh()
    }

    /// Start a copy of the selected thread, which goes on by itself from the same conversation. The
    /// original isn't touched, so its agent can be busy.
    fn clone_thread(&mut self) -> Result<()> {
        let t = self.thread()?;
        if t.conversation().is_none() {
            bail!("nothing to clone yet: the thread has had no prompt");
        }
        check_folder(&t.cwd)?;
        let id = self.db.clone_thread(&t)?;
        let copy = self.db.thread(&id)?;
        let copy = copy.ok_or_else(|| eyre!("the thread is gone"))?;
        // A search could hide the new thread.
        self.filter = None;
        self.launch(&copy)?;
        self.say(format!("Cloned \"{}\"", t.title));
        self.screen.focus_agent()
    }

    fn stop(&mut self, t: &Thread) -> Result<()> {
        if let Some(pane) = &t.pane_id {
            self.screen.kill(pane)?;
            self.db.end_turn(&t.id, Status::Stopped, None)?;
        }
        self.db.mark_read(&t.id)?;
        self.db.stopped(&t.id)?;
        self.refresh()
    }

    fn settle(&mut self) -> Result<()> {
        let t = self.thread()?;
        if t.lifecycle == Lifecycle::Settled {
            self.db.activate(&t.id)?;
            return self.refresh();
        }
        if t.is_busy() {
            bail!("the agent is still busy: stop it with x first");
        }
        if t.start_at.is_some() {
            bail!("it is scheduled: archive it with d if it isn't needed");
        }
        self.db.settle(&t.id)?;
        self.screen.close_terminal(&t.id);
        self.stop(&t)?;
        self.say(format!("Settled \"{}\"", t.title));
        Ok(())
    }

    /// Have Claude name the thread after its conversation.
    fn name(&mut self, t: Thread) -> Result<()> {
        if t.conversation().is_none() {
            bail!("nothing to name it after yet: E types a name");
        }
        if !self.naming.insert(t.id.clone()) {
            return Ok(());
        }
        self.db.naming(&t.id)?;
        let (program, done) = (self.cfg.claude.clone(), self.jobs.0.clone());
        std::thread::spawn(move || {
            let result = claude::name(&t, &program);
            let thread = Box::new(t);
            let _ = done.send(Job::Named { thread, result });
        });
        Ok(())
    }

    /// Keep names in step with the work, one thread at a time.
    fn name_next(&mut self) -> Result<()> {
        if !self.cfg.auto_name || !self.naming.is_empty() {
            return Ok(());
        }
        let next = self.db.next_to_name()?;
        match next.and_then(|id| self.threads.iter().find(|t| t.id == id)) {
            Some(t) => self.name(t.clone()),
            _ => Ok(()),
        }
    }

    fn rename_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Rename(field)) = &mut self.modal else {
            return Ok(());
        };
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                let title = text(field);
                let id = self.thread()?.id;
                if !title.is_empty() {
                    self.db.rename(&id, &title)?;
                }
                self.close_modal()?;
                self.refresh()
            }
            _ => {
                field.input(key);
                Ok(())
            }
        }
    }

    fn snooze_key(&mut self, key: KeyEvent) -> Result<()> {
        let KeyCode::Char(c) = key.code else {
            return self.close_modal();
        };
        let until = snooze_options()?.into_iter().find(|o| o.0 == c);
        self.close_modal()?;
        if let Some((_, label, until)) = until {
            let t = self.thread()?;
            self.db.snooze(&t.id, until)?;
            self.say(format!("Snoozed for {label}"));
            self.refresh()?;
        }
        Ok(())
    }

    /// Label and text of what there is to copy about the selected thread or project.
    fn copy_options(&self) -> Vec<(&'static str, String)> {
        let project = |id: i64| self.projects.iter().find(|p| p.id == id);
        let mut options = Vec::new();
        let (thread, project) = match &self.selected {
            Some(Sel::Thread(_)) => match self.selected_thread() {
                Some(t) => (Some(t), project(t.project_id)),
                None => return options,
            },
            Some(Sel::Project(id)) => (None, project(*id)),
            None => return options,
        };
        if let Some(t) = thread {
            options.push(("thread id", t.id.clone()));
            options.push(("name", t.title.clone()));
            if let Some(branch) = &t.branch {
                options.push(("branch", branch.clone()));
            }
        }
        if let Some(p) = project.filter(|p| p.id != self.scratch) {
            options.push(("project", p.name.clone()));
            options.push(("project folder", p.path.clone()));
        }
        if let Some(t) = thread {
            options.push(("folder", t.cwd.clone()));
            if let Some(session) = &t.session_id {
                options.push(("session id", session.clone()));
            }
            if let Some(url) = &t.pr_url {
                options.push(("pull request", url.clone()));
            }
        }
        options
    }

    fn copy(&mut self) -> Result<()> {
        let options = self.copy_options();
        if options.is_empty() {
            bail!("nothing selected");
        }
        let texts = options
            .iter()
            .map(|(label, text)| fuzzy::Text::new(label, text));
        let mut list = CopyList {
            texts: texts.collect(),
            options,
            filter: input(""),
            found: Vec::new(),
            at: 0,
        };
        list.search();
        self.open(Modal::Copy(Box::new(list)))
    }

    fn copy_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Copy(c)) = &mut self.modal else {
            return Ok(());
        };
        if let Some(at) = pick(key, c.at, c.found.len()) {
            c.at = at;
            return Ok(());
        }
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                let Some((label, text)) = c.matches().nth(c.at).cloned() else {
                    return Ok(());
                };
                self.close_modal()?;
                clipboard::copy(&text)?;
                self.say(format!("Copied the {label}"));
                Ok(())
            }
            _ => {
                if c.filter.input(key) {
                    c.search();
                }
                Ok(())
            }
        }
    }

    fn search_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Search(field)) = &mut self.modal else {
            return Ok(());
        };
        match key.code {
            KeyCode::Esc => {
                self.filter = None;
                self.close_modal()?;
                self.refresh()
            }
            KeyCode::Enter => {
                // Keep the matches listed; esc in the list brings the others back.
                self.filter = self.filter.take().filter(|(text, _)| !text.is_empty());
                self.close_modal()
            }
            KeyCode::Down => self.move_by(1),
            KeyCode::Up => self.move_by(-1),
            _ => {
                field.input(key);
                self.update_search()
            }
        }
    }

    fn update_search(&mut self) -> Result<()> {
        if let Some(Modal::Search(field)) = &self.modal {
            let text = text(field);
            let hits = if text.is_empty() {
                HashSet::new()
            } else {
                self.db.search_prompts(&text)?
            };
            self.filter = Some((text, hits));
            self.refresh()?;
        }
        Ok(())
    }

    // Projects and new threads

    /// List the git repositories in the configured folders, the one ao runs in first.
    fn add_project(&mut self) -> Result<()> {
        let here = std::env::current_dir()?.to_string_lossy().into_owned();
        let here = git::toplevel(&here).unwrap_or(here);
        let listed: HashSet<String> = self.projects.iter().map(|p| p.path.clone()).collect();
        let new = move |repos: Vec<String>| -> Vec<String> {
            repos.into_iter().filter(|r| !listed.contains(r)).collect()
        };
        let add = Folders::new(new(vec![here]));
        self.open(Modal::AddProject(Box::new(add)))?;
        self.find_repos(new);
        Ok(())
    }

    /// Look for the git repositories in the configured folders, for the list that is open.
    fn find_repos(&self, wanted: impl Fn(Vec<String>) -> Vec<String> + Send + 'static) {
        let (roots, depth) = (
            self.cfg.project_search.clone(),
            self.cfg.project_search_depth,
        );
        let done = self.jobs.0.clone();
        // A home folder can take a moment.
        std::thread::spawn(move || {
            let _ = done.send(Job::Repos(wanted(repos::find(&roots, depth))));
        });
    }

    /// List the folders the selected thread can move to: its repository's worktrees first, then
    /// the projects, then other repositories.
    fn move_thread(&mut self) -> Result<()> {
        let thread = self.thread()?;
        // Asked now too, before the user picks a folder for nothing.
        relocate::check(&thread, thread.pane_id.is_some(), "")?;
        let project = self.db.project_of(&thread.id)?;
        let mut likely = git::worktrees(&project.path);
        let projects = self.projects.iter().filter(|p| p.id != self.scratch);
        likely.extend(projects.map(|p| p.path.clone()));
        let cwd = thread.cwd.clone();
        let others = move |dirs: Vec<String>| -> Vec<String> {
            let mut seen = HashSet::from([cwd.clone()]);
            let mut dirs = dirs;
            dirs.retain(|d| Path::new(d).is_dir() && seen.insert(d.clone()));
            dirs
        };
        let folders = Folders::new(others(likely));
        self.open(Modal::Move(Box::new(Move { thread, folders })))?;
        self.find_repos(others);
        Ok(())
    }

    /// Turn Claude in Chrome on or off for the selected thread. A running agent only takes it at
    /// startup, so it is started again.
    fn toggle_chrome(&mut self) -> Result<()> {
        let id = self.thread()?.id;
        let t = self.db.thread(&id)?;
        let t = t.ok_or_else(|| eyre!("the thread is gone"))?;
        let runs = t.pane_id.is_some();
        relocate::check_restart(&t, runs)?;
        if runs {
            self.stop(&t)?;
        }
        self.db.set_chrome(&t.id, !t.chrome)?;
        self.selected = Some(Sel::Thread(t.id));
        self.refresh()?;
        if runs {
            let t = self.thread()?;
            self.launch(&t)?;
        }
        self.say(if t.chrome {
            "Chrome: as in Claude's settings"
        } else {
            "Chrome: on"
        });
        Ok(())
    }

    fn move_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Move(m)) = &mut self.modal else {
            return Ok(());
        };
        let folders = &mut m.folders;
        if let Some(at) = pick(key, folders.at, folders.found.len()) {
            folders.at = at;
            return Ok(());
        }
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                let dir = folders.chosen()?;
                // It may have changed since the list was opened.
                let t = self.db.thread(&m.thread.id)?;
                let t = t.ok_or_else(|| eyre!("the thread is gone"))?;
                let runs = t.pane_id.is_some();
                relocate::check(&t, runs, &dir)?;
                self.close_modal()?;
                if runs {
                    self.stop(&t)?;
                }
                relocate::relocate(&self.db, &t, &dir)?;
                self.selected = Some(Sel::Thread(t.id));
                self.refresh()?;
                if runs {
                    let t = self.thread()?;
                    self.launch(&t)?;
                }
                self.say(format!("Moved to {}", repos::short(&dir)));
                Ok(())
            }
            _ => {
                if folders.filter.input(key) {
                    folders.search();
                }
                Ok(())
            }
        }
    }

    fn project_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::AddProject(add)) = &mut self.modal else {
            return Ok(());
        };
        if let Some(at) = pick(key, add.at, add.found.len()) {
            add.at = at;
            return Ok(());
        }
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                let path = add.chosen()?;
                let name = Path::new(&path).file_name().unwrap_or(path.as_ref());
                let id = self.db.add_project(&name.to_string_lossy(), &path)?;
                self.close_modal()?;
                self.selected = Some(Sel::Project(id));
                self.refresh()
            }
            _ => {
                if add.filter.input(key) {
                    add.search();
                }
                Ok(())
            }
        }
    }

    /// The selected project or the selected thread's, by index.
    fn current_project(&self) -> usize {
        let project_id = match &self.selected {
            Some(Sel::Project(id)) => Some(*id),
            _ => self.selected_thread().map(|t| t.project_id),
        };
        let index = self.projects.iter().position(|p| Some(p.id) == project_id);
        index.unwrap_or(0)
    }

    fn new_thread(&mut self, project: usize) -> Result<()> {
        let mut form = Form {
            field: Field::Prompt,
            project: 0,
            mode: self.cfg.mode,
            worktree: None,
            chrome: false,
            prompt: prompt_input(),
            vim: Vim::new(),
            branch: input(""),
            base: input(""),
            start: input(""),
            error: None,
            kept: (self.projects[project].id, String::new()),
            commands: Vec::new(),
            texts: Vec::new(),
            picked: (String::new(), 0),
        };
        form.set_project(project, &self.projects);
        // What was written here before and never started.
        let draft = self.db.draft(form.kept.0)?;
        form.prompt.insert_str(&draft);
        form.kept.1 = draft;
        self.open(Modal::NewThread(Box::new(form)))
    }

    fn form_key(&mut self, key: KeyEvent) -> Result<()> {
        self.edit_form(key)?;
        self.keep_draft()
    }

    /// Keep the prompt as a draft in the form's project, so closing ao doesn't lose it. When the
    /// project changes, the draft goes along.
    fn keep_draft(&mut self) -> Result<()> {
        let Some(Modal::NewThread(form)) = &mut self.modal else {
            return Ok(());
        };
        let project = self.projects[form.project].id;
        let text = form.prompt.lines().join("\n");
        if project != form.kept.0 && text.trim().is_empty() {
            // Nothing to bring along, and the other project's draft stays.
            form.kept = (project, text);
            return Ok(());
        }
        if (project, &text) == (form.kept.0, &form.kept.1) {
            return Ok(());
        }
        if project != form.kept.0 {
            self.db.set_draft(form.kept.0, "")?;
        }
        self.db.set_draft(project, &text)?;
        form.kept = (project, text);
        Ok(())
    }

    fn edit_form(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::NewThread(form)) = &mut self.modal else {
            return Ok(());
        };
        let new_line = key.code == KeyCode::Enter
            && key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT)
            || key.code == KeyCode::Char('j') && key.modifiers == KeyModifiers::CONTROL;
        let side = match key.code {
            KeyCode::Left => -1,
            KeyCode::Right | KeyCode::Char(' ') => 1,
            _ => 0,
        };
        if !new_line && let Some((found, at)) = form.menu() {
            let (name, len) = (found[at].name.clone(), found.len());
            let typed = form.typed_command().unwrap_or_default();
            match key.code {
                KeyCode::Up | KeyCode::Down => {
                    let by = if key.code == KeyCode::Up { -1 } else { 1 };
                    form.picked = (typed, step(at, by, len));
                    return Ok(());
                }
                KeyCode::Tab => {
                    form.complete(&name);
                    return Ok(());
                }
                // Then it starts, as Claude Code runs it.
                KeyCode::Enter => form.complete(&name),
                _ => {}
            }
        }
        if form.field == Field::Prompt && !new_line && form.vim.key(key, &mut form.prompt) {
            return Ok(());
        }
        match (key.code, form.field) {
            (KeyCode::Esc, _) => return self.close_modal(),
            (KeyCode::Tab, _) => form.step(1),
            (KeyCode::BackTab, _) => form.step(-1),
            (_, Field::Prompt) if new_line => form.prompt.insert_newline(),
            (KeyCode::Enter, _) => {
                if let Err(e) = self.create() {
                    let Some(Modal::NewThread(form)) = &mut self.modal else {
                        return Err(e);
                    };
                    form.error = Some(format!("{e:#}"));
                }
            }
            (_, Field::Prompt) => drop(form.prompt.input(key)),
            (_, Field::Branch) => drop(form.branch.input(key)),
            (_, Field::Base) => drop(form.base.input(key)),
            (_, Field::Start) => drop(form.start.input(key)),
            (KeyCode::Up, _) => form.step(-1),
            (KeyCode::Down, _) => form.step(1),
            (_, Field::Project) if side != 0 => {
                let index = step(form.project, side, self.projects.len());
                form.set_project(index, &self.projects);
            }
            (_, Field::Mode) if side != 0 => {
                let at = Mode::ALL.iter().position(|m| *m == form.mode).unwrap_or(0);
                form.mode = Mode::ALL[step(at, side, Mode::ALL.len())];
            }
            (_, Field::Place) if side != 0 => form.worktree = form.worktree.map(|w| !w),
            (_, Field::Chrome) if side != 0 => form.chrome = !form.chrome,
            _ => {}
        }
        Ok(())
    }

    /// Create the thread the form describes, and start it unless that is for later.
    fn create(&mut self) -> Result<()> {
        let Some(Modal::NewThread(form)) = &self.modal else {
            return Ok(());
        };
        let project = &self.projects[form.project];
        let (branch, base) = (text(&form.branch), text(&form.base));
        let start = Some(text(&form.start)).filter(|s| !s.is_empty());
        let start_at = start.as_deref().map(schedule::parse).transpose()?;
        let t = new::create(
            &self.db,
            &New {
                project,
                scratch: project.id == self.scratch,
                mode: form.mode,
                chrome: form.chrome,
                prompt: form.prompt.lines().join("\n").trim(),
                start_at,
                worktree: (form.worktree == Some(true)).then_some(Worktree {
                    branch: Some(branch.as_str()).filter(|b| !b.is_empty()),
                    base: &base,
                }),
            },
        )?;
        self.db.set_draft(project.id, "")?;
        self.close_modal()?;
        self.selected = Some(Sel::Thread(t.id.clone()));
        if let Some(at) = start_at {
            // A search could hide the new thread.
            self.filter = None;
            self.say(format!("Starts at {}", schedule::describe(at)));
            return self.refresh();
        }
        self.launch(&t)?;
        self.screen.focus_agent()
    }

    // Importing

    fn import(&mut self) -> Result<()> {
        let project = self.projects[self.current_project()].clone();
        if project.id == self.scratch && self.selected_thread().is_none() {
            bail!("add a project first, with a");
        }
        let (id, path, done) = (project.id, project.path.clone(), self.jobs.0.clone());
        self.open(Modal::Import(Box::new(Import {
            project,
            filter: input(""),
            load: Load::Loading,
            at: 0,
        })))?;
        // There can be hundreds of sessions to look at.
        std::thread::spawn(move || {
            let mut roots = git::worktrees(&path);
            roots.push(path);
            let result = session::list(&roots);
            let _ = done.send(Job::Sessions {
                project: id,
                result,
            });
        });
        Ok(())
    }

    fn import_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Import(i)) = &mut self.modal else {
            return Ok(());
        };
        if let Some(at) = pick(key, i.at, i.matches().len()) {
            i.at = at;
            return Ok(());
        }
        match key.code {
            KeyCode::Esc => return self.close_modal(),
            KeyCode::Enter => {
                let Some(s) = i.matches().get(i.at).copied() else {
                    return Ok(());
                };
                let mode = s.mode.unwrap_or(self.cfg.mode);
                let id = self.db.import_thread(i.project.id, mode, s, &s.turns()?)?;
                // A search could hide the new thread.
                self.filter = None;
                self.close_modal()?;
                self.selected = Some(Sel::Thread(id));
                self.refresh()?;
                self.say("Imported: press enter to resume it");
            }
            _ => {
                if i.filter.input(key) {
                    i.at = 0;
                }
            }
        }
        Ok(())
    }

    // Archiving

    fn archive(&mut self) -> Result<()> {
        if let Some(Sel::Project(id)) = self.selected {
            let mut threads = self.threads.iter().filter(|t| t.project_id == id);
            if threads.any(|t| t.lifecycle != Lifecycle::Archived) {
                bail!("it still has snoozed or settled threads: press v to list them");
            }
            let project = self.projects.iter().find(|p| p.id == id);
            let project = project.ok_or_else(|| eyre!("the project is gone"))?;
            return self.open(Modal::ArchiveProject(project.clone()));
        }
        let thread = self.thread()?;
        let frees_worktree = archive::frees_worktree(&thread, &self.threads);
        self.open(Modal::Archive(Box::new(Archive {
            thread,
            frees_worktree,
        })))
    }

    fn archive_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Archive(a)) = &self.modal else {
            return Ok(());
        };
        let (t, frees_worktree) = (a.thread.clone(), a.frees_worktree);
        match key.code {
            KeyCode::Esc => return self.close_modal(),
            KeyCode::Enter => self.close_modal()?,
            _ => return Ok(()),
        }
        let project = self.db.project_of(&t.id)?;
        self.screen.close_terminal(&t.id);
        self.stop(&t)?;
        // Written down first: without saved files, bringing it back uses the worktree as it is.
        self.db.archive(&t.id, t.needs_setup || frees_worktree)?;
        self.say(format!("Archived \"{}\"", t.title));
        if frees_worktree {
            let done = self.jobs.0.clone();
            std::thread::spawn(move || {
                let (saved, result) = archive::put_away_worktree(&t, &project);
                let thread = Box::new(t);
                let _ = done.send(Job::Archived {
                    thread,
                    saved,
                    result,
                });
            });
        }
        self.refresh()
    }

    fn archive_project_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::ArchiveProject(p)) = &self.modal else {
            return Ok(());
        };
        let p = p.clone();
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                self.close_modal()?;
                self.db.archive_project(p.id)?;
                self.say(format!("Archived \"{}\"", p.name));
                self.refresh()
            }
            _ => Ok(()),
        }
    }

    /// List the archived threads, to bring one back.
    fn unarchive(&mut self) -> Result<()> {
        // One may have been archived from a shell just now.
        self.refresh()?;
        let archived = |t: &&Thread| t.lifecycle == Lifecycle::Archived;
        let threads: Vec<Thread> = self.threads.iter().filter(archived).cloned().collect();
        if threads.is_empty() {
            bail!("there are no archived threads");
        }
        let prompts = self.db.archived_prompts()?;
        let texts = threads.iter().map(|t| {
            let names = format!("{} {}", t.title, self.place(t));
            fuzzy::Text::new(&names, prompts.get(&t.id).map_or("", |p| p))
        });
        let mut list = Unarchive {
            texts: texts.collect(),
            threads,
            filter: input(""),
            found: Vec::new(),
            at: 0,
        };
        list.search();
        self.open(Modal::Unarchive(Box::new(list)))
    }

    fn unarchive_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Unarchive(u)) = &mut self.modal else {
            return Ok(());
        };
        if let Some(at) = pick(key, u.at, u.found.len()) {
            u.at = at;
            return Ok(());
        }
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                let Some(id) = u.matches().nth(u.at).map(|t| t.id.clone()) else {
                    return Ok(());
                };
                // It may have changed since the list was opened.
                let threads = self.db.threads()?;
                let t = threads.iter().find(|t| t.id == id);
                let t = t.ok_or_else(|| eyre!("the thread is gone"))?;
                archive::check_put_away(t, &threads)?;
                // A search could hide the thread.
                self.filter = None;
                self.close_modal()?;
                if t.pane_id.is_none() {
                    self.launch(t)?;
                } else {
                    self.selected = Some(Sel::Thread(id));
                    self.refresh()?;
                }
                self.screen.focus_agent()
            }
            _ => {
                if u.filter.input(key) {
                    u.search();
                }
                Ok(())
            }
        }
    }

    fn finish(&mut self, job: Job) -> Result<()> {
        match job {
            Job::Sessions { project, result } => {
                let threads = self.db.threads()?;
                if let Some(Modal::Import(i)) = &mut self.modal
                    && i.project.id == project
                {
                    let is_new = |s: &Session| {
                        let mut known = threads.iter().filter_map(|t| t.session_id.as_ref());
                        !known.any(|id| *id == s.id)
                    };
                    i.load = result
                        .map(|all| all.into_iter().filter(is_new).collect())
                        .into();
                }
                Ok(())
            }
            Job::Archived {
                thread,
                saved,
                result,
            } => {
                if !saved {
                    archive::undo(&self.db, &thread)?;
                    self.refresh()?;
                }
                result
            }
            Job::Named { thread, result } => {
                self.naming.remove(&thread.id);
                self.db.set_generated_title(&thread, &result?)?;
                self.refresh()
            }
            Job::PullRequests { watch, found } => {
                self.watch = Some(watch);
                let mut changed = false;
                for f in found {
                    if self.db.set_pr(&f.thread, &f.url)? {
                        // What the last one needed is of no use.
                        self.db.forget_follow_ups(&f.thread, pr::SOURCE)?;
                        changed = true;
                    }
                }
                if changed {
                    self.prs_asked = None;
                    self.refresh()?;
                }
                Ok(())
            }
            Job::PrStates { standings, result } => {
                self.asking_prs = false;
                let mut raised = Vec::new();
                for (url, standing) in standings {
                    self.pr_states.insert(url.clone(), standing.state);
                    let Some(needs) = standing.needs else {
                        continue;
                    };
                    let listed = self.threads.iter().filter(|t| {
                        t.lifecycle != Lifecycle::Archived && t.pr_url.as_ref() == Some(&url)
                    });
                    let ids: Vec<String> = listed.map(|t| t.id.clone()).collect();
                    for id in ids {
                        if self.db.report_follow_ups(&id, pr::SOURCE, &needs)? {
                            raised.push(id);
                        }
                    }
                }
                if !raised.is_empty() {
                    self.refresh()?;
                    self.auto_follow_up(&raised)?;
                }
                // Once is enough: without gh or a network it fails every time.
                if result.is_err() && !self.prs_failed {
                    self.prs_failed = true;
                    return result.wrap_err("no pull request colors");
                }
                Ok(())
            }
            Job::Opened(result) => result,
            Job::Repos(repos) => {
                let folders = match &mut self.modal {
                    Some(Modal::AddProject(add)) => add,
                    Some(Modal::Move(m)) => &mut m.folders,
                    _ => return Ok(()),
                };
                folders.extend(repos);
                folders.loading = false;
                Ok(())
            }
        }
    }
}

fn config_changed() -> Option<SystemTime> {
    std::fs::metadata(config::path()).ok()?.modified().ok()
}

/// tmux would start in another folder without a word.
fn check_folder(dir: &str) -> Result<()> {
    if !Path::new(dir).is_dir() {
        bail!("there is no folder {dir}");
    }
    Ok(())
}

/// Key, label, and when the thread comes back.
pub fn snooze_options() -> Result<Vec<(char, &'static str, i64)>> {
    let now = jiff::ZonedDateTime::now();
    let morning = |days: i64| -> Result<i64> {
        let day = now.date().checked_add(jiff::Span::new().days(days))?;
        let at = day
            .at(9, 0, 0, 0)
            .to_zoned_datetime(now.time_zone().clone())?;
        Ok(at.timestamp().as_second())
    };
    let to_monday = 7 - i64::from(now.weekday().to_monday_zero_offset());
    let now = now.timestamp().as_second();
    Ok(vec![
        ('1', "1 hour", now + 3600),
        ('2', "3 hours", now + 3 * 3600),
        ('3', "until tomorrow 09:00", morning(1)?),
        ('4', "until Monday 09:00", morning(to_monday)?),
    ])
}

/// Where a key moves the selection in a list that is searched by typing. None for other keys.
fn pick(key: KeyEvent, at: usize, len: usize) -> Option<usize> {
    let by = match key.code {
        KeyCode::Down => 1,
        KeyCode::Up => -1,
        KeyCode::PageDown => 10,
        KeyCode::PageUp => -10,
        _ => return None,
    };
    Some(at.saturating_add_signed(by).min(len.saturating_sub(1)))
}

/// The next index in a list that wraps around.
fn step(at: usize, by: isize, len: usize) -> usize {
    (at as isize + by).rem_euclid(len as isize) as usize
}

/// The new thread's prompt, which wraps long lines.
fn prompt_input() -> TextArea<'static> {
    let mut area = input("");
    area.set_wrap_mode(WrapMode::WordOrGlyph);
    area
}

fn input(text: &str) -> TextArea<'static> {
    let mut area = TextArea::default();
    area.insert_str(text);
    area.set_cursor_line_style(ratatui::style::Style::default());
    area
}

/// A one-line field's text.
fn text(area: &TextArea) -> String {
    area.lines().join(" ").trim().to_string()
}

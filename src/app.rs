//! The sidebar's state, and what its keys do.

use crate::{
    archive, claude,
    config::{self, Config},
    db::{self, Db, Lifecycle, Mode, Project, Status, Thread, Turn},
    diff::{self, Comment, Source},
    fuzzy, git,
    new::{self, New, Worktree},
    pr,
    session::{self, Session},
    tmux::Screen,
    ui,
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
use ratatui_textarea::TextArea;
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(100);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How often GitHub is asked about the pull requests.
const PR_INTERVAL: Duration = Duration::from_secs(30);
const NOTICE_TIME: Duration = Duration::from_secs(6);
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
    AddProject(TextArea<'static>),
    Snooze,
    NewThread(Box<Form>),
    Import(Box<Import>),
    Archive(Box<Archive>),
    Unarchive(Box<Unarchive>),
    Diff(Box<DiffView>),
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
    pub branch: TextArea<'static>,
    pub base: TextArea<'static>,
    pub error: Option<String>,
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
        fields.push(Field::Chrome);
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

pub struct DiffView {
    pub thread: Thread,
    pub turns: Vec<Turn>,
    /// Other threads work in the same folder.
    pub shared: bool,
    pub source: Source,
    pub load: Load<diff::File>,
    pub file: usize,
    pub line: usize,
    pub top: usize,
    pub left: usize,
    /// The other end of the selection.
    pub anchor: Option<usize>,
    pub comment: Option<TextArea<'static>>,
    /// Rows of diff that fit on screen, as of the last draw.
    pub height: usize,
}

impl DiffView {
    pub fn current(&self) -> Option<&diff::File> {
        match &self.load {
            Load::Ready(files) => files.get(self.file),
            _ => None,
        }
    }

    pub fn selection(&self) -> std::ops::RangeInclusive<usize> {
        let other = self.anchor.unwrap_or(self.line);
        self.line.min(other)..=self.line.max(other)
    }

    fn move_line(&mut self, by: isize) {
        let last = self
            .current()
            .map_or(0, |f| f.lines.len().saturating_sub(1));
        self.line = self.line.saturating_add_signed(by).min(last);
        self.scroll();
    }

    fn scroll(&mut self) {
        let height = self.height.max(1);
        self.top = self
            .top
            .clamp((self.line + 1).saturating_sub(height), self.line);
    }

    fn move_file(&mut self, by: isize) {
        if let Load::Ready(files) = &self.load
            && !files.is_empty()
        {
            self.file = step(self.file, by, files.len());
            (self.line, self.top, self.left, self.anchor) = (0, 0, 0, None);
        }
    }
}

/// Results from work done in the background.
enum Job {
    Diff {
        thread: String,
        source: Source,
        result: Result<Vec<diff::File>>,
    },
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
        states: HashMap<String, pr::State>,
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
    screen: Screen,
    pub projects: Vec<Project>,
    /// The built-in project that holds the threads without one. It is always last in `projects`.
    scratch: i64,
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
    pub comments: HashMap<String, Vec<Comment>>,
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
    quit: bool,
}

impl App {
    pub fn new(db: Db, cfg: Config, screen: Screen) -> Result<Self> {
        let selected = db.selected()?.map(Sel::Thread);
        let scratch = new::scratch_project(&db)?;
        let mut app = Self {
            db,
            cfg,
            screen,
            projects: Vec::new(),
            scratch,
            threads: Vec::new(),
            selected,
            show_all: false,
            filter: None,
            top: 0,
            scrolled: false,
            lines: Vec::new(),
            modal: None,
            notice: None,
            comments: HashMap::new(),
            naming: HashSet::new(),
            watch: Some(pr::Watch::default()),
            pr_states: HashMap::new(),
            prs_asked: None,
            asking_prs: false,
            prs_failed: false,
            jobs: mpsc::channel(),
            viewed: true,
            needing: HashSet::new(),
            quit: false,
        };
        app.poll()?;
        app.needing = app.needing_now();
        Ok(app)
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
        // Read before the panes: `ao new` can start an agent in between, which would look gone.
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
            let (states, result) = pr::states(&urls);
            let _ = done.send(Job::PrStates { states, result });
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
        self.projects = self.db.projects()?;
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
        let project = self.projects.iter().find(|p| p.id == t.project_id);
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
                    Some(Modal::Unarchive(u)) => u.search(),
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
                Some(Modal::Diff(_) | Modal::Import(_) | Modal::Unarchive(_)),
                MouseEventKind::ScrollDown,
            ) => self.handle_key(KeyCode::Down.into()),
            (
                Some(Modal::Diff(_) | Modal::Import(_) | Modal::Unarchive(_)),
                MouseEventKind::ScrollUp,
            ) => self.handle_key(KeyCode::Up.into()),
            _ => Ok(()),
        }
    }

    fn text_input(&mut self) -> Option<&mut TextArea<'static>> {
        match self.modal.as_mut()? {
            Modal::Search(i) | Modal::Rename(i) | Modal::AddProject(i) => Some(i),
            Modal::Diff(d) => d.comment.as_mut(),
            Modal::NewThread(f) => match f.field {
                Field::Prompt => Some(&mut f.prompt),
                Field::Branch => Some(&mut f.branch),
                Field::Base => Some(&mut f.base),
                _ => None,
            },
            Modal::Import(i) => Some(&mut i.filter),
            Modal::Unarchive(u) => Some(&mut u.filter),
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
            Some(Modal::Snooze) => self.snooze_key(key),
            Some(Modal::NewThread(_)) => self.form_key(key),
            Some(Modal::Import(_)) => self.import_key(key),
            Some(Modal::Archive(_)) => self.archive_key(key),
            Some(Modal::Unarchive(_)) => self.unarchive_key(key),
            Some(Modal::Diff(_)) => self.diff_key(key),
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
            KeyCode::Char('a') => {
                let here = std::env::current_dir()?.to_string_lossy().into_owned();
                let path = git::toplevel(&here).unwrap_or(here);
                self.open(Modal::AddProject(input(&path)))?;
            }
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
            KeyCode::Char('v') => {
                self.show_all = !self.show_all;
                self.refresh()?;
            }
            KeyCode::Char('/') => {
                let text = self.filter.take().map(|(text, _)| text).unwrap_or_default();
                self.open(Modal::Search(input(&text)))?;
                self.update_search()?;
            }
            KeyCode::Char('D') => self.archive()?,
            KeyCode::Char('A') => self.unarchive()?,
            KeyCode::Char('d') => self.open_diff()?,
            KeyCode::Char('l') => {
                let t = self.thread()?;
                let dir = git::toplevel(&t.cwd)
                    .ok_or_else(|| eyre!("not in a git repository: {}", t.cwd))?;
                self.screen.popup(&dir, &["lazygit"])?;
            }
            KeyCode::Char('e') => self.open_editor()?,
            KeyCode::Char('t') => self.open_terminal()?,
            KeyCode::Char('p') => self.open_pr()?,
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
        let editor = std::env::var("EDITOR").unwrap_or_default();
        if editor.trim().is_empty() {
            bail!("$EDITOR is not set");
        }
        // Through a shell, as it can have arguments. An error stays on screen.
        let command = format!("{editor} || {{ echo 'Press enter to close.'; read -r _; }}");
        self.screen.popup(&dir, &["sh", "-c", &command])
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
        if matches!(
            t.status,
            Status::Working | Status::Background | Status::Waiting | Status::Starting
        ) {
            bail!("the agent is still busy: stop it with x first");
        }
        self.db.settle(&t.id)?;
        self.screen.close_terminal(&t.id);
        self.stop(&t)?;
        self.say(format!("Settled \"{}\"", t.title));
        Ok(())
    }

    /// Have Claude name the thread after its conversation.
    fn name(&mut self, t: Thread) -> Result<()> {
        if t.session_id.is_none() {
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

    fn project_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::AddProject(field)) = &mut self.modal else {
            return Ok(());
        };
        match key.code {
            KeyCode::Esc => self.close_modal(),
            KeyCode::Enter => {
                let path = std::fs::canonicalize(config::expand_home(&text(field)))
                    .ok()
                    .filter(|p| p.is_dir())
                    .ok_or_else(|| eyre!("there is no such folder"))?;
                let name = path.file_name().unwrap_or(path.as_os_str());
                let id = self
                    .db
                    .add_project(&name.to_string_lossy(), &path.to_string_lossy())?;
                self.close_modal()?;
                self.selected = Some(Sel::Project(id));
                self.refresh()
            }
            _ => {
                field.input(key);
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
            prompt: input(""),
            branch: input(""),
            base: input(""),
            error: None,
        };
        form.set_project(project, &self.projects);
        self.open(Modal::NewThread(Box::new(form)))
    }

    fn form_key(&mut self, key: KeyEvent) -> Result<()> {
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

    /// Create the thread the form describes, and start it.
    fn create(&mut self) -> Result<()> {
        let Some(Modal::NewThread(form)) = &self.modal else {
            return Ok(());
        };
        let project = &self.projects[form.project];
        let (branch, base) = (text(&form.branch), text(&form.base));
        let t = new::create(
            &self.db,
            &New {
                project,
                scratch: project.id == self.scratch,
                mode: form.mode,
                chrome: form.chrome,
                prompt: form.prompt.lines().join("\n").trim(),
                worktree: (form.worktree == Some(true)).then_some(Worktree {
                    branch: Some(branch.as_str()).filter(|b| !b.is_empty()),
                    base: &base,
                }),
            },
        )?;
        self.close_modal()?;
        self.selected = Some(Sel::Thread(t.id.clone()));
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
            if threads.clone().any(|t| t.lifecycle != Lifecycle::Archived) {
                bail!("it still has snoozed or settled threads: press v to list them");
            }
            if threads.next().is_some() {
                bail!("it still has archived threads: ao thread delete removes them");
            }
            self.db.delete_project(id)?;
            self.say("Removed the project from the list; its files are untouched");
            return self.refresh();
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

    // Diffs

    fn open_diff(&mut self) -> Result<()> {
        let thread = self.thread()?;
        if git::toplevel(&thread.cwd).is_none() {
            bail!("not in a git repository: {}", thread.cwd);
        }
        let turns = self.db.turns(&thread.id)?;
        let mut others = self.threads.iter().filter(|t| t.id != thread.id);
        let shared = others.any(|t| t.cwd == thread.cwd);
        self.open(Modal::Diff(Box::new(DiffView {
            thread,
            turns,
            shared,
            source: Source::Uncommitted,
            load: Load::Loading,
            file: 0,
            line: 0,
            top: 0,
            left: 0,
            anchor: None,
            comment: None,
            height: 0,
        })))?;
        self.load_diff(Source::Uncommitted);
        Ok(())
    }

    fn load_diff(&mut self, source: Source) {
        let Some(Modal::Diff(d)) = &mut self.modal else {
            return;
        };
        d.source = source;
        d.load = Load::Loading;
        (d.file, d.line, d.top, d.left, d.anchor) = (0, 0, 0, 0, None);
        let (t, turns, done) = (d.thread.clone(), d.turns.clone(), self.jobs.0.clone());
        std::thread::spawn(move || {
            let result = diff::load(&t, &turns, source);
            let thread = t.id;
            let _ = done.send(Job::Diff {
                thread,
                source,
                result,
            });
        });
    }

    fn diff_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(Modal::Diff(d)) = &mut self.modal else {
            return Ok(());
        };
        if let Some(field) = &mut d.comment {
            match key.code {
                KeyCode::Esc => d.comment = None,
                KeyCode::Enter if key.modifiers.is_empty() => {
                    let comment = field.lines().join("\n").trim().to_string();
                    d.comment = None;
                    self.add_comment(comment);
                }
                KeyCode::Enter => field.insert_newline(),
                _ => drop(field.input(key)),
            }
            return Ok(());
        }
        let page = (d.height / 2).max(1) as isize;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let last_turn = d.turns.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc if d.anchor.is_some() => d.anchor = None,
            KeyCode::Esc | KeyCode::Char('q') => return self.close_modal(),
            KeyCode::Char('d') if ctrl => d.move_line(page),
            KeyCode::Char('u') if ctrl => d.move_line(-page),
            KeyCode::PageDown => d.move_line(page * 2),
            KeyCode::PageUp => d.move_line(-page * 2),
            KeyCode::Char('j') | KeyCode::Down => d.move_line(1),
            KeyCode::Char('k') | KeyCode::Up => d.move_line(-1),
            KeyCode::Char('g') | KeyCode::Home => d.move_line(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => d.move_line(isize::MAX),
            KeyCode::Char('h') | KeyCode::Left => d.left = d.left.saturating_sub(8),
            KeyCode::Char('l') | KeyCode::Right => d.left += 8,
            KeyCode::Char('J') | KeyCode::Tab => d.move_file(1),
            KeyCode::Char('K') | KeyCode::BackTab => d.move_file(-1),
            KeyCode::Char('v') => {
                d.anchor = d.anchor.is_none().then_some(d.line);
            }
            KeyCode::Char('1') => self.load_diff(Source::Uncommitted),
            KeyCode::Char('2') => self.load_diff(Source::Turn(last_turn)),
            KeyCode::Char('3') => self.load_diff(Source::Branch),
            KeyCode::Char('r') => {
                let source = d.source;
                self.load_diff(source);
            }
            KeyCode::Char('[') => {
                if let Source::Turn(i @ 1..) = d.source {
                    self.load_diff(Source::Turn(i - 1));
                }
            }
            KeyCode::Char(']') => {
                if let Source::Turn(i) = d.source
                    && i < last_turn
                {
                    self.load_diff(Source::Turn(i + 1));
                }
            }
            KeyCode::Char('c') if d.current().is_some_and(|f| !f.lines.is_empty()) => {
                d.comment = Some(input(""));
            }
            KeyCode::Char('x') => self.remove_comment(),
            KeyCode::Char('S') => self.send_comments()?,
            _ => {}
        }
        Ok(())
    }

    fn add_comment(&mut self, text: String) {
        let Some(Modal::Diff(d)) = &mut self.modal else {
            return;
        };
        let rows = d.selection();
        if let Some(file) = d.current().filter(|_| !text.is_empty()) {
            let comment = Comment {
                source: d.source,
                path: file.path.clone(),
                quote: file.lines[rows.clone()].to_vec(),
                rows,
                text,
            };
            let id = d.thread.id.clone();
            d.anchor = None;
            self.comments.entry(id).or_default().push(comment);
        }
    }

    /// Remove the comments on the current line.
    fn remove_comment(&mut self) {
        if let Some(Modal::Diff(d)) = &self.modal
            && let Some(file) = d.current()
            && let Some(comments) = self.comments.get_mut(&d.thread.id)
        {
            comments.retain(|c| !(c.is_on(d.source, file) && c.rows.contains(&d.line)));
        }
    }

    /// Put the comments in the agent's input box. The user sends them, as there may be a
    /// half-written prompt in it.
    fn send_comments(&mut self) -> Result<()> {
        let Some(Modal::Diff(d)) = &self.modal else {
            return Ok(());
        };
        let id = d.thread.id.clone();
        let comments = self.comments.get(&id).filter(|c| !c.is_empty());
        let message = diff::message(comments.ok_or_else(|| eyre!("no comments yet: c adds one"))?);
        // The thread may have changed since the diff was opened.
        let t = self
            .db
            .thread(&id)?
            .ok_or_else(|| eyre!("the thread is gone"))?;
        let Some(pane) = t.pane_id else {
            bail!("the agent isn't running: go back and resume it first");
        };
        if matches!(t.status, Status::Waiting | Status::Starting) {
            bail!("the agent is asking something: answer it first");
        }
        self.close_modal()?;
        self.screen.paste(&pane, &message)?;
        self.screen.focus_agent()?;
        self.comments.remove(&id);
        self.say("Comments are in the input box: press enter there to send");
        Ok(())
    }

    fn finish(&mut self, job: Job) -> Result<()> {
        match job {
            Job::Diff {
                thread,
                source,
                result,
            } => {
                // The user may have moved on to another diff.
                if let Some(Modal::Diff(d)) = &mut self.modal
                    && d.thread.id == thread
                    && d.source == source
                {
                    d.load = result.into();
                }
                Ok(())
            }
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
                    changed |= self.db.set_pr(&f.thread, &f.url)?;
                }
                if changed {
                    self.prs_asked = None;
                    self.refresh()?;
                }
                Ok(())
            }
            Job::PrStates { states, result } => {
                self.asking_prs = false;
                self.pr_states.extend(states);
                // Once is enough: without gh or a network it fails every time.
                if result.is_err() && !self.prs_failed {
                    self.prs_failed = true;
                    return result.wrap_err("no pull request colors");
                }
                Ok(())
            }
            Job::Opened(result) => result,
        }
    }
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

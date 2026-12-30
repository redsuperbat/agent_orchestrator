//! Creating threads and starting their agents, from the sidebar or with `ao thread create`.

use crate::{
    claude,
    config::{self, Config},
    db::{self, Db, Mode, NewThread, Project, Thread},
    git,
    hook::THREAD_VAR,
    schedule, tmux,
};
use color_eyre::{
    Result,
    eyre::{Context, bail, eyre},
};
use std::path::Path;

/// Start a thread in the background, now or later. Agents can run this too.
#[derive(clap::Args)]
pub struct Args {
    /// What to ask the new thread's agent. It knows nothing about the current conversation.
    prompt: String,
    /// A project's name or folder [default: the current thread's project, or the one this folder
    /// is in].
    #[arg(short, long)]
    project: Option<String>,
    /// Work in a new git worktree instead of the project's folder.
    #[arg(short, long)]
    worktree: bool,
    /// The worktree's new branch [default: named after the prompt].
    #[arg(long, requires = "worktree")]
    branch: Option<String>,
    /// What the new branch starts from [default: what the project's folder has checked out].
    #[arg(long, requires = "worktree")]
    base: Option<String>,
    /// Turn on Claude in Chrome, so the agent can use the browser.
    #[arg(long)]
    chrome: bool,
    /// Start at this time instead of now: 18:00, "tomorrow 9:00", "2026-12-31 09:00", or 2h for
    /// two hours from now. ISO 8601 works too, such as 2026-12-31T09:00:00+01:00. ao has to be open then, or starts it when it is opened next.
    #[arg(long, value_name = "TIME")]
    at: Option<String>,
}

pub fn run(args: &Args) -> Result<()> {
    let prompt = args.prompt.trim();
    if prompt.is_empty() {
        bail!("the prompt is empty");
    }
    let start_at = args.at.as_deref().map(schedule::parse).transpose()?;
    // Asked first, so nothing is created when tmux can't be reached. The sidebar starts a
    // scheduled one.
    let size = match start_at {
        Some(_) => None,
        None => Some(tmux::own_size()?),
    };
    let cfg = Config::load()?;
    let db = Db::open(&config::data_dir())?;
    let scratch = scratch_project(&db)?;
    let caller = match std::env::var(THREAD_VAR) {
        Ok(id) => db.thread(&id)?,
        Err(_) => None,
    };
    let project = find_project(&db.projects()?, args.project.as_deref(), caller.as_ref())?;
    let base = args.base.clone().unwrap_or_else(|| base(&project.path));
    let t = create(
        &db,
        &New {
            project: &project,
            scratch: project.id == scratch,
            // An agent that has to ask can't start one that doesn't.
            mode: caller.map_or(cfg.mode, |t| t.mode),
            chrome: args.chrome,
            prompt,
            start_at,
            worktree: args.worktree.then_some(Worktree {
                branch: args.branch.as_deref(),
                base: &base,
            }),
        },
    )?;
    if let Some(size) = size {
        launch(&db, &t, &size)?;
        println!("Started \"{}\" in {}", t.title, t.cwd);
    }
    if let Some(at) = start_at {
        let at = schedule::describe(at);
        println!("Scheduled \"{}\" for {at} in {}", t.title, t.cwd);
    }
    if let Some(branch) = &t.branch {
        println!("on the new branch {branch}, from {base}");
    }
    if start_at.is_some() && !schedule::sidebar_runs() {
        println!("ao is not open: it has to be then, or starts the thread when you open it next");
    }
    Ok(())
}

fn find_project(
    projects: &[Project],
    wanted: Option<&str>,
    caller: Option<&Thread>,
) -> Result<Project> {
    let Some(wanted) = wanted else {
        if let Some(p) = caller.and_then(|t| projects.iter().find(|p| p.id == t.project_id)) {
            return Ok(p.clone());
        }
        let here = std::env::current_dir()?;
        let around = projects.iter().filter(|p| here.starts_with(&p.path));
        return around
            .max_by_key(|p| p.path.len())
            .cloned()
            .ok_or_else(|| eyre!("this folder is in no project: pick one with --project"));
    };
    named_project(projects, wanted)
}

/// The project in this folder, or else with this name.
pub fn named_project(projects: &[Project], wanted: &str) -> Result<Project> {
    let path = std::fs::canonicalize(config::expand_home(wanted)).ok();
    let at_path = |p: &&Project| path.as_deref() == Some(Path::new(&p.path));
    if let Some(p) = projects.iter().find(at_path) {
        return Ok(p.clone());
    }
    let named: Vec<&Project> = projects.iter().filter(|p| p.name == wanted).collect();
    match named[..] {
        [p] => Ok(p.clone()),
        [] => {
            let names: Vec<&str> = projects.iter().map(|p| p.name.as_str()).collect();
            bail!("there is no project {wanted}, only: {}", names.join(", "))
        }
        _ => bail!("several projects are called {wanted}: give the folder instead"),
    }
}

/// The built-in project that holds the threads without one.
pub fn scratch_project(db: &Db) -> Result<i64> {
    let dir = config::scratch_dir();
    std::fs::create_dir_all(&dir)?;
    db.add_project("No project", &dir.canonicalize()?.to_string_lossy())
}

/// What a new worktree in this folder's repository starts from, unless told otherwise.
pub fn base(path: &str) -> String {
    git::branch(path).unwrap_or("HEAD".into())
}

pub struct New<'a> {
    pub project: &'a Project,
    /// The project is the built-in one, where each thread gets a folder.
    pub scratch: bool,
    pub mode: Mode,
    /// Turn on Claude in Chrome. Otherwise Claude's own settings decide.
    pub chrome: bool,
    pub prompt: &'a str,
    /// When it is to start, if not now.
    pub start_at: Option<i64>,
    pub worktree: Option<Worktree<'a>>,
}

pub struct Worktree<'a> {
    /// Named after the prompt when None.
    pub branch: Option<&'a str>,
    pub base: &'a str,
}

/// Add a thread, without starting it.
pub fn create(db: &Db, new: &New) -> Result<Thread> {
    if new.start_at.is_some() && new.prompt.is_empty() {
        bail!("a thread that starts later needs a prompt");
    }
    let path = &new.project.path;
    let title = db::title_from(new.prompt);
    let (mut cwd, mut branch, mut base) = (path.clone(), None, None);
    if let Some(w) = &new.worktree {
        let top = git::toplevel(path).ok_or_else(|| eyre!("{path} is not in a git repository"))?;
        let name = w
            .branch
            .map(String::from)
            .or_else(|| title.as_deref().and_then(slug))
            .unwrap_or_else(|| format!("thread-{}", short_id()));
        git::check_worktree(&top, &name, w.base)?;
        cwd = git::worktree_path(&top, &name);
        // Its branch and worktree are only made when it starts.
        let threads = db.threads()?;
        let mut scheduled = threads.iter().filter(|t| t.start_at.is_some());
        if let Some(t) = scheduled.find(|t| t.cwd == cwd) {
            bail!("branch {name} is for the scheduled thread \"{}\"", t.title);
        }
        (branch, base) = (Some(name), Some(w.base));
    } else if new.scratch {
        let name = title.as_deref().and_then(slug);
        let name = name.as_deref().unwrap_or("thread");
        cwd = format!("{path}/{name}-{}", short_id());
        std::fs::create_dir(&cwd).wrap_err_with(|| format!("creating {cwd}"))?;
        // When this fails, Claude asks the user instead.
        let _ = claude::trust(&cwd);
    }
    let id = db.add_thread(&NewThread {
        project_id: new.project.id,
        title: title
            .as_deref()
            .or(branch.as_deref())
            .unwrap_or("new thread"),
        mode: new.mode,
        chrome: new.chrome,
        cwd: &cwd,
        branch: branch.as_deref(),
        base_ref: base,
        owns_worktree: branch.is_some(),
        prompt: (!new.prompt.is_empty()).then_some(new.prompt),
        start_at: new.start_at,
    })?;
    db.thread(&id)?.ok_or_else(|| eyre!("the thread is gone"))
}

/// Start the thread's agent in the background, in a pane of this size.
pub fn launch(db: &Db, t: &Thread, size: &str) -> Result<()> {
    let project = db.project_of(&t.id)?;
    // A new worktree doesn't exist yet.
    let cwd = if t.needs_setup { &project.path } else { &t.cwd };
    if !Path::new(cwd).is_dir() {
        bail!("{cwd} no longer exists");
    }
    db.launching(&t.id)?;
    match tmux::start(&t.id, &t.title, cwd, size) {
        Ok(pane) => db.set_pane(&t.id, &pane),
        Err(e) => {
            db.stopped(&t.id)?;
            Err(e)
        }
    }
}

fn short_id() -> String {
    uuid::Uuid::new_v4().to_string()[..4].into()
}

/// A branch name from a title: its first few words.
fn slug(title: &str) -> Option<String> {
    let words: Vec<String> = title
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(5)
        .map(String::from)
        .collect();
    (!words.is_empty()).then(|| words.join("-"))
}

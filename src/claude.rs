//! Everything specific to Claude Code: how to start it, and what its hooks mean.

use crate::{
    config,
    db::{self, Status, Thread},
    run::in_env,
};
use color_eyre::{
    Result,
    eyre::{Context, bail, eyre},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

/// Events to report. Passed at launch, so the user's own settings stay untouched; Claude runs
/// these next to any hooks found there.
const EVENTS: [&str; 10] = [
    "SessionStart",
    "UserPromptSubmit",
    "PermissionRequest",
    "PostToolUse",
    "PostToolUseFailure",
    "Notification",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SessionEnd",
];

/// What the agent is told about ao. Claude keeps this as it was when the session started, so it
/// can't hold anything that changes, such as where ao is.
const ABOUT_AO: &str = "This session is a thread in ao, which runs many Claude Code sessions side \
    by side. When the user asks for a new thread, start it with `ao thread create \"<prompt>\"`. Its \
    agent works on its own and sees nothing of this conversation, so put everything it needs in the \
    prompt. `ao thread create --help` lists the options, such as a git worktree, another project or a \
    time to start at. \
    Don't start threads the user didn't ask for. `ao thread --help` shows how to list, resume, \
    move to another folder, give Chrome to, archive, restore and delete threads, and `ao project --help` how to \
    add, list, archive and restore projects. Archive or delete one only when the user asks.";

fn about(t: &Thread) -> String {
    format!("{ABOUT_AO} This thread's ID is {}.", t.short_id())
}

fn settings(ao: &Path) -> String {
    let command = format!("{} hook", quote(&ao.to_string_lossy()));
    let hooks: serde_json::Map<String, Value> = EVENTS
        .iter()
        .map(|event| {
            let hook = json!({ "type": "command", "command": command, "timeout": 20 });
            (event.to_string(), json!([{ "hooks": [hook] }]))
        })
        .collect();
    json!({ "hooks": hooks }).to_string()
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Arguments that start the thread's session, or continue it once it has had a prompt. A clone
/// starts with a copy of the session it was cloned from.
pub fn args(t: &Thread, ao: &Path) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if let Some(id) = t.conversation() {
        args.extend(["--resume".into(), id.clone()]);
    }
    if t.session_id.is_none() {
        if t.forked_from.is_some() {
            args.push("--fork-session".into());
        }
        args.extend(["--session-id".into(), uuid::Uuid::new_v4().to_string()]);
    }
    args.extend([
        "--permission-mode".into(),
        t.mode.as_str().into(),
        "--settings".into(),
        settings(ao),
        "--append-system-prompt".into(),
        about(t),
    ]);
    if t.chrome {
        args.push("--chrome".into());
    }
    if let Some(prompt) = &t.initial_prompt {
        args.extend(["--".into(), prompt.clone()]);
    }
    args
}

/// Claude's lock on its state file: a folder next to it, there while someone writes.
struct Lock(PathBuf);

impl Lock {
    fn take(file: &Path) -> Result<Self> {
        let mut dir = file.as_os_str().to_owned();
        dir.push(".lock");
        let dir = PathBuf::from(dir);
        let start = Instant::now();
        loop {
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                // Claude holds it for a few milliseconds. The sidebar waits for this.
                Err(e)
                    if e.kind() == ErrorKind::AlreadyExists
                        && start.elapsed() < Duration::from_secs(1) =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(e).wrap_err_with(|| format!("locking {}", file.display())),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

/// Record that the user trusts this folder, so Claude doesn't ask when it starts there. Only for
/// folders that ao made and that are still empty.
pub fn trust(dir: &str) -> Result<()> {
    let path = config::claude_state();
    if !path.exists() {
        // Claude has never run, and sets itself up first.
        return Ok(());
    }
    let _lock = Lock::take(&path)?;
    // It can be a link to where the user keeps their settings.
    let path = path.canonicalize()?;
    let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let projects = state
        .as_object_mut()
        .ok_or_else(|| eyre!("{} holds no settings", path.display()))?
        .entry("projects")
        .or_insert_with(|| json!({}));
    let project = projects
        .as_object_mut()
        .ok_or_else(|| eyre!("{} lists no projects", path.display()))?
        .entry(dir)
        .or_insert_with(|| json!({}));
    project["hasTrustDialogAccepted"] = true.into();

    // Replaced in one step, as running agents read it at any time.
    let new = path.with_extension(format!("json.tmp.ao.{}", std::process::id()));
    let write = || -> Result<()> {
        // It can hold secrets.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(&state)?)?;
        file.set_permissions(fs::metadata(&path)?.permissions())?;
        file.sync_all()?;
        Ok(fs::rename(&new, &path)?)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })
}

/// Ask Claude what the thread is about now. It reads a copy of the conversation that isn't saved,
/// so the session stays as it is, even while its agent works. It gets no tools, whatever the
/// thread's mode, and a small model, as this runs often.
pub fn name(t: &Thread, program: &str) -> Result<String> {
    let session = t
        .conversation()
        .ok_or_else(|| eyre!("nothing to name it after yet"))?;
    if !Path::new(&t.cwd).is_dir() {
        bail!("{} no longer exists", t.cwd);
    }
    let prompt = format!(
        "Name this conversation after what is being worked on right now, in 2 to 6 words, so it \
         can be told apart in a list. It is now called {:?}: repeat that if it is short and still \
         fits. Do not continue the work. Reply with the name only.",
        t.title
    );
    let out = in_env(&t.cwd, program)
        .args(["--print", "--resume", session, "--fork-session"])
        .args(["--no-session-persistence", "--model", "haiku"])
        .args(["--tools", "", "--strict-mcp-config"])
        // The user's hooks are meant for their own sessions.
        .args(["--settings", r#"{"disableAllHooks":true}"#])
        .args(["--", &prompt])
        .stdin(Stdio::null())
        .output()
        .wrap_err_with(|| format!("could not start {program}"))?;
    let answer = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        // Claude prints its own errors as the answer.
        let error = String::from_utf8_lossy(&out.stderr);
        let reason = [answer.trim(), error.trim()]
            .into_iter()
            .find(|s| !s.is_empty());
        bail!("could not name it: {}", reason.unwrap_or("Claude failed"));
    }
    db::title_from(answer.trim().trim_matches(['"', '*', '`', '.']))
        .ok_or_else(|| eyre!("Claude gave no name"))
}

/// What Claude sends a hook on stdin; only the parts used here.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Event {
    pub hook_event_name: String,
    pub session_id: String,
    pub prompt: String,
    pub source: String,
    pub reason: String,
    pub notification_type: String,
    pub last_assistant_message: Option<String>,
    /// What still runs when a turn ends: commands, monitors, subagents. Each starts a turn when
    /// it has news.
    pub background_tasks: Vec<Value>,
    /// Prompts that Claude will send itself later.
    pub session_crons: Vec<Value>,
    /// Set when a subagent caused the event.
    pub agent_id: Option<String>,
}

impl Event {
    /// The thread's new status, or None when this event doesn't change it.
    pub fn status(&self, current: Status) -> Option<Status> {
        let new = match self.hook_event_name.as_str() {
            // Also covers questions: those ask for permission as a tool.
            "PermissionRequest" => Status::Waiting,
            "Notification" if self.notification_type == "elicitation_dialog" => Status::Waiting,
            // A background subagent can use tools after the turn is done.
            "PostToolUse" | "PostToolUseFailure"
                if self.agent_id.is_none() || current == Status::Waiting =>
            {
                Status::Working
            }
            _ if self.agent_id.is_some() => return None,
            // Compacting happens in the middle of a turn.
            "SessionStart" if self.source != "compact" => Status::Ready,
            "UserPromptSubmit" => Status::Working,
            "Stop" if !self.background_tasks.is_empty() || !self.session_crons.is_empty() => {
                Status::Background
            }
            "Stop" => Status::Done,
            "StopFailure" => Status::Failed,
            "Interrupt" => Status::Interrupted,
            "SessionEnd" if !matches!(self.reason.as_str(), "clear" | "resume") => Status::Stopped,
            _ => return None,
        };
        (new != current).then_some(new)
    }
}

/// What a background task had to say, when that started the turn instead of the user.
pub fn task_news(prompt: &str) -> Option<&str> {
    let news = prompt.trim_start().strip_prefix("<task-notification>")?;
    let summary = news.split_once("<summary>")?.1.split_once("</summary>")?.0;
    Some(summary.trim())
}

/// A prompt as the user wrote it: Claude puts tags around pasted text.
pub fn without_tags(prompt: &str) -> String {
    let is_tag = |l: &str| {
        let l = l.trim();
        l == "</pasted_content>" || l.starts_with("<pasted_content") && l.ends_with('>')
    };
    let lines: Vec<&str> = prompt.lines().filter(|l| !is_tag(l)).collect();
    lines.join("\n").trim().to_string()
}

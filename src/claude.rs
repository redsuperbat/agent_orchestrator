//! Everything specific to Claude Code: how to start it, and what its hooks mean.

use crate::db::{Status, Thread};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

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

/// Arguments that start the thread's session, or continue it once it has had a prompt.
pub fn args(t: &Thread, ao: &Path) -> Vec<String> {
    let mut args: Vec<String> = match &t.session_id {
        Some(id) => vec!["--resume".into(), id.clone()],
        None => vec!["--session-id".into(), uuid::Uuid::new_v4().to_string()],
    };
    args.extend([
        "--permission-mode".into(),
        t.mode.as_str().into(),
        "--settings".into(),
        settings(ao),
    ]);
    if let Some(prompt) = &t.initial_prompt {
        args.extend(["--".into(), prompt.clone()]);
    }
    args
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
            "Stop" => Status::Done,
            "StopFailure" => Status::Failed,
            "Interrupt" => Status::Interrupted,
            "SessionEnd" if !matches!(self.reason.as_str(), "clear" | "resume") => Status::Stopped,
            _ => return None,
        };
        (new != current).then_some(new)
    }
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

//! Claude Code's own records of past sessions: finding a project's, and reading one.

use crate::{
    claude, config,
    db::{self, Mode},
};
use color_eyre::{Result, eyre::Context};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// Claude repeats a session's title and mode after every turn, so the end of the file has both.
const TAIL: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub title: String,
    /// The user named it.
    pub title_custom: bool,
    /// The folder it started in; Claude only finds it again from there.
    pub cwd: String,
    /// None when it isn't a mode ao knows.
    pub mode: Option<Mode>,
    pub updated_at: i64,
    file: PathBuf,
}

/// A prompt and the answer it got.
pub struct Turn {
    pub prompt: String,
    pub last_message: Option<String>,
    pub started_at: i64,
    pub ended_at: i64,
}

/// A line in a session's file; only the parts used here.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Record {
    r#type: String,
    cwd: Option<String>,
    entrypoint: Option<String>,
    timestamp: Option<String>,
    is_meta: bool,
    is_sidechain: bool,
    is_compact_summary: bool,
    tool_use_result: Option<IgnoredAny>,
    origin: Option<Origin>,
    message: Option<Message>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    permission_mode: Option<String>,
}

#[derive(Deserialize)]
struct Origin {
    kind: String,
}

#[derive(Deserialize)]
struct Message {
    content: Value,
}

impl Record {
    /// Lines that don't parse are skipped, as a running session may be writing the last one.
    fn parse(line: &[u8]) -> Option<Self> {
        serde_json::from_slice(line).ok()
    }

    fn text(&self) -> String {
        match self.message.as_ref().map(|m| &m.content) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(blocks)) => {
                let texts = blocks.iter().filter(|b| b["type"] == "text");
                let texts: Vec<&str> = texts.filter_map(|b| b["text"].as_str()).collect();
                texts.join("\n")
            }
            _ => String::new(),
        }
    }

    /// What the user asked, or None for everything else that is recorded as coming from them.
    fn prompt(&self) -> Option<String> {
        if self.r#type != "user"
            || self.is_meta
            || self.is_sidechain
            || self.is_compact_summary
            || self.tool_use_result.is_some()
        {
            return None;
        }
        let text = self.text();
        match &self.origin {
            Some(origin) if origin.kind != "human" => return None,
            // Output of local commands, and notes such as "[Request interrupted by user]".
            None if text.starts_with(['<', '[']) => return None,
            _ => {}
        }
        let prompt = command(&text).unwrap_or_else(|| claude::without_tags(&text));
        (!prompt.is_empty()).then_some(prompt)
    }

    fn at(&self) -> Option<i64> {
        let at: jiff::Timestamp = self.timestamp.as_ref()?.parse().ok()?;
        Some(at.as_second())
    }
}

/// A slash command as it was typed: Claude records its parts in tags.
fn command(text: &str) -> Option<String> {
    let tag = |name: &str| {
        let (_, rest) = text.split_once(&format!("<{name}>"))?;
        Some(rest.split_once(&format!("</{name}>"))?.0.trim())
    };
    if !text.starts_with("<command-") {
        return None;
    }
    let args = tag("command-args").unwrap_or_default();
    Some(format!("{} {args}", tag("command-name")?).trim().into())
}

/// The sessions started in these folders or below them, newest first. Leaves out those that can't
/// be resumed because their folder is gone or they never got a prompt, and those run by scripts.
pub fn list(roots: &[String]) -> Result<Vec<Session>> {
    let dir = config::claude_dir().join("projects");
    let folders = match std::fs::read_dir(&dir) {
        Ok(folders) => folders,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).wrap_err_with(|| format!("reading {}", dir.display())),
    };
    let prefixes: Vec<String> = roots.iter().map(|r| folder_name(r)).collect();
    let mut sessions = Vec::new();
    for folder in folders {
        let folder = folder?;
        let name = folder.file_name().to_string_lossy().into_owned();
        // Different paths can share a name, so the path in the file decides below.
        if !prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(folder.path()) else {
            continue;
        };
        for file in files {
            // One unreadable file shouldn't hide the others.
            if let Ok(Some(s)) = open(file?.path(), roots) {
                sessions.push(s);
            }
        }
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    Ok(sessions)
}

/// What Claude calls the folder with a path's sessions. It shortens long ones.
fn folder_name(path: &str) -> String {
    let dashed = path
        .encode_utf16()
        .map(|c| match u8::try_from(c) {
            Ok(c) if c.is_ascii_alphanumeric() => c as char,
            _ => '-',
        })
        .take(200);
    dashed.collect()
}

fn open(file: PathBuf, roots: &[String]) -> Result<Option<Session>> {
    let id = file.file_stem().unwrap_or_default().to_string_lossy();
    if file.extension().is_none_or(|e| e != "jsonl") || uuid::Uuid::parse_str(&id).is_err() {
        return Ok(None);
    }
    let id = id.into_owned();
    let mut reader = BufReader::new(File::open(&file)?);
    let (mut cwd, mut first) = (None, None);
    for line in reader.by_ref().split(b'\n') {
        let Some(r) = Record::parse(&line?) else {
            continue;
        };
        if cwd.is_none()
            && let Some(dir) = &r.cwd
        {
            let is_ours = roots.iter().any(|root| Path::new(dir).starts_with(root));
            let by_script = r.entrypoint.as_ref().is_some_and(|e| e.starts_with("sdk"));
            if !is_ours || by_script || !Path::new(dir).is_dir() {
                return Ok(None);
            }
            cwd = Some(dir.clone());
        }
        first = r.prompt();
        if first.is_some() {
            break;
        }
    }
    let (Some(cwd), Some(first)) = (cwd, first) else {
        return Ok(None);
    };

    let mut source = reader.into_inner();
    let meta = source.metadata()?;
    source.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    source.read_to_end(&mut tail)?;
    let (mut custom, mut generated, mut mode) = (None, None, None);
    for r in tail.split(|b| *b == b'\n').filter_map(Record::parse) {
        custom = r.custom_title.or(custom);
        generated = r.ai_title.or(generated);
        mode = r.permission_mode.or(mode);
    }
    let title_custom = custom.is_some();
    let title = custom.or(generated).filter(|t| !t.trim().is_empty());
    Ok(Some(Session {
        id,
        title: title
            .or_else(|| db::title_from(&first))
            .or_else(|| first.lines().next().map(String::from))
            .unwrap_or_default(),
        title_custom,
        cwd,
        mode: mode.and_then(|m| match m.as_str() {
            "default" => Some(Mode::Manual),
            m => Mode::ALL.into_iter().find(|mode| mode.as_str() == m),
        }),
        updated_at: jiff::Timestamp::try_from(meta.modified()?)?.as_second(),
        file,
    }))
}

impl Session {
    /// Oldest first.
    pub fn turns(&self) -> Result<Vec<Turn>> {
        let mut turns: Vec<Turn> = Vec::new();
        for line in BufReader::new(File::open(&self.file)?).split(b'\n') {
            let Some(r) = Record::parse(&line?) else {
                continue;
            };
            let at = r.at().unwrap_or(self.updated_at);
            if let Some(prompt) = r.prompt() {
                turns.push(Turn {
                    prompt,
                    last_message: None,
                    started_at: at,
                    ended_at: at,
                });
            } else if r.r#type == "assistant"
                && !r.is_sidechain
                && let Some(turn) = turns.last_mut()
            {
                turn.ended_at = at;
                let text = r.text();
                if !text.trim().is_empty() {
                    turn.last_message = Some(text);
                }
            }
        }
        Ok(turns)
    }
}

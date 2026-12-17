//! Pull requests: which one a thread works on, how it stands, and opening it in the browser.

use crate::{config, db::Thread};
use color_eyre::{
    Result,
    eyre::{Context, bail},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[cfg(target_os = "macos")]
const OPENER: &str = "open";
#[cfg(not(target_os = "macos"))]
const OPENER: &str = "xdg-open";

/// The line Claude adds to a session's file when it works on a pull request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    r#type: String,
    pr_url: String,
}

/// Follows the files of Claude's sessions, reading only what is new in them.
#[derive(Default)]
pub struct Watch {
    /// By session.
    files: HashMap<String, Followed>,
}

struct Followed {
    path: PathBuf,
    /// Where the first line starts that hasn't been read.
    at: u64,
}

/// A pull request that turned up in a thread's session.
pub struct Found {
    pub thread: String,
    pub url: String,
}

impl Watch {
    /// The latest pull request in what was added to the threads' sessions since the last look.
    pub fn look(&mut self, threads: &[Thread]) -> Vec<Found> {
        let found = threads.iter().filter_map(|t| {
            let url = self.read(t.session_id.as_ref()?)?;
            Some(Found {
                thread: t.id.clone(),
                url,
            })
        });
        found.collect()
    }

    fn read(&mut self, session: &str) -> Option<String> {
        if !self.files.get(session).is_some_and(|f| f.path.exists()) {
            let path = find(session)?;
            self.files.insert(session.into(), Followed { path, at: 0 });
        }
        // What can't be read now is tried again at the next look.
        self.files.get_mut(session)?.read().ok()?
    }
}

impl Followed {
    fn read(&mut self) -> Result<Option<String>> {
        let mut file = File::open(&self.path)?;
        let size = file.metadata()?.len();
        if size < self.at {
            self.at = 0;
        }
        if size == self.at {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(self.at))?;
        let mut reader = BufReader::new(file);
        let (mut line, mut url) = (Vec::new(), None);
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // Claude may still be writing the last line.
            if line.last() != Some(&b'\n') {
                return Ok(url);
            }
            self.at += read as u64;
            // Most lines are something else, and some are huge.
            if std::str::from_utf8(&line).is_ok_and(|l| l.contains("\"pr-link\""))
                && let Ok(link) = serde_json::from_slice::<Link>(&line)
                && link.r#type == "pr-link"
                && is_web(&link.pr_url)
            {
                url = Some(link.pr_url);
            }
        }
    }
}

/// A session's file. Its folder is named after the one the session started in, which isn't
/// always the thread's.
fn find(session: &str) -> Option<PathBuf> {
    let folders = std::fs::read_dir(config::claude_dir().join("projects")).ok()?;
    let name = format!("{session}.jsonl");
    let mut files = folders.flatten().map(|f| f.path().join(&name));
    files.find(|f| Path::is_file(f))
}

/// Anything else could start a program instead of the browser.
fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// What the list calls it: `#12`.
pub fn label(url: &str) -> String {
    let number = url.trim_end_matches('/').rsplit('/').next();
    format!("#{}", number.unwrap_or_default())
}

/// How a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Draft,
    /// Checks are running.
    Running,
    /// Checks failed, or it has conflicts.
    Failing,
    /// Nothing is left to do but merge it.
    Ready,
    /// It can't be merged yet, usually because it needs a review.
    Blocked,
    Merged,
    Closed,
}

/// What GitHub says about a pull request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    state: String,
    is_draft: bool,
    mergeable: String,
    merge_state_status: String,
    commits: Value,
}

const DETAILS: &str = "fragment details on PullRequest { state isDraft mergeable mergeStateStatus \
    commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } }";

impl Details {
    /// None while GitHub is still working it out, which it does after each change to the base.
    fn state(&self) -> Option<State> {
        match self.state.as_str() {
            "MERGED" => return Some(State::Merged),
            "CLOSED" => return Some(State::Closed),
            _ if self.is_draft => return Some(State::Draft),
            _ => {}
        }
        // Before the checks: those can count as failed when a newer run replaced them.
        match (self.mergeable.as_str(), self.merge_state_status.as_str()) {
            ("CONFLICTING", _) => return Some(State::Failing),
            (_, "CLEAN" | "HAS_HOOKS") => return Some(State::Ready),
            _ => {}
        }
        let checks = &self.commits["nodes"][0]["commit"]["statusCheckRollup"]["state"];
        match checks.as_str() {
            Some("FAILURE" | "ERROR") => Some(State::Failing),
            Some("PENDING" | "EXPECTED") => Some(State::Running),
            _ if self.mergeable == "UNKNOWN" || self.merge_state_status == "UNKNOWN" => None,
            _ => Some(State::Blocked),
        }
    }
}

/// Ask GitHub how these stand, by address. Leaves out those it has no answer for; the error is
/// about a whole server that could not be asked.
pub fn states(urls: &[String]) -> (HashMap<String, State>, Result<()>) {
    let mut servers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for url in urls {
        let host = url.split('/').nth(2).unwrap_or_default();
        // Claude works with other forges too, which gh can't ask.
        if url.contains("/pull/") {
            servers.entry(host).or_default().push(url);
        }
    }
    let (mut states, mut result) = (HashMap::new(), Ok(()));
    for (host, urls) in servers {
        match ask(host, &urls) {
            Ok(found) => states.extend(found),
            Err(e) => result = Err(e),
        }
    }
    (states, result)
}

/// One request for all of them, through GitHub's command line, which has the user's login.
fn ask(host: &str, urls: &[&str]) -> Result<Vec<(String, State)>> {
    let parts = urls.iter().enumerate();
    // GraphQL writes text the way JSON does.
    let parts =
        parts.map(|(i, url)| format!("p{i}: resource(url: {}) {{ ...details }}", json!(url)));
    let query = format!("{{ {} }} {DETAILS}", parts.collect::<Vec<_>>().join(" "));
    let out = Command::new("gh")
        .args(["api", "graphql", "--hostname", host])
        .args(["-f", &format!("query={query}")])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .output()
        .wrap_err("could not start gh")?;
    // It also fails when only some have no answer, but still prints the others.
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if !answer["data"].is_object() {
        let error = String::from_utf8_lossy(&out.stderr);
        let reason = error.trim().lines().next().unwrap_or("no answer");
        bail!("gh: {reason}");
    }
    let state = |i: usize| {
        let details = answer["data"][format!("p{i}")].clone();
        serde_json::from_value::<Details>(details).ok()?.state()
    };
    let urls = urls.iter().enumerate();
    Ok(urls
        .filter_map(|(i, url)| Some((url.to_string(), state(i)?)))
        .collect())
}

/// Open it in the user's browser. Can take as long as the browser runs.
pub fn open(url: &str) -> Result<()> {
    let out = Command::new(OPENER)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .wrap_err_with(|| format!("could not start {OPENER}"))?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        let reason = error.trim().lines().last().unwrap_or("it failed");
        bail!("{OPENER}: {reason}");
    }
    Ok(())
}

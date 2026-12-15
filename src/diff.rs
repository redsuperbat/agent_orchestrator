//! Loading and parsing diffs, and the comments made on them.

use crate::{
    db::{Thread, Turn},
    git,
};
use color_eyre::{Result, eyre::eyre};
use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    /// The working tree against the last commit.
    Uncommitted,
    /// What changed during one turn, by its index.
    Turn(usize),
    /// The working tree against where the branch started.
    Branch,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Hunk,
    Context,
    Added,
    Removed,
    /// Something about the file itself, like a rename.
    Note,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct File {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<Line>,
}

pub fn load(t: &Thread, turns: &[Turn], source: Source) -> Result<Vec<File>> {
    let dir = git::toplevel(&t.cwd).ok_or_else(|| eyre!("{} is not in a git repository", t.cwd))?;
    let current =
        || git::snapshot(&dir).ok_or_else(|| eyre!("reading the working tree took too long"));
    let (from, to) = match source {
        Source::Uncommitted => (git::head(&dir), current()?),
        Source::Branch => {
            let base = t
                .base_ref
                .clone()
                .or_else(|| git::default_branch(&dir))
                .ok_or_else(|| eyre!("there is no branch to compare with"))?;
            (git::merge_base(&dir, &base)?, current()?)
        }
        Source::Turn(i) => {
            let turn = turns
                .get(i)
                .ok_or_else(|| eyre!("there are no turns yet"))?;
            let start = turn
                .start_tree
                .clone()
                .ok_or_else(|| eyre!("this turn has no snapshot"))?;
            // An interrupted turn has no end of its own: it lasts until the next one starts.
            let next = turns.get(i + 1);
            let end = match (&turn.end_tree, next) {
                (Some(end), _) => end.clone(),
                (None, Some(next)) => next
                    .start_tree
                    .clone()
                    .ok_or_else(|| eyre!("this turn has no snapshot of its end"))?,
                (None, None) => current()?,
            };
            (start, end)
        }
    };
    Ok(parse(&git::diff(&dir, &from, &to)?))
}

pub fn parse(text: &str) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    // Lines left in the hunk; only outside one can a line be a header.
    let (mut old_left, mut new_left) = (0, 0);
    let (mut old, mut new) = (0, 0);
    for raw in text.lines() {
        if old_left == 0 && new_left == 0 && raw.starts_with("diff --git ") {
            files.push(File {
                path: header_path(raw),
                ..File::default()
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        let mut push = |kind, old, new, text: &str| {
            file.lines.push(Line {
                kind,
                old,
                new,
                text: clean(text),
            });
        };
        if old_left > 0 || new_left > 0 {
            let body = raw.get(1..).unwrap_or_default();
            match raw.as_bytes().first() {
                Some(b'+') => {
                    push(Kind::Added, None, Some(new), body);
                    file.added += 1;
                    new += 1;
                    new_left -= 1;
                }
                Some(b'-') => {
                    push(Kind::Removed, Some(old), None, body);
                    file.removed += 1;
                    old += 1;
                    old_left -= 1;
                }
                Some(b'\\') => push(Kind::Note, None, None, raw),
                _ => {
                    push(Kind::Context, Some(old), Some(new), body);
                    old += 1;
                    new += 1;
                    old_left -= 1;
                    new_left -= 1;
                }
            }
        } else if let Some(hunk) = raw.strip_prefix("@@ ") {
            let mut parts = hunk.split(' ');
            (old, old_left) = range(parts.next());
            (new, new_left) = range(parts.next());
            push(Kind::Hunk, None, None, raw);
        } else if let Some(path) = raw.strip_prefix("+++ b/") {
            file.path = path.trim_end_matches('\t').into();
        } else if !["index ", "--- ", "+++ "]
            .iter()
            .any(|p| raw.starts_with(p))
        {
            push(Kind::Note, None, None, raw);
        }
    }
    files
}

/// The path in `diff --git a/x b/x`, for files without a `+++` line.
fn header_path(line: &str) -> String {
    line.rsplit_once(" b/")
        .map_or(line, |(_, path)| path)
        .into()
}

/// `-12,3` to (12, 3); the count is 1 when left out.
fn range(part: Option<&str>) -> (u32, i64) {
    let part = part.unwrap_or_default().trim_start_matches(['-', '+']);
    let (start, count) = part.split_once(',').unwrap_or((part, "1"));
    (start.parse().unwrap_or(0), count.parse().unwrap_or(0))
}

/// Tabs to spaces, and no control characters, which could garble the terminal.
fn clean(text: &str) -> String {
    text.replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub source: Source,
    pub path: String,
    pub rows: RangeInclusive<usize>,
    /// The lines commented on, as they were then.
    pub quote: Vec<Line>,
    pub text: String,
}

impl Comment {
    /// Whether this comment is on these rows. Not when the diff has changed there since.
    pub fn is_on(&self, source: Source, file: &File) -> bool {
        self.source == source
            && self.path == file.path
            && file.lines.get(self.rows.clone()) == Some(&self.quote)
    }

    /// `src/a.rs:12-14`, by the new line numbers where there are any.
    fn place(&self) -> String {
        let numbers = |pick: fn(&Line) -> Option<u32>| {
            let mut n = self.quote.iter().filter_map(pick);
            n.next()
                .map(|first| (first, n.next_back().unwrap_or(first)))
        };
        let (range, old) = match numbers(|l| l.new) {
            Some(range) => (Some(range), ""),
            None => (numbers(|l| l.old), " (removed lines)"),
        };
        match range {
            Some((a, b)) if a == b => format!("{}:{a}{old}", self.path),
            Some((a, b)) => format!("{}:{a}-{b}{old}", self.path),
            None => self.path.clone(),
        }
    }
}

/// All comments as one message to the agent.
pub fn message(comments: &[Comment]) -> String {
    let mut out = String::from("Review comments on your changes:\n");
    for c in comments {
        out += &format!("\n{}\n", c.place());
        for l in &c.quote {
            let sign = match l.kind {
                Kind::Added => '+',
                Kind::Removed => '-',
                _ => ' ',
            };
            out += &format!("> {sign}{}\n", l.text);
        }
        out += c.text.trim();
        out += "\n";
    }
    out
}

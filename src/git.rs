//! Git, through its command line.

use crate::config;
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Git's name for a folder with nothing in it.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// How long a prompt may be held up by a snapshot.
const SNAPSHOT_LIMIT: Duration = Duration::from_secs(8);

fn git(dir: &str) -> Command {
    let mut c = Command::new("git");
    // No hooks or monitors: these commands run behind the user's back.
    c.args(["-C", dir, "-c", "core.hooksPath=/dev/null"])
        .args(["-c", "core.fsmonitor=false", "-c", "core.quotePath=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        // A home folder kept in git isn't the repository of the threads without a project.
        .env("GIT_CEILING_DIRECTORIES", config::data_dir())
        .stdin(Stdio::null());
    c
}

fn output(mut c: Command) -> Result<String> {
    let out = c.output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim().lines().last().unwrap_or("git failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run(dir: &str, args: &[&str]) -> Result<String> {
    let mut c = git(dir);
    c.args(args);
    Ok(output(c)?.trim_end().to_string())
}

/// The checkout `dir` is in, or None outside a repository.
pub fn toplevel(dir: &str) -> Option<String> {
    run(dir, &["rev-parse", "--show-toplevel"]).ok()
}

fn exists(dir: &str, rev: &str) -> bool {
    let rev = format!("{rev}^{{commit}}");
    run(
        dir,
        &["rev-parse", "--verify", "--quiet", "--end-of-options", &rev],
    )
    .is_ok()
}

/// The checked-out branch, or None when detached.
pub fn branch(dir: &str) -> Option<String> {
    run(dir, &["symbolic-ref", "--short", "--quiet", "HEAD"]).ok()
}

/// The branch work is usually compared with.
pub fn default_branch(dir: &str) -> Option<String> {
    run(
        dir,
        &[
            "symbolic-ref",
            "--short",
            "--quiet",
            "refs/remotes/origin/HEAD",
        ],
    )
    .ok()
    .or_else(|| {
        ["main", "master"]
            .into_iter()
            .find(|b| exists(dir, b))
            .map(String::from)
    })
}

// Snapshots

/// Save the working tree, untracked files included, as a tree object. Works on a copy of the
/// index, so the user's staging area stays as it is. None outside a repository, or when it takes
/// too long.
pub fn snapshot(dir: &str) -> Option<String> {
    let deadline = Instant::now() + SNAPSHOT_LIMIT;
    let top = toplevel(dir)?;
    let copy = TempIndex::of(&top).ok()?;
    let add = copy.git(&top, &["add", "--all", "--ignore-errors"]);
    run_until(add, deadline)?;
    let tree = output(copy.git(&top, &["write-tree"])).ok()?;
    Some(tree.trim().to_string())
}

struct TempIndex(PathBuf);

impl TempIndex {
    /// A copy of a checkout's index.
    fn of(top: &str) -> Result<Self> {
        let index = run(
            top,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        let name = format!("ao-index-{}", uuid::Uuid::new_v4());
        let copy = Self(std::env::temp_dir().join(name));
        // Starting from the real index, git only reads files that changed. A new repo has none.
        if Path::new(&index).exists() {
            std::fs::copy(&index, &copy.0)?;
        }
        Ok(copy)
    }

    /// A git command that uses this index.
    fn git(&self, top: &str, args: &[&str]) -> Command {
        let mut c = git(top);
        c.args(args).env("GIT_INDEX_FILE", &self.0);
        c
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

/// Wait for a command, or kill it at the deadline. A failed `git add` still added what it could.
fn run_until(mut c: Command, deadline: Instant) -> Option<()> {
    let mut child = c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    loop {
        if child.try_wait().ok()?.is_some() {
            return Some(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Keep a snapshot from being garbage collected. The ref points at a tree rather than a commit,
/// so it never shows up in the user's history.
pub fn keep(dir: &str, thread: &str, turn: i64, end: &str, tree: &str) {
    let name = format!("refs/ao/{thread}/{turn}-{end}");
    let _ = run(dir, &["update-ref", &name, tree]);
}

/// Let go of a deleted thread's snapshots, and of its archived worktree.
pub fn forget(dir: &str, thread: &str) {
    forget_refs(dir, &format!("refs/ao/{thread}/"));
}

fn forget_refs(dir: &str, prefix: &str) {
    let refs = run(dir, &["for-each-ref", "--format=%(refname)", prefix]).unwrap_or_default();
    for name in refs.lines() {
        let _ = run(dir, &["update-ref", "-d", name]);
    }
}

// Archived worktrees

/// What a worktree had when it was archived. Kept in refs, so git doesn't collect it:
/// `files`, and `head/<branch>` or `detached`, under `refs/ao/<thread>/archived/`.
pub struct Archived {
    /// None when it was detached.
    branch: Option<String>,
    head: String,
    /// A tree with the uncommitted changes in it.
    files: String,
}

fn archive_refs(thread: &str) -> String {
    format!("refs/ao/{thread}/archived/")
}

/// Fails when `archive` would.
pub fn check_archive(path: &str) -> Result<()> {
    run(path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    everything(path).map(drop)
}

/// Save what `worktree` takes to bring a worktree back. Fails when something can't be saved.
pub fn archive(top: &str, path: &str, thread: &str) -> Result<()> {
    let head = run(path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let files = everything(path)?;
    let prefix = archive_refs(thread);
    forget_refs(top, &prefix);
    let name = branch(path).map_or("detached".into(), |b| format!("head/{b}"));
    run(top, &["update-ref", &format!("{prefix}files"), &files])?;
    run(top, &["update-ref", &format!("{prefix}{name}"), &head])?;
    Ok(())
}

/// Like `snapshot`, but takes as long as it needs, and fails when it would miss something.
fn everything(path: &str) -> Result<String> {
    let copy = TempIndex::of(path)?;
    output(copy.git(path, &["add", "--all"]))?;
    let status = [
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    let status = output(copy.git(path, &status))?;
    // The second column is what differs from the index.
    if let Some(line) = status.lines().find(|l| l.get(1..2) != Some(" ")) {
        bail!("can't save {}", line.get(3..).unwrap_or(line));
    }
    let tree = output(copy.git(path, &["write-tree"]))?;
    let tree = tree.trim();
    // Git only notes the commit of a repository inside this one, not what is in it.
    let changes = run(path, &["diff-tree", "-r", "HEAD", tree])?;
    let nested = |l: &&str| l.split(' ').nth(1) == Some("160000");
    if let Some((_, name)) = changes
        .lines()
        .find(nested)
        .and_then(|l| l.split_once('\t'))
    {
        bail!("can't save the git repository inside it: {name}");
    }
    Ok(tree.into())
}

pub fn archived(top: &str, thread: &str) -> Option<Archived> {
    let prefix = archive_refs(thread);
    let format = "--format=%(objectname) %(refname)";
    let refs = run(top, &["for-each-ref", format, &prefix]).ok()?;
    let (mut head, mut files) = (None, None);
    for line in refs.lines() {
        let (id, name) = line.split_once(' ')?;
        match name.strip_prefix(&prefix)? {
            "files" => files = Some(id.to_string()),
            name => head = Some((name.strip_prefix("head/").map(String::from), id.to_string())),
        }
    }
    let (branch, head) = head?;
    let files = files?;
    Some(Archived {
        branch,
        head,
        files,
    })
}

impl Archived {
    fn is_clean(&self, top: &str) -> bool {
        run(top, &["rev-parse", &format!("{}^{{tree}}", self.head)]).is_ok_and(|t| t == self.files)
    }

    /// The command that makes the worktree again, like `add_worktree`.
    pub fn worktree(&self, top: &str, path: &str) -> Command {
        let mut c = Command::new("git");
        c.args(["-C", top, "worktree", "add"]);
        let tip = |b: &String| run(top, &["rev-parse", "--verify", &format!("refs/heads/{b}")]);
        match self.branch.as_ref().map(|b| (b, tip(b))) {
            Some((b, Err(_))) => c.args(["--no-track", "-b", b, path, &self.head]),
            Some((b, Ok(tip))) if tip == self.head || self.is_clean(top) => c.args([path, b]),
            // On a branch that moved on, the saved files would undo its new commits.
            _ => c.args(["--detach", path, &self.head]),
        };
        c
    }

    /// Put the uncommitted changes back in the new worktree, and let go of what was saved.
    pub fn restore(&self, top: &str, path: &str, thread: &str) -> Result<()> {
        if !self.is_clean(top) {
            let source = format!("--source={}", self.files);
            run(path, &["restore", &source, "--worktree", "--", "."])?;
        }
        forget_refs(top, &archive_refs(thread));
        Ok(())
    }

    /// What deleting this and the thread's branch would lose for good.
    pub fn losses(&self, top: &str, branch: &str) -> Result<Vec<String>> {
        let files = [
            "diff",
            "--name-only",
            "--no-renames",
            &self.head,
            &self.files,
        ];
        let mut lost: Vec<String> = run(top, &files)?
            .lines()
            .map(|l| format!("uncommitted: {l}"))
            .collect();
        let mut revs = vec![self.head.as_str()];
        let goes = exists(top, &format!("refs/heads/{branch}")) && !in_use(top, branch);
        if goes {
            revs.push(branch);
        }
        lost.extend(only_on(top, &revs, goes.then_some(branch))?);
        Ok(lost)
    }
}

// Diffs

pub fn diff(dir: &str, from: &str, to: &str) -> Result<String> {
    let mut c = git(dir);
    c.args(["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M"])
        .args(["--src-prefix=a/", "--dst-prefix=b/", from, to, "--"]);
    output(c)
}

/// The last commit, or an empty tree before the first one.
pub fn head(dir: &str) -> String {
    if exists(dir, "HEAD") {
        "HEAD".into()
    } else {
        EMPTY_TREE.into()
    }
}

pub fn merge_base(dir: &str, base: &str) -> Result<String> {
    run(dir, &["merge-base", base, "HEAD"]).map_err(|_| eyre!("no common commit with {base}"))
}

// Worktrees

/// Where a new worktree goes: next to the repo, in `<repo>__worktrees/<branch>`.
pub fn worktree_path(top: &str, branch: &str) -> String {
    format!("{top}__worktrees/{}", branch.replace('/', "-"))
}

/// Every checkout of the repository `dir` is in, the main one included.
pub fn worktrees(dir: &str) -> Vec<String> {
    let list = run(dir, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let paths = list.lines().filter_map(|l| l.strip_prefix("worktree "));
    paths.map(String::from).collect()
}

/// Why this worktree can't be made, checked before anything is created.
pub fn check_worktree(top: &str, branch: &str, base: &str) -> Result<()> {
    if run(top, &["check-ref-format", "--branch", branch]).is_err() {
        bail!("\"{branch}\" is not a valid branch name");
    }
    if exists(top, &format!("refs/heads/{branch}")) {
        bail!("branch {branch} already exists");
    }
    if !exists(top, base) {
        bail!("there is no commit at \"{base}\" to start from");
    }
    let path = worktree_path(top, branch);
    if Path::new(&path).exists() {
        bail!("{path} already exists");
    }
    Ok(())
}

/// The command that creates a worktree, for the thread's pane to run in view of the user. Unlike
/// the rest of this module, it runs the repo's own hooks.
pub fn add_worktree(top: &str, path: &str, branch: &str, base: &str) -> Command {
    let mut c = Command::new("git");
    c.args(["-C", top, "worktree", "add", "--no-track", "-b", branch])
        .args([path, base]);
    c
}

/// What deleting this worktree and its branch would lose for good.
pub fn losses(path: &str, branch: &str) -> Result<Vec<String>> {
    let mut lost: Vec<String> = run(path, &["status", "--porcelain", "--untracked-files=all"])?
        .lines()
        .map(|l| format!("uncommitted: {}", l.get(3..).unwrap_or(l)))
        .collect();
    lost.extend(only_on(path, &["HEAD", branch], Some(branch))?);
    Ok(lost)
}

/// The commits in `revs` that no branch or tag has, other than the branch `except`.
fn only_on(dir: &str, revs: &[&str], except: Option<&str>) -> Result<Vec<String>> {
    let mut c = git(dir);
    c.args(["log", "--format=commit %h: %s"])
        .args(revs)
        .arg("--not")
        .args(except.map(|b| format!("--exclude={b}")))
        .args(["--branches", "--remotes", "--tags"]);
    Ok(output(c)?.lines().map(String::from).collect())
}

/// Whether the branch is checked out somewhere.
fn in_use(top: &str, branch: &str) -> bool {
    let name = format!("refs/heads/{branch}");
    run(top, &["for-each-ref", "--format=%(worktreepath)", &name]).is_ok_and(|p| !p.is_empty())
}

pub fn remove_worktree(top: &str, path: &str) -> Result<()> {
    if Path::new(path).exists() {
        // The agent was just told to quit and may still write a last file.
        let mut tries = 0;
        while let Err(e) = run(top, &["worktree", "remove", "--force", path]) {
            tries += 1;
            if tries == 5 {
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    } else {
        run(top, &["worktree", "prune"])?;
    }
    Ok(())
}

/// Delete a thread's branch, unless the user has it checked out elsewhere by now.
pub fn delete_branch(top: &str, branch: &str) -> Result<()> {
    if exists(top, &format!("refs/heads/{branch}")) && !in_use(top, branch) {
        run(top, &["branch", "-D", "--", branch])?;
    }
    Ok(())
}

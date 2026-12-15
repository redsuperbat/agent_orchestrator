//! `ao run <thread>`: what runs in an agent's pane. Sets up the worktree, then starts Claude.

use crate::{
    claude,
    config::{self, Config},
    db::{Db, Status, Thread},
    git,
};
use color_eyre::{
    Result,
    eyre::{Context, bail, eyre},
};
use std::{ffi::OsString, path::Path, process::Command};

pub fn run(id: &str) -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    let thread = db
        .thread(id)?
        .ok_or_else(|| eyre!("there is no thread {id}"))?;
    if let Err(e) = start(&db, &thread) {
        db.set_status(id, Status::Failed, true)?;
        // Keep the message, and whatever the failed program printed, on screen.
        eprintln!("\n\x1b[31m{e:#}\x1b[0m\nPress enter to close.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    Ok(())
}

fn start(db: &Db, t: &Thread) -> Result<()> {
    let cfg = Config::load()?;
    if t.needs_setup {
        set_up(db, &cfg, t)?;
        db.setup_done(&t.id)?;
    }
    let ao = std::env::current_exe()?;
    let status = in_env(&t.cwd, &cfg.claude)
        .args(claude::args(t, &ao))
        .env("PATH", path_with(&ao)?)
        .status()
        .wrap_err_with(|| format!("could not start {}", cfg.claude))?;
    if !status.success() {
        bail!("{} stopped with {status}", cfg.claude);
    }
    Ok(())
}

/// `PATH` with this ao first, so the agent can run it by name.
fn path_with(ao: &Path) -> Result<OsString> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dir = ao.parent().map(Path::to_path_buf);
    Ok(std::env::join_paths(
        dir.into_iter().chain(std::env::split_paths(&path)),
    )?)
}

fn set_up(db: &Db, cfg: &Config, t: &Thread) -> Result<()> {
    let project = db.project_of(&t.id)?;
    let top = git::toplevel(&project.path)
        .ok_or_else(|| eyre!("{} is not in a git repository", project.path))?;
    if let Some(archived) = git::archived(&top, &t.id) {
        println!("Bringing back worktree {}", t.cwd);
        let status = archived.worktree(&top, &t.cwd).status()?;
        if !status.success() {
            bail!("git worktree add failed");
        }
        if let Err(e) = archived.restore(&top, &t.cwd, &t.id) {
            // Everything is still saved, for another try.
            let _ = git::remove_worktree(&top, &t.cwd);
            return Err(e).wrap_err("could not bring back the uncommitted changes");
        }
    } else if !Path::new(&t.cwd).exists() {
        // It exists when an earlier setup got this far and a command below failed.
        let (Some(branch), Some(base)) = (&t.branch, &t.base_ref) else {
            bail!("the thread has no branch to make a worktree for");
        };
        println!("Creating worktree {} from {base}", t.cwd);
        let status = git::add_worktree(&top, &t.cwd, branch, base).status()?;
        if !status.success() {
            bail!("git worktree add failed");
        }
    }
    share_direnv_approval(Path::new(&top), Path::new(&t.cwd))?;
    for command in cfg.post_create(&project.path) {
        println!("$ {command}");
        let status = Command::new("sh")
            .args(["-c", command])
            .current_dir(&t.cwd)
            .status()?;
        if !status.success() {
            bail!("\"{command}\" failed with {status}");
        }
    }
    Ok(())
}

/// Approve the worktree's `.envrc` if the user approved the same text in the project. direnv keeps
/// approvals by path, so it would block every new worktree otherwise.
fn share_direnv_approval(top: &Path, worktree: &Path) -> Result<()> {
    let read = |dir: &Path| std::fs::read(dir.join(".envrc")).ok();
    let envrc = read(worktree);
    if envrc.is_none() || envrc != read(top) || !direnv_allows(top) {
        return Ok(());
    }
    println!("Allowing .envrc, as in {}", top.display());
    let status = Command::new("direnv").arg("allow").arg(worktree).status()?;
    if !status.success() {
        bail!("direnv allow failed");
    }
    Ok(())
}

/// Whether the user has approved the `.envrc` in this folder. False without direnv.
fn direnv_allows(dir: &Path) -> bool {
    let status = Command::new("direnv")
        .args(["status", "--json"])
        .current_dir(dir)
        .output();
    status
        .ok()
        .and_then(|out| serde_json::from_slice::<serde_json::Value>(&out.stdout).ok())
        // 0 is allowed, 1 not yet, 2 denied.
        .is_some_and(|status| status["state"]["foundRC"]["allowed"] == 0)
}

/// A command in the folder's direnv environment, when it has one.
pub fn in_env(dir: &str, program: &str) -> Command {
    let has_envrc = Path::new(dir)
        .ancestors()
        .any(|d| d.join(".envrc").is_file());
    let mut c = if has_envrc && Command::new("direnv").arg("version").output().is_ok() {
        let mut c = Command::new("direnv");
        c.args(["exec", dir, program]);
        c
    } else {
        Command::new(program)
    };
    c.current_dir(dir);
    c
}

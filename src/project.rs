//! `ao project create`, `list`, `archive` and `restore`.

use crate::{
    config,
    db::{Db, Lifecycle, Project},
    git, new,
};
use color_eyre::{
    Result,
    eyre::{Context, bail},
};

/// Add a project. An archived one in the same folder is restored.
#[derive(clap::Args)]
pub struct CreateArgs {
    /// The project's folder [default: the git repository this folder is in, or else this folder].
    folder: Option<String>,
}

/// List the projects: name and folder.
#[derive(clap::Args)]
pub struct ListArgs {
    /// List archived projects too.
    #[arg(short, long)]
    all: bool,
}

/// Archive a project whose threads are all archived. `ao project restore` brings it back.
#[derive(clap::Args)]
pub struct ArchiveArgs {
    /// The project's name or folder, as `ao project list` shows them.
    project: String,
}

/// Bring back an archived project.
#[derive(clap::Args)]
pub struct RestoreArgs {
    /// The archived project's name or folder, as `ao project list --all` shows them.
    project: String,
}

pub fn create(args: &CreateArgs) -> Result<()> {
    let path = match &args.folder {
        Some(folder) => std::fs::canonicalize(config::expand_home(folder))
            .wrap_err_with(|| format!("there is no folder {folder}"))?,
        None => {
            let here = std::env::current_dir()?.to_string_lossy().into_owned();
            git::toplevel(&here).unwrap_or(here).into()
        }
    };
    if !path.is_dir() {
        bail!("{} is not a folder", path.display());
    }
    let db = Db::open(&config::data_dir())?;
    let scratch = new::scratch_project(&db)?;
    let path_text = path.to_string_lossy();
    let before = db.projects()?.into_iter().find(|p| p.path == path_text);
    if before.as_ref().is_some_and(|p| p.id == scratch) {
        bail!("that folder holds the threads without a project");
    }
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    db.add_project(&name, &path_text)?;
    match before {
        Some(p) if !p.archived => println!("\"{}\" is a project already, in {}", p.name, p.path),
        Some(p) => println!("Restored \"{}\", in {}", p.name, p.path),
        None => println!("Added \"{name}\", in {path_text}"),
    }
    Ok(())
}

pub fn list(args: &ListArgs) -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    let scratch = new::scratch_project(&db)?;
    let mut projects = db.projects()?;
    projects.retain(|p| p.id != scratch);
    let total = projects.len();
    projects.retain(|p| args.all || !p.archived);
    if projects.is_empty() {
        println!(
            "{}",
            match total {
                0 => "No projects yet: `ao project create` adds one",
                _ => "No open projects: --all lists the archived ones",
            }
        );
        return Ok(());
    }
    let width = projects.iter().map(|p| p.name.chars().count()).max();
    let width = width.unwrap_or(0).max("NAME".len());
    let status = |p: &Project| if p.archived { "archived" } else { "open" };
    if args.all {
        println!("{:width$}  {:8}  FOLDER", "NAME", "STATUS");
        for p in &projects {
            println!("{:width$}  {:8}  {}", p.name, status(p), p.path);
        }
    } else {
        println!("{:width$}  FOLDER", "NAME");
        for p in &projects {
            println!("{:width$}  {}", p.name, p.path);
        }
    }
    Ok(())
}

pub fn archive(args: &ArchiveArgs) -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    let scratch = new::scratch_project(&db)?;
    let mut projects = db.projects()?;
    projects.retain(|p| p.id != scratch);
    let p = new::named_project(&projects, &args.project)?;
    if p.archived {
        bail!("\"{}\" is archived already", p.name);
    }
    let threads = db.threads()?;
    let mut open = threads.iter().filter(|t| t.project_id == p.id);
    if open.any(|t| t.lifecycle != Lifecycle::Archived) {
        bail!(
            "\"{}\" still has threads that aren't archived: `ao thread list --all` shows them",
            p.name
        );
    }
    db.archive_project(p.id)?;
    println!("Archived \"{}\"", p.name);
    Ok(())
}

pub fn restore(args: &RestoreArgs) -> Result<()> {
    let db = Db::open(&config::data_dir())?;
    let scratch = new::scratch_project(&db)?;
    let mut projects = db.projects()?;
    projects.retain(|p| p.id != scratch);
    let p = new::named_project(&projects, &args.project)?;
    if !p.archived {
        bail!("\"{}\" is not archived", p.name);
    }
    db.add_project(&p.name, &p.path)?;
    println!("Restored \"{}\", in {}", p.name, p.path);
    Ok(())
}

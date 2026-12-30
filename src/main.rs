mod app;
mod archive;
mod card;
mod chrome;
mod claude;
mod clipboard;
mod config;
mod db;
mod delete;
mod follow_up;
mod fuzzy;
mod git;
mod hook;
mod list;
mod new;
mod pr;
mod project;
mod relocate;
mod repos;
mod resume;
mod run;
mod schedule;
mod session;
mod slash;
mod tmux;
mod ui;
mod vim;

use clap::{Parser, Subcommand};
use color_eyre::{Result, eyre::bail};
use std::io::{Read, Write};

/// Run many Claude Code threads side by side in tmux.
#[derive(Parser)]
#[command(
    name = "ao",
    version,
    after_help = "Run ao without a command, inside tmux, to open the sidebar."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// The hidden ones are run by ao itself.
#[derive(Subcommand)]
enum Command {
    /// Manage threads.
    #[command(subcommand)]
    Thread(ThreadCommand),
    /// Manage projects.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Report an event from Claude (run by its hooks).
    #[command(hide = true)]
    Hook,
    /// Start a thread's agent (run in its pane).
    #[command(hide = true)]
    Run { thread: String },
    /// Describe the selected thread (run beside the sidebar).
    #[command(hide = true)]
    Card,
    /// `ao thread create`, as it was called before. Agents that started then still run it.
    #[command(hide = true)]
    New(new::Args),
}

#[derive(Subcommand)]
enum ThreadCommand {
    Create(new::Args),
    List(list::Args),
    Resume(resume::Args),
    Move(relocate::Args),
    Chrome(chrome::Args),
    Archive(archive::Args),
    Restore(resume::RestoreArgs),
    Delete(delete::Args),
}

#[derive(Subcommand)]
enum ProjectCommand {
    Create(project::CreateArgs),
    List(project::ListArgs),
    Archive(project::ArchiveArgs),
    Restore(project::RestoreArgs),
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Some(Command::Hook) => {
            hook::run();
            Ok(())
        }
        Some(Command::Run { thread }) => run::run(&thread),
        Some(Command::Card) => card::run(),
        Some(Command::New(args) | Command::Thread(ThreadCommand::Create(args))) => {
            plain_errors()?;
            new::run(&args)
        }
        Some(Command::Thread(ThreadCommand::Archive(args))) => {
            plain_errors()?;
            archive::run(&args)
        }
        Some(Command::Thread(ThreadCommand::Delete(args))) => {
            plain_errors()?;
            delete::run(&args)
        }
        Some(Command::Thread(ThreadCommand::Resume(args))) => {
            plain_errors()?;
            resume::run(&args)
        }
        Some(Command::Thread(ThreadCommand::Move(args))) => {
            plain_errors()?;
            relocate::run(&args)
        }
        Some(Command::Thread(ThreadCommand::Chrome(args))) => {
            plain_errors()?;
            chrome::run(&args)
        }
        Some(Command::Thread(ThreadCommand::Restore(args))) => {
            plain_errors()?;
            resume::restore(&args)
        }
        Some(Command::Thread(ThreadCommand::List(args))) => {
            plain_errors()?;
            list::run(&args)
        }
        Some(Command::Project(command)) => {
            plain_errors()?;
            match command {
                ProjectCommand::Create(args) => project::create(&args),
                ProjectCommand::Archive(args) => project::archive(&args),
                ProjectCommand::List(args) => project::list(&args),
                ProjectCommand::Restore(args) => project::restore(&args),
            }
        }
        None => {
            plain_errors()?;
            sidebar()
        }
    }
}

fn plain_errors() -> Result<()> {
    color_eyre::config::HookBuilder::default()
        .display_env_section(false)
        .display_location_section(false)
        .install()
}

fn sidebar() -> Result<()> {
    let cfg = config::Config::load()?;
    let dir = config::data_dir();
    let db = db::Db::open(&dir)?;
    let here = tmux::Place::own()?;
    // Two sidebars would pull the same agents back and forth. Released when we exit. The file says
    // where the sidebar is, so a second ao can go there.
    let mut lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("ui.lock"))?;
    if lock.try_lock().is_err() {
        let mut text = String::new();
        lock.read_to_string(&mut text)?;
        let Some(there) = tmux::Place::parse(&text) else {
            bail!("ao is already running in another pane");
        };
        return here.go_to(&there);
    }
    lock.set_len(0)?;
    lock.write_all(here.to_string().as_bytes())?;
    let screen = tmux::Screen::open(cfg.sidebar_width)?;
    let mut app = app::App::new(db, cfg, screen)?;
    let result = ratatui::run(|terminal| app.run(terminal));
    app.close();
    result
}

mod app;
mod card;
mod claude;
mod config;
mod db;
mod diff;
mod git;
mod hook;
mod new;
mod run;
mod session;
mod tmux;
mod ui;

use clap::{Parser, Subcommand};
use color_eyre::{Result, eyre::bail};

/// Run many Claude Code threads side by side in tmux.
#[derive(Parser)]
#[command(name = "ao", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// The hidden ones are run by ao itself.
#[derive(Subcommand)]
enum Command {
    New(new::Args),
    /// Report an event from Claude (run by its hooks).
    #[command(hide = true)]
    Hook,
    /// Start a thread's agent (run in its pane).
    #[command(hide = true)]
    Run {
        thread: String,
    },
    /// Describe the selected thread (run beside the sidebar).
    #[command(hide = true)]
    Card,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Some(Command::Hook) => {
            hook::run();
            Ok(())
        }
        Some(Command::Run { thread }) => run::run(&thread),
        Some(Command::Card) => card::run(),
        Some(Command::New(args)) => {
            plain_errors()?;
            new::run(&args)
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
    // Two sidebars would pull the same agents back and forth. Released when we exit.
    let lock = std::fs::File::create(dir.join("ui.lock"))?;
    if lock.try_lock().is_err() {
        bail!("ao is already running in another pane");
    }
    let screen = tmux::Screen::open(cfg.sidebar_width)?;
    let mut app = app::App::new(db, cfg, screen)?;
    let result = ratatui::run(|terminal| app.run(terminal));
    app.close();
    result
}

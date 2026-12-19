//! Where files live, and the optional `config.toml`.

use crate::db::Mode;
use color_eyre::{Result, eyre::Context};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const APP: &str = "agent_orchestrator";

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Program that starts Claude Code.
    pub claude: String,
    /// Permission mode for new threads.
    pub mode: Mode,
    pub sidebar_width: u16,
    /// Keep threads named after what they are working on.
    pub auto_name: bool,
    /// Have agents take care of their follow-ups as soon as those turn up, such as a pull request
    /// whose checks failed.
    pub auto_follow_up: bool,
    /// Shell commands run in every new worktree, before Claude starts.
    pub post_create: Vec<String>,
    /// Folders searched for git repositories when adding a project.
    pub project_search: Vec<String>,
    /// How many folders below those the search goes.
    pub project_search_depth: usize,
    /// Per-project settings, by the project's path.
    pub project: HashMap<String, ProjectConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    /// Replaces the global `post_create` for this project.
    pub post_create: Option<Vec<String>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            claude: "claude".into(),
            mode: Mode::Bypass,
            sidebar_width: 34,
            auto_name: true,
            auto_follow_up: true,
            post_create: Vec::new(),
            project_search: vec!["~".into()],
            project_search_depth: 3,
            project: HashMap::new(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = path();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).wrap_err_with(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).wrap_err_with(|| format!("reading {}", path.display())),
        }
    }

    pub fn post_create(&self, project_path: &str) -> &[String] {
        self.project
            .iter()
            .find(|(path, _)| expand_home(path) == Path::new(project_path))
            .and_then(|(_, p)| p.post_create.as_deref())
            .unwrap_or(&self.post_create)
    }
}

/// `AO_HOME` puts config and data in one folder, which keeps tests away from real data.
pub const HOME_VAR: &str = "AO_HOME";

fn dir(xdg: &str, fallback: &str) -> PathBuf {
    let absolute = |var: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute(HOME_VAR).unwrap_or_else(|| {
        absolute(xdg)
            .unwrap_or_else(|| home().join(fallback))
            .join(APP)
    })
}

/// Where the config file goes, whether or not there is one.
pub fn path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn config_dir() -> PathBuf {
    dir("XDG_CONFIG_HOME", ".config")
}

pub fn data_dir() -> PathBuf {
    dir("XDG_DATA_HOME", ".local/share")
}

/// Holds a folder for each thread without a project.
pub fn scratch_dir() -> PathBuf {
    data_dir().join("scratch")
}

fn own_claude_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// Where Claude Code keeps its own files.
pub fn claude_dir() -> PathBuf {
    own_claude_dir().unwrap_or_else(|| home().join(".claude"))
}

/// Where Claude Code keeps what it knows about each folder. By default that is next to its other
/// files, not among them.
pub fn claude_state() -> PathBuf {
    own_claude_dir().unwrap_or_else(home).join(".claude.json")
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

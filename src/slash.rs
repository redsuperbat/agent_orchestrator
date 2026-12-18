//! The skills and commands Claude Code offers after a `/`, found where it keeps them.

use crate::config;
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub struct Command {
    /// Without the `/`.
    pub name: String,
    pub about: String,
}

/// The skills and commands a session in the project can run, by name: the project's own, the
/// user's, then those of the plugins that are on.
pub fn find(project: &Path) -> Vec<Command> {
    let claude = config::claude_dir();
    let settings = [
        claude.join("settings.json"),
        project.join(".claude/settings.json"),
        project.join(".claude/settings.local.json"),
    ];
    let settings: Vec<Value> = settings.iter().filter_map(|p| read_json(p)).collect();
    let mut found = Vec::new();
    for dir in [project.join(".claude"), claude.clone()] {
        found.extend(skills(&dir.join("skills"), ""));
        found.extend(commands(&dir.join("commands"), ""));
    }
    for (name, path) in plugins(&claude, project, &settings) {
        let prefix = format!("{name}:");
        found.extend(skills(&path.join("skills"), &prefix));
        found.extend(commands(&path.join("commands"), &prefix));
    }
    // Skills the user turned off.
    let off = |name: &str| {
        let value = |s: &Value| {
            s.get("skillOverrides")?
                .get(name)?
                .as_str()
                .map(str::to_owned)
        };
        settings
            .iter()
            .rev()
            .find_map(value)
            .is_some_and(|v| v == "off")
    };
    let mut seen = HashSet::new();
    found.retain(|c| !off(&c.name) && seen.insert(c.name.clone()));
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// The skills in a `skills` folder, each in a folder of its own.
fn skills(dir: &Path, prefix: &str) -> Vec<Command> {
    let mut found = Vec::new();
    for path in entries(dir) {
        let Ok(text) = fs::read_to_string(path.join("SKILL.md")) else {
            continue;
        };
        let (front, _) = front_matter(&text);
        if field(front, "user-invocable").is_some_and(|v| v == "false") {
            continue;
        }
        let name = field(front, "name").unwrap_or_else(|| file_name(&path));
        let about = field(front, "description").unwrap_or_default();
        found.push(Command {
            name: format!("{prefix}{name}"),
            about,
        });
    }
    found
}

/// The commands in a `commands` folder. Subfolders only sort them; they aren't in the names.
fn commands(dir: &Path, prefix: &str) -> Vec<Command> {
    let mut found = Vec::new();
    for path in entries(dir) {
        if path.is_dir() {
            found.extend(commands(&path, prefix));
            continue;
        }
        if path.extension().is_none_or(|e| e != "md") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let (front, body) = front_matter(&text);
        let first_line = || {
            let line = body.lines().map(str::trim).find(|l| !l.is_empty());
            line.unwrap_or_default()
                .trim_start_matches('#')
                .trim()
                .to_string()
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        found.push(Command {
            name: format!("{prefix}{stem}"),
            about: field(front, "description").unwrap_or_else(first_line),
        });
    }
    found
}

/// The plugins that are on for the project, by name, with the folders they are installed in.
fn plugins(claude: &Path, project: &Path, settings: &[Value]) -> Vec<(String, PathBuf)> {
    let Some(installed) = read_json(&claude.join("plugins/installed_plugins.json")) else {
        return Vec::new();
    };
    let Some(installed) = installed.get("plugins").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (id, installs) in installed {
        // The last settings to mention it have the say.
        let enabled = |s: &Value| s.get("enabledPlugins")?.get(id)?.as_bool();
        if settings.iter().rev().find_map(enabled) == Some(false) {
            continue;
        }
        let installs = installs.as_array().into_iter().flatten();
        let here = installs.filter(|i| match i.get("scope").and_then(Value::as_str) {
            Some("project" | "local") => {
                let at = i.get("projectPath").and_then(Value::as_str);
                at.is_some_and(|p| Path::new(p) == project)
            }
            _ => true,
        });
        let Some(path) = here.filter_map(|i| i.get("installPath")?.as_str()).next() else {
            continue;
        };
        let path = PathBuf::from(path);
        let manifest = read_json(&path.join(".claude-plugin/plugin.json"));
        let name = manifest.and_then(|m| Some(m.get("name")?.as_str()?.to_string()));
        let name = name.unwrap_or_else(|| id.split('@').next().unwrap_or(id).to_string());
        found.push((name, path));
    }
    found
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    read.filter_map(|e| Some(e.ok()?.path())).collect()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into()
}

/// The YAML between the `---` lines at the top, if there are any, and what comes after it.
fn front_matter(text: &str) -> (&str, &str) {
    let Some(rest) = text.strip_prefix("---") else {
        return ("", text);
    };
    match rest.find("\n---") {
        Some(end) => {
            let body = &rest[end + 4..];
            (&rest[..end], body.split_once('\n').map_or("", |(_, b)| b))
        }
        None => ("", text),
    }
}

/// A plain field of the front matter. A folded or literal one is joined into one line.
fn field(front: &str, key: &str) -> Option<String> {
    let mut lines = front.lines();
    let value = lines.find_map(|l| l.strip_prefix(key)?.trim_start().strip_prefix(':'))?;
    let value = value.trim();
    let value = if value.is_empty() || value.starts_with(['>', '|']) {
        let more = lines.take_while(|l| l.starts_with([' ', '\t']) || l.trim().is_empty());
        more.map(str::trim).collect::<Vec<_>>().join(" ")
    } else {
        value.to_string()
    };
    let quoted = ['"', '\''].iter().find_map(|q| {
        let inner = value.strip_prefix(*q)?.strip_suffix(*q)?;
        Some(inner.to_string())
    });
    Some(quoted.unwrap_or(value).trim().to_string()).filter(|v| !v.is_empty())
}

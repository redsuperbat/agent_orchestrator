//! Finding git repositories to add as projects.

use std::path::Path;

/// Folders never worth looking in.
const SKIPPED: &[&str] = &["node_modules", "target", "Library", "vendor"];

/// The git repositories in `roots`, at most `depth` folders below them, by path. It doesn't look
/// inside repositories, hidden folders, the worktrees ao makes, or links.
pub fn find(roots: &[String], depth: usize) -> Vec<String> {
    let mut found = Vec::new();
    for root in roots {
        look(&crate::config::expand_home(root), depth, &mut found);
    }
    found.sort();
    found.dedup();
    found
}

fn look(dir: &Path, depth: usize, found: &mut Vec<String>) {
    if dir.join(".git").exists() {
        found.push(dir.to_string_lossy().into_owned());
        return;
    }
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let skipped = name.starts_with('.')
            || name.ends_with("__worktrees")
            || SKIPPED.contains(&name.as_ref());
        if !skipped && entry.file_type().is_ok_and(|t| t.is_dir()) {
            look(&entry.path(), depth - 1, found);
        }
    }
}

/// The path with the home folder as `~`, to show.
pub fn short(path: &str) -> String {
    let home = crate::config::expand_home("~");
    match Path::new(path).strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.into(),
    }
}

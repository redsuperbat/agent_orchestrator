//! Copying text for the user to paste elsewhere.

use color_eyre::{Result, eyre::bail};
use std::{
    io::{ErrorKind, Write},
    process::{Command, Stdio},
};

/// The programs that set the system's clipboard, the first one found wins.
const PROGRAMS: &[&[&str]] = &[
    &["pbcopy"],
    &["wl-copy"],
    &["xclip", "-selection", "clipboard"],
    &["xsel", "--clipboard", "--input"],
];

/// Put the text on the system's clipboard and in tmux's paste buffer. Without a program for the
/// clipboard, tmux asks the terminal to set it, which works over ssh too.
pub fn copy(text: &str) -> Result<()> {
    let mut copied = false;
    for program in PROGRAMS {
        match pipe(program, text) {
            Ok(()) => {
                copied = true;
                break;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => bail!("{}: {e}", program[0]),
        }
    }
    let load = if copied {
        &["load-buffer", "-"][..]
    } else {
        &["load-buffer", "-w", "-"][..]
    };
    let mut tmux = vec!["tmux"];
    tmux.extend(load);
    match pipe(&tmux, text) {
        Ok(()) => Ok(()),
        Err(_) if copied => Ok(()),
        Err(e) => bail!("could not copy: {e}"),
    }
}

fn pipe(program: &[&str], text: &str) -> std::io::Result<()> {
    let mut child = Command::new(program[0])
        .args(&program[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(std::io::Error::other(format!("failed with {status}")));
    }
    Ok(())
}

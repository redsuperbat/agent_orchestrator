//! Agents live in windows of a detached tmux session. The selected one is swapped into the pane
//! beside the sidebar, where a placeholder otherwise sits.

use crate::{config, hook::THREAD_VAR};
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use std::{
    io::Write,
    process::{Command, Stdio},
};

const SESSION: &str = "ao-agents";
/// Pane options that mark what is ours. Panes without them are never touched.
const THREAD_TAG: &str = "@ao_thread";
const PLACEHOLDER_TAG: &str = "@ao_placeholder";

fn tmux(args: &[&str]) -> Result<String> {
    let out = Command::new("tmux").args(args).output()?;
    if !out.status.success() {
        bail!("tmux: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pane {
    pub id: String,
    pub session: String,
    pub window: String,
    pub dead: bool,
    pub thread: Option<String>,
    placeholder: bool,
    /// How many terminals show the pane's window.
    viewers: u16,
    window_width: u16,
    zoomed: bool,
}

const PANE_FORMAT: &str = "#{pane_id}\t#{session_name}\t#{window_id}\t#{pane_dead}\t#{@ao_thread}\t\
    #{@ao_placeholder}\t#{window_active_clients}\t#{window_width}\t#{window_zoomed_flag}";

fn parse_pane(line: &str) -> Option<Pane> {
    let f: Vec<&str> = line.split('\t').collect();
    let [
        id,
        session,
        window,
        dead,
        thread,
        placeholder,
        viewers,
        width,
        zoomed,
    ] = f[..]
    else {
        return None;
    };
    Some(Pane {
        id: id.into(),
        session: session.into(),
        window: window.into(),
        dead: dead == "1",
        thread: (!thread.is_empty()).then(|| thread.into()),
        placeholder: !placeholder.is_empty(),
        viewers: viewers.parse().unwrap_or(0),
        window_width: width.parse().unwrap_or(0),
        zoomed: zoomed == "1",
    })
}

/// Every pane on the server. -a lists a pane once per session its window is linked to.
fn panes() -> Result<Vec<Pane>> {
    let out = tmux(&["list-panes", "-a", "-F", PANE_FORMAT])?;
    let mut panes: Vec<Pane> = Vec::new();
    for pane in out.lines().filter_map(parse_pane) {
        if !panes.iter().any(|p| p.id == pane.id) {
            panes.push(pane);
        }
    }
    Ok(panes)
}

/// The sidebar's pane and the one beside it.
pub struct Screen {
    sidebar: String,
    width: u16,
    placeholder: String,
    /// The agent swapped in for the placeholder.
    shown: Option<String>,
    window_width: u16,
    ao: String,
}

impl Screen {
    pub fn open(width: u16) -> Result<Self> {
        let sidebar = own_pane()?;
        let ao = std::env::current_exe()?.to_string_lossy().into_owned();
        let mut screen = Self {
            sidebar,
            width,
            placeholder: String::new(),
            shown: None,
            window_width: 0,
            ao,
        };
        screen.rebuild()?;
        Ok(screen)
    }

    /// Start from a clean layout: after a crash, or when the user closed the pane beside us.
    fn rebuild(&mut self) -> Result<()> {
        self.shown = None;
        let panes = panes()?;
        for p in &panes {
            if p.thread.is_some() && p.session != SESSION {
                park(&p.id)?;
            }
        }
        for p in panes.iter().filter(|p| p.placeholder) {
            let _ = tmux(&["kill-pane", "-t", &p.id]);
        }
        let mut args = vec!["split-window", "-d", "-h", "-P", "-F", "#{pane_id}"];
        args.extend(["-t", &self.sidebar]);
        let env = home_env();
        if let Some(env) = &env {
            args.extend(["-e", env]);
        }
        args.extend([&self.ao, "card"]);
        self.placeholder = tmux(&args)?;
        tmux(&["set", "-p", "-t", &self.placeholder, PLACEHOLDER_TAG, "1"])?;
        self.window_width = 0;
        self.fit()
    }

    /// Give the sidebar its width back, as tmux scales both sides when the window changes size.
    fn fit(&mut self) -> Result<()> {
        let out = tmux(&["display", "-p", "-t", &self.sidebar, "#{window_width}"])?;
        self.window_width = out.parse().unwrap_or(0);
        let width = self.width.min(self.window_width / 2).to_string();
        tmux(&["resize-pane", "-t", &self.sidebar, "-x", &width])?;
        Ok(())
    }

    /// The size agents are shown at, so a new one does not have to redraw.
    pub fn agent_size(&self) -> Result<String> {
        size(self.shown.as_deref().unwrap_or(&self.placeholder))
    }

    /// Show this agent beside the sidebar, or the placeholder for None.
    pub fn show(&mut self, pane: Option<&str>) -> Result<()> {
        if self.shown.as_deref() == pane {
            return Ok(());
        }
        let ph = self.placeholder.clone();
        let mut args: Vec<&str> = Vec::new();
        let old = self.shown.take();
        if let Some(old) = &old {
            args.extend(["swap-pane", "-d", "-s", old, "-t", &ph]);
        }
        if let Some(new) = pane {
            if !args.is_empty() {
                args.push(";");
            }
            args.extend(["swap-pane", "-d", "-s", new, "-t", &ph]);
        }
        if let Err(e) = tmux(&args) {
            self.rebuild()?;
            return Err(e);
        }
        self.shown = pane.map(String::from);
        Ok(())
    }

    pub fn kill(&mut self, pane: &str) -> Result<()> {
        if self.shown.as_deref() == Some(pane) {
            self.show(None)?;
        }
        // Gone already is fine.
        let _ = tmux(&["kill-pane", "-t", pane]);
        Ok(())
    }

    /// List the agents' panes, repairing the layout when the user changed it. The flag says
    /// whether anyone is looking at our window.
    pub fn poll(&mut self) -> Result<(Vec<Pane>, bool)> {
        let mut all = panes()?;
        let find = |id: &str| all.iter().find(|p| p.id == id);
        let Some(me) = find(&self.sidebar) else {
            bail!("the sidebar's pane is gone");
        };
        let (window, width, zoomed, viewers) =
            (me.window.clone(), me.window_width, me.zoomed, me.viewers);
        let beside = self.shown.as_deref().unwrap_or(&self.placeholder);
        if find(&self.placeholder).is_none() || find(beside).is_none_or(|p| p.window != window) {
            self.rebuild()?;
            all = panes()?;
        } else if width != self.window_width && !zoomed {
            self.fit()?;
        }
        all.retain(|p| p.thread.is_some());
        Ok((all, viewers > 0))
    }

    pub fn focus_agent(&self) -> Result<()> {
        let pane = self.shown.as_deref().unwrap_or(&self.placeholder);
        tmux(&["select-pane", "-t", pane]).map(drop)
    }

    /// Let the sidebar fill the window, or go back.
    pub fn zoom(&self, on: bool) -> Result<()> {
        let zoomed = tmux(&[
            "display",
            "-p",
            "-t",
            &self.sidebar,
            "#{window_zoomed_flag}",
        ])? == "1";
        if zoomed != on {
            tmux(&["resize-pane", "-Z", "-t", &self.sidebar])?;
        }
        Ok(())
    }

    /// Put text in the agent's input box, without sending it.
    pub fn paste(&self, pane: &str, text: &str) -> Result<()> {
        let mut load = Command::new("tmux")
            .args(["load-buffer", "-b", "ao", "-"])
            .stdin(Stdio::piped())
            .spawn()?;
        if let Some(stdin) = load.stdin.as_mut() {
            stdin.write_all(text.as_bytes())?;
        }
        if !load.wait()?.success() {
            bail!("tmux could not take the text");
        }
        tmux(&["paste-buffer", "-p", "-d", "-b", "ao", "-t", pane]).map(drop)
    }

    /// Run a program in a popup over the window. Returns right away.
    pub fn popup(&self, cwd: &str, program: &[&str]) -> Result<()> {
        let mut child = Command::new("tmux")
            .args(["display-popup", "-E", "-w", "95%", "-h", "95%"])
            .args(["-t", &self.sidebar, "-d", cwd])
            .args(program)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    /// Send the agent back to its own window, where it keeps running.
    pub fn close(&mut self) {
        let _ = self.show(None);
        let _ = tmux(&["kill-pane", "-t", &self.placeholder]);
    }
}

/// A pane, and the tmux server it is on: other servers use the same pane ids.
pub struct Place {
    server: String,
    pane: String,
}

impl Place {
    /// The pane this runs in.
    pub fn own() -> Result<Self> {
        let pane = own_pane()?;
        // TMUX is the server's socket and process id, then the session.
        let tmux = std::env::var("TMUX")?;
        let server = tmux.rsplit_once(',').map_or(tmux.as_str(), |(s, _)| s);
        Ok(Self {
            server: server.into(),
            pane,
        })
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (server, pane) = text.split_once('\n')?;
        Some(Self {
            server: server.into(),
            pane: pane.into(),
        })
    }

    /// Take the user from this pane to another one, in whatever window or session it is.
    pub fn go_to(&self, there: &Self) -> Result<()> {
        if self.server != there.server {
            bail!("ao is already running in another tmux server");
        }
        let pane = &there.pane;
        tmux(&["select-window", "-t", pane, ";", "select-pane", "-t", pane])?;
        // Fails when no terminal is attached, and then there is nobody to take along.
        let _ = tmux(&["switch-client", "-t", pane]);
        Ok(())
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}\n{}", self.server, self.pane)
    }
}

/// The pane this runs in.
fn own_pane() -> Result<String> {
    std::env::var("TMUX_PANE")
        .ok()
        .filter(|_| std::env::var_os("TMUX").is_some())
        .ok_or_else(|| eyre!("ao needs tmux: start it inside a tmux session"))
}

/// The size of the pane this runs in.
pub fn own_size() -> Result<String> {
    size(&own_pane()?)
}

fn size(pane: &str) -> Result<String> {
    let format = "#{pane_width}x#{pane_height}";
    tmux(&["display", "-p", "-t", pane, format])
}

/// Start a thread's agent in a window of its own, and return its pane.
pub fn start(thread: &str, name: &str, cwd: &str, size: &str) -> Result<String> {
    let id = format!("{THREAD_VAR}={thread}");
    let env = home_env();
    let name: String = name.chars().take(24).collect();
    // With "=", tmux doesn't take a longer name that starts the same.
    let target = format!("={SESSION}:");
    let ao = std::env::current_exe()?.to_string_lossy().into_owned();
    let (width, height) = size.split_once('x').unwrap_or(("160", "50"));
    let mut args = if has_session() {
        tmux(&["set", "-t", &target, "default-size", size])?;
        vec!["new-window", "-d", "-t", &target]
    } else {
        vec![
            "new-session",
            "-d",
            "-s",
            SESSION,
            "-x",
            width,
            "-y",
            height,
        ]
    };
    args.extend(["-P", "-F", "#{pane_id}", "-n", &name, "-c", cwd, "-e", &id]);
    if let Some(env) = &env {
        args.extend(["-e", env]);
    }
    args.extend([ao.as_str(), "run", thread]);
    let pane = tmux(&args)?;
    // A finished agent's pane stays until we have swapped it out, so the layout holds.
    tmux(&[
        "set",
        "-p",
        "-t",
        &pane,
        THREAD_TAG,
        thread,
        ";",
        "set",
        "-p",
        "-t",
        &pane,
        "remain-on-exit",
        "on",
    ])?;
    Ok(pane)
}

/// The agent's environment comes from the tmux server, so a custom home has to be passed on.
fn home_env() -> Option<String> {
    let home = std::env::var(config::HOME_VAR).ok()?;
    Some(format!("{}={home}", config::HOME_VAR))
}

fn has_session() -> bool {
    tmux(&["has-session", "-t", &format!("={SESSION}")]).is_ok()
}

/// Move a pane to a window of its own in the agents' session.
fn park(pane: &str) -> Result<()> {
    if has_session() {
        tmux(&[
            "break-pane",
            "-d",
            "-s",
            pane,
            "-t",
            &format!("={SESSION}:"),
        ])?;
        return Ok(());
    }
    // A session can't be made from an existing pane, so make one and drop its first window.
    let format = ["-P", "-F", "#{pane_id}"];
    let mut args = vec!["new-session", "-d", "-s", SESSION];
    args.extend(format);
    let extra = tmux(&args)?;
    tmux(&[
        "break-pane",
        "-d",
        "-s",
        pane,
        "-t",
        &format!("={SESSION}:"),
    ])?;
    tmux(&["kill-pane", "-t", &extra]).map(drop)
}

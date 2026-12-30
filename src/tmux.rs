//! Agents live in windows of a detached tmux session. The selected one is swapped into the pane
//! beside the sidebar, where a placeholder otherwise sits. A thread's terminal goes below its agent,
//! and has a window in that session while another thread is selected.

use crate::{config, hook::THREAD_VAR};
use color_eyre::{
    Result,
    eyre::{bail, eyre},
};
use std::{
    collections::HashMap,
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const SESSION: &str = "ao-agents";
/// Pane options that mark what is ours. Panes without them are never touched.
const THREAD_TAG: &str = "@ao_thread";
const TERMINAL_TAG: &str = "@ao_terminal";
const PLACEHOLDER_TAG: &str = "@ao_placeholder";
/// How much of the agent's height its terminal takes.
const TERMINAL_HEIGHT: &str = "30%";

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
    /// The thread whose agent runs in it.
    pub thread: Option<String>,
    /// The thread whose terminal it is.
    terminal: Option<String>,
    placeholder: bool,
    /// How many terminals show the pane's window.
    viewers: u16,
    window_width: u16,
    zoomed: bool,
}

const PANE_FORMAT: &str = "#{pane_id}\t#{session_name}\t#{window_id}\t#{pane_dead}\t#{@ao_thread}\t\
    #{@ao_terminal}\t#{@ao_placeholder}\t#{window_active_clients}\t#{window_width}\t\
    #{window_zoomed_flag}";

fn parse_pane(line: &str) -> Option<Pane> {
    let f: Vec<&str> = line.split('\t').collect();
    let [
        id,
        session,
        window,
        dead,
        thread,
        terminal,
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
        terminal: (!terminal.is_empty()).then(|| terminal.into()),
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

/// The sidebar's pane and the ones beside it.
pub struct Screen {
    sidebar: String,
    width: u16,
    placeholder: String,
    /// The agent swapped in for the placeholder.
    shown: Option<String>,
    /// The terminal below it.
    shown_terminal: Option<String>,
    /// Every terminal's pane, by thread.
    terminals: HashMap<String, String>,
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
            shown_terminal: None,
            terminals: HashMap::new(),
            window_width: 0,
            ao,
        };
        screen.rebuild()?;
        Ok(screen)
    }

    /// Start from a clean layout: after a crash, or when the user closed the pane beside us.
    fn rebuild(&mut self) -> Result<()> {
        self.shown = None;
        self.shown_terminal = None;
        let panes = panes()?;
        for p in &panes {
            if (p.thread.is_some() || p.terminal.is_some()) && p.session != SESSION {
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

    /// Change the sidebar's width, from the next poll.
    pub fn set_width(&mut self, width: u16) {
        self.width = width;
        self.window_width = 0;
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
        size(self.beside())
    }

    /// The pane beside the sidebar.
    fn beside(&self) -> &str {
        self.shown.as_deref().unwrap_or(&self.placeholder)
    }

    /// Show this thread's agent beside the sidebar, and its terminal below that if it has one.
    pub fn show(&mut self, thread: Option<&str>, agent: Option<&str>) -> Result<()> {
        self.show_agent(agent)?;
        self.show_terminal(thread)
    }

    /// Show this agent, or the placeholder for None.
    fn show_agent(&mut self, pane: Option<&str>) -> Result<()> {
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

    /// Show this thread's terminal, or nothing when it has none.
    fn show_terminal(&mut self, thread: Option<&str>) -> Result<()> {
        let find = |s: &Self| thread.and_then(|t| s.terminals.get(t).cloned());
        if find(self) == self.shown_terminal {
            return Ok(());
        }
        // A shell can have ended since the last poll.
        self.find_terminals(&panes()?);
        let new = find(self);
        match (&self.shown_terminal, &new) {
            (old, new) if old == new => {}
            // Swapping leaves the agent's size alone.
            (Some(old), Some(new)) => {
                tmux(&["swap-pane", "-d", "-s", new, "-t", old])?;
            }
            (Some(old), None) => park(old)?,
            (None, Some(new)) => {
                let mut args = vec!["join-pane", "-d", "-v", "-l", TERMINAL_HEIGHT];
                args.extend(["-s", new, "-t", self.beside()]);
                tmux(&args)?;
            }
            (None, None) => {}
        }
        self.shown_terminal = new;
        Ok(())
    }

    pub fn has_terminal(&self, thread: &str) -> bool {
        self.terminals.contains_key(thread)
    }

    fn find_terminals(&mut self, panes: &[Pane]) {
        let terminals = panes.iter();
        self.terminals = terminals
            .filter_map(|p| Some((p.terminal.clone()?, p.id.clone())))
            .collect();
        self.shown_terminal
            .take_if(|shown| !panes.iter().any(|p| p.id == *shown));
    }

    /// Go to the terminal of the thread that is shown. Starts the user's shell in this folder when
    /// there is none yet.
    pub fn focus_terminal(&mut self, thread: &str, cwd: &str) -> Result<()> {
        if let Some(pane) = &self.shown_terminal {
            return tmux(&["select-pane", "-t", pane]).map(drop);
        }
        // For `ao thread create`, as in the agent.
        let id = format!("{THREAD_VAR}={thread}");
        let env = home_env();
        let mut args = vec!["split-window", "-v", "-l", TERMINAL_HEIGHT];
        args.extend(["-P", "-F", "#{pane_id}", "-t", self.beside()]);
        args.extend(["-c", cwd, "-e", &id]);
        if let Some(env) = &env {
            args.extend(["-e", env]);
        }
        let pane = tmux(&args)?;
        let mut args = vec!["set", "-p", "-t", &pane, TERMINAL_TAG, thread, ";"];
        // Whatever the user's default is: leaving the shell closes the terminal.
        args.extend(["set", "-p", "-t", &pane, "remain-on-exit", "off"]);
        tmux(&args)?;
        self.terminals.insert(thread.into(), pane.clone());
        self.shown_terminal = Some(pane);
        Ok(())
    }

    /// End a thread's terminal and what runs in it, if it has one.
    pub fn close_terminal(&mut self, thread: &str) {
        if let Some(pane) = self.terminals.remove(thread) {
            self.shown_terminal.take_if(|shown| *shown == pane);
            // Gone already is fine.
            let _ = tmux(&["kill-pane", "-t", &pane]);
        }
    }

    pub fn kill(&mut self, pane: &str) -> Result<()> {
        if self.shown.as_deref() == Some(pane) {
            self.show_agent(None)?;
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
        let terminal = self.shown_terminal.as_deref().and_then(find);
        if find(&self.placeholder).is_none()
            || find(self.beside()).is_none_or(|p| p.window != window)
            || terminal.is_some_and(|p| p.window != window)
        {
            self.rebuild()?;
            all = panes()?;
        } else if width != self.window_width && !zoomed {
            self.fit()?;
        }
        self.find_terminals(&all);
        all.retain(|p| p.thread.is_some());
        Ok((all, viewers > 0))
    }

    pub fn focus_agent(&self) -> Result<()> {
        tmux(&["select-pane", "-t", self.beside()]).map(drop)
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

    /// Run a program in a popup over the window. Returns right away.
    pub fn popup(&self, cwd: &str, program: &[&str]) -> Result<()> {
        // tmux sets SHELL to the default shell in panes, but popups get the server's, which can
        // be anything. Programs such as an editor start their jobs with it.
        let shell = tmux(&["show", "-gv", "default-shell"])?;
        let shell = format!("SHELL={shell}");
        let mut child = Command::new("tmux")
            .args(["display-popup", "-E", "-w", "95%", "-h", "95%"])
            .args(["-t", &self.sidebar, "-d", cwd, "-e", &shell])
            .args(program)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    /// Send the agent and its terminal to windows of their own, where they keep running.
    pub fn close(&mut self) {
        let _ = self.show(None, None);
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
pub fn own_pane() -> Result<String> {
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
    // The agents' session ends with its last window, and is made when there is none. The sidebar
    // can do either at any moment, such as when the agent it shows was just ended.
    let mut tries = 0;
    let pane = loop {
        match open_window(thread, name, cwd, size) {
            Err(_) if tries < 3 => std::thread::sleep(Duration::from_millis(50)),
            result => break result?,
        }
        tries += 1;
    };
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

/// Run a thread's agent in a new window of the agents' session, and return its pane.
fn open_window(thread: &str, name: &str, cwd: &str, size: &str) -> Result<String> {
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
    tmux(&args)
}

/// The panes with an agent that still runs.
pub fn agents() -> Result<Vec<String>> {
    let mut panes = panes()?;
    panes.retain(|p| p.thread.is_some() && !p.dead);
    Ok(panes.into_iter().map(|p| p.id).collect())
}

/// Send a prompt to an agent that is at work, which queues it. Fails when it doesn't show up in the
/// agent's input, such as when a dialog is open: Enter would answer that.
pub fn send(pane: &str, prompt: &str) -> Result<()> {
    // The end, as a long prompt can scroll. Without spaces, as it wraps.
    let squeeze = |s: &str| s.split_whitespace().collect::<String>();
    let text = squeeze(prompt);
    let end = text.char_indices().rev().nth(39).map_or(0, |(i, _)| i);
    // An earlier prompt can look the same.
    let shown = || -> Result<usize> {
        let screen = tmux(&["capture-pane", "-p", "-t", pane])?;
        Ok(squeeze(&screen).matches(&text[end..]).count())
    };
    // Keys don't reach the agent while the user is scrolled back.
    tmux(&["copy-mode", "-q", "-t", pane])?;
    let before = shown()?;
    // Claude puts away what the user had typed, and brings it back after the next prompt.
    tmux(&["send-keys", "-t", pane, "C-s"])?;
    let buffer = format!("ao-{}", std::process::id());
    let mut load = Command::new("tmux")
        .args(["load-buffer", "-b", &buffer, "-"])
        .stdin(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = load.stdin.take() {
        stdin.write_all(prompt.as_bytes())?;
    }
    if !load.wait()?.success() {
        bail!("tmux: could not take the prompt");
    }
    tmux(&["paste-buffer", "-p", "-d", "-b", &buffer, "-t", pane])?;
    let start = Instant::now();
    while shown()? <= before {
        if start.elapsed() > Duration::from_secs(1) {
            bail!("the agent doesn't take a prompt now");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    tmux(&["send-keys", "-t", pane, "Enter"]).map(drop)
}

/// End an agent from outside the sidebar, which repairs its own layout.
pub fn kill(pane: &str) {
    // Gone already is fine.
    let _ = tmux(&["kill-pane", "-t", pane]);
}

/// End a thread's agent and terminal from outside the sidebar, which repairs its own layout.
pub fn end(thread: &str) -> Result<()> {
    let is_its = |id: &Option<String>| id.as_deref() == Some(thread);
    for p in panes()? {
        if is_its(&p.thread) || is_its(&p.terminal) {
            kill(&p.id);
        }
    }
    Ok(())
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

//! Runs the built program in a tmux server of its own, with a script in place of Claude, and
//! checks what is on screen and in the project's folder.

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const AO: &str = env!("CARGO_BIN_EXE_ao");

struct Tmux {
    dir: TempDir,
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.command(&["kill-server"]).output();
    }
}

impl Tmux {
    /// A shell in a git repository, in a 120x40 window.
    fn shell() -> Self {
        let t = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(t.path("repo")).unwrap();
        std::fs::create_dir(t.path("home")).unwrap();
        std::fs::create_dir(t.path("code")).unwrap();
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude");
        let code = t.path("code");
        t.configure(&format!(
            "claude = {fake:?}\nauto_name = false\npost_create = [\"echo ready > setup.txt\"]\n\
             project_search = [{code:?}]\n"
        ));
        t.git(&["init", "-q", "-b", "main"]);
        t.git(&["commit", "-qm", "first", "--allow-empty"]);
        let home = format!("AO_HOME={}", t.path("home"));
        let claude = format!("CLAUDE_CONFIG_DIR={}", t.path("claude"));
        let repo = t.path("repo");
        let mut args = vec!["new-session", "-d", "-s", "main", "-x", "120", "-y", "40"];
        args.extend(["-c", &repo, "-e", &home, "-e", &claude, "sh"]);
        assert!(t.command(&args).status().unwrap().success());
        t
    }

    /// The same, with ao running and the repository added.
    fn start() -> Self {
        let t = Self::shell();
        t.open();
        t.sees("No projects yet");
        t.keys(&["a"]);
        t.sees("Add a project");
        // The current folder is filled in already.
        t.keys(&["Enter"]);
        t.sees(" repo");
        t
    }

    /// Start ao, with a stand-in for the system's clipboard so that the real one is left alone.
    fn open(&self) {
        let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bin");
        self.keys(&[&format!("PATH={}:$PATH {AO}", bin.display()), "Enter"]);
        self.sees("? keys");
    }

    fn configure(&self, text: &str) {
        std::fs::write(self.path("home/config.toml"), text).unwrap();
    }

    fn path(&self, name: &str) -> String {
        let dir = self.dir.path().canonicalize().unwrap();
        dir.join(name).to_str().unwrap().into()
    }

    fn write(&self, name: &str, text: &[u8]) {
        std::fs::write(Path::new(&self.path("repo")).join(name), text).unwrap();
    }

    /// A session Claude ran earlier in a folder, as it records them.
    fn session(&self, folder: &str, id: &str, lines: &[&str]) {
        let cwd = self.path(folder);
        let name = cwd.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let dir = Path::new(&self.path("claude")).join("projects").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let text = lines.join("\n").replace("CWD", &cwd);
        std::fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-C", &self.path("repo")])
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("tmux");
        c.args(["-S", &self.path("tmux"), "-f", "/dev/null"])
            .args(args);
        c.env_remove("TMUX").env_remove("TMUX_PANE");
        // Set when the tests themselves run in a thread.
        c.env_remove("AO_THREAD_ID");
        // Where direnv keeps its approvals.
        c.env("XDG_DATA_HOME", self.path("data"));
        c
    }

    /// Commit an `.envrc`, without approving it.
    fn commit_envrc(&self) {
        self.write(".envrc", b"export FROM_ENVRC=1\n");
        self.git(&["add", ".envrc"]);
        self.git(&["commit", "-qm", "envrc"]);
    }

    /// Approve the repository's `.envrc`, as the user would.
    fn direnv_allow(&self) {
        let mut c = Command::new("direnv");
        c.args(["allow", &self.path("repo")]);
        c.env("XDG_DATA_HOME", self.path("data"));
        assert!(c.status().expect("direnv is installed").success());
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// Press keys in the sidebar, the window's first pane.
    fn keys(&self, keys: &[&str]) {
        let mut args = vec!["send-keys", "-t", "main:0.0"];
        args.extend(keys);
        self.run(&args);
    }

    /// Send a mouse event to the sidebar, on the line with this text.
    #[track_caller]
    fn mouse(&self, button: u8, text: &str) {
        self.sees(text);
        let screen = self.run(&["capture-pane", "-p", "-t", "main:0.0"]);
        let row = screen.lines().position(|l| l.contains(text)).unwrap() + 1;
        self.type_text(&format!("\x1b[<{button};5;{row}M"));
    }

    #[track_caller]
    fn click(&self, text: &str) {
        self.mouse(0, text);
    }

    fn type_text(&self, text: &str) {
        self.keys(&["-l", text]);
    }

    /// Type a line into the agent beside the sidebar.
    fn tell(&self, text: &str) {
        self.run(&["send-keys", "-t", "main:0.1", text, "Enter"]);
    }

    fn panes(&self) -> usize {
        self.run(&["list-panes", "-t", "main:0"]).lines().count()
    }

    /// Wait until the sidebar and the pane beside it look right.
    #[track_caller]
    fn wait(&self, what: &str, done: impl Fn(&str, &str) -> bool) {
        let capture = |pane| self.run(&["capture-pane", "-p", "-t", pane]);
        let start = Instant::now();
        loop {
            let (left, right) = (capture("main:0.0"), capture("main:0.1"));
            if done(&left, &right) {
                return;
            }
            if start.elapsed() > Duration::from_secs(15) {
                panic!("no {what}\n{left}\n-----\n{right}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[track_caller]
    fn sees(&self, text: &str) {
        self.wait(text, |left, _| left.contains(text));
    }

    #[track_caller]
    fn misses(&self, text: &str) {
        self.wait(&format!("end to {text}"), |left, _| !left.contains(text));
    }

    #[track_caller]
    fn agent_says(&self, text: &str) {
        self.wait(text, |_, right| right.contains(text));
    }

    /// Start a thread and wait for its first answer.
    #[track_caller]
    fn thread(&self, prompt: &str) {
        self.begin(prompt);
        self.agent_says(&format!("did {prompt}"));
        self.sees(&format!("✓ {prompt}"));
    }

    /// Archive the selected thread.
    #[track_caller]
    fn archive(&self, title: &str) {
        self.keys(&["d"]);
        self.sees(&format!("Archive \"{title}\"?"));
        self.keys(&["Enter"]);
        self.misses("esc go back");
    }

    /// What ao prints with these arguments, run in the repository in a window of its own.
    fn ao(&self, args: &str) -> String {
        let (out, done, repo) = (self.path("out.txt"), self.path("done"), self.path("repo"));
        let home = format!("AO_HOME={}", self.path("home"));
        let line = format!("{AO} {args} > {out} 2>&1; touch {done}");
        let mut window = vec!["new-window", "-d", "-t", "main:", "-c", &repo];
        window.extend(["-e", &home, &line]);
        self.run(&window);
        self.wait("end to ao", |_, _| Path::new(&done).exists());
        std::fs::remove_file(done).unwrap();
        std::fs::read_to_string(out).unwrap()
    }

    /// Run ao and check what it prints.
    #[track_caller]
    fn ao_says(&self, args: &str, text: &str) {
        let out = self.ao(args);
        assert!(out.contains(text), "no {text} in\n{out}");
    }

    /// Wait until an archived thread's worktree is gone, for git too.
    #[track_caller]
    fn worktree_goes(&self, name: &str) {
        let path = self.path(&format!("repo__worktrees/{name}"));
        self.wait("end to the worktree", |_, _| {
            let known = self.git(&["worktree", "list"]);
            !Path::new(&path).exists() && !known.contains(&format!("repo__worktrees/{name}"))
        });
    }

    #[track_caller]
    fn begin(&self, prompt: &str) {
        self.keys(&["n"]);
        self.sees("New thread");
        self.type_text(prompt);
        self.keys(&["Enter"]);
        self.misses("New thread");
    }

    #[track_caller]
    fn begin_in_worktree(&self, prompt: &str) {
        self.keys(&["n"]);
        self.sees("New thread");
        self.type_text(prompt);
        self.keys(&["Tab", "Tab", "Tab", "Right"]);
        self.sees("a new worktree");
        self.keys(&["Enter"]);
        self.misses("New thread");
    }
}

/// Whether the texts appear from top to bottom.
fn in_order(screen: &str, texts: &[&str]) -> bool {
    let at: Vec<_> = texts.iter().map(|t| screen.find(t)).collect();
    at.iter().all(Option::is_some) && at.is_sorted()
}

/// Whether the thread is listed with this project below its name.
fn in_project(screen: &str, thread: &str, project: &str) -> bool {
    let mut lines = screen.lines().skip_while(|l| !l.contains(thread));
    lines.nth(1).is_some_and(|l| l.trim() == project)
}

// Starting and stopping

#[test]
fn needs_tmux() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(AO)
        .env("AO_HOME", dir.path())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("start it inside a tmux session"));
}

#[test]
fn config_typos_are_reported() {
    let t = Tmux::shell();
    t.configure("sidebar_widht = 3\n");
    t.keys(&[AO, "Enter"]);
    t.sees("sidebar_widht");
    t.sees("config.toml");
}

#[test]
fn a_second_ao_goes_to_the_sidebar() {
    let t = Tmux::start();
    t.thread("alpha");
    let home = format!("AO_HOME={}", t.path("home"));
    let active = || {
        let format = "#{window_index}.#{pane_index}";
        t.run(&["display", "-p", "-t", "main:", format])
    };

    // From another window, with the agent focused in the sidebar's.
    t.run(&["select-pane", "-t", "main:0.1"]);
    t.run(&[
        "new-window",
        "-t",
        "main:",
        "-n",
        "second",
        "-e",
        &home,
        "sh",
    ]);
    assert_eq!(active(), "1.0");
    t.run(&["send-keys", "-t", "main:second", AO, "Enter"]);
    t.wait("jump to the sidebar", |_, _| active() == "0.0");

    // From another session, in a terminal that shows it.
    t.run(&["new-session", "-d", "-s", "other", "-e", &home, "sh"]);
    let attach = format!("env -u TMUX tmux -S {} attach -t other", t.path("tmux"));
    t.run(&["new-session", "-d", "-s", "terminal", &attach]);
    let shown = || t.run(&["list-clients", "-F", "#{session_name}"]);
    t.wait("terminal", |_, _| shown() == "other");
    t.run(&["send-keys", "-t", "other:", AO, "Enter"]);
    t.wait("jump to the session", |_, _| shown() == "main");

    // The first one carries on.
    t.agent_says("did alpha");
    t.thread("beta");
}

#[test]
fn a_second_ao_in_another_tmux_server_is_refused() {
    let t = Tmux::start();
    let other = Tmux::shell();
    let home = format!("AO_HOME={}", t.path("home"));
    other.keys(&[&format!("{home} {AO}"), "Enter"]);
    other.sees("already running in another tmux server");
}

#[test]
fn agents_survive_switching_and_quitting() {
    let t = Tmux::start();
    t.thread("alpha");
    t.thread("beta");
    t.keys(&["G"]);
    t.agent_says("did alpha");
    t.keys(&["g"]);
    t.agent_says("did beta");

    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.open();
    // The same process: it still shows how it started.
    t.wait("beta", |_, right| {
        right.contains("fake startup") && right.contains("did beta")
    });
    t.tell("gamma");
    t.agent_says("did gamma");
}

#[test]
fn opening_starts_every_agent_that_is_not_running() {
    let t = Tmux::start();
    t.thread("gamma");
    t.archive("gamma");
    t.thread("beta");
    t.keys(&["x"]);
    t.sees("○ beta");
    t.thread("alpha");

    // As when the tmux server restarted: the agents are gone, and nobody saw them go.
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.run(&["kill-session", "-t", "=ao-agents"]);
    t.open();
    t.wait("both running", |left, _| {
        left.contains("● alpha") && left.contains("● beta")
    });
    t.agent_says("fake resume");
    let agents = t.run(&["list-panes", "-a", "-F", "#{@ao_thread}"]);
    assert_eq!(agents.lines().filter(|l| !l.is_empty()).count(), 2);
}

#[test]
fn a_killed_sidebar_recovers() {
    let t = Tmux::start();
    t.thread("alpha");
    let shell = t.run(&["display", "-p", "-t", "main:0.0", "#{pane_pid}"]);
    let killed = Command::new("pkill").args(["-KILL", "-P", &shell]).status();
    assert!(killed.unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    t.keys(&["stty sane; clear", "Enter"]);
    t.open();
    t.wait("alpha", |_, right| {
        right.contains("fake startup") && right.contains("did alpha")
    });
    assert_eq!(t.panes(), 2);
}

#[test]
fn closing_the_agents_pane_stops_the_thread() {
    let t = Tmux::start();
    t.thread("alpha");
    t.run(&["kill-pane", "-t", "main:0.1"]);
    t.sees("○ alpha");
    t.agent_says("Press enter to resume");
    t.agent_says("answer to alpha");
    assert_eq!(t.panes(), 2);
}

// Status

#[test]
fn status_follows_the_agent() {
    let t = Tmux::start();
    t.begin("ask alpha");
    t.sees("! ask alpha");
    t.tell("yes");
    t.sees("✓ ask alpha");
    t.tell("stop now");
    t.sees("⊘ ask alpha");

    t.tell("/exit");
    t.sees("○ ask alpha");
    t.keys(&["Enter"]);
    t.agent_says("fake resume");
    t.sees("● ask alpha");

    t.tell("/crash");
    t.agent_says("exit status: 3");
    t.sees("✕ ask alpha");
    t.tell("");
    t.sees("○ ask alpha");
}

#[test]
fn threads_that_need_you_come_first_and_ring() {
    let t = Tmux::start();
    t.thread("idle");
    t.keys(&["x"]);
    t.sees("○ idle");
    t.begin("wait busy");
    t.begin("ask me");
    t.wait("order", |left, _| {
        in_order(left, &["! ask me", "○ idle", "Working", "wait busy"])
    });
    t.keys(&["j"]);
    t.agent_says("Press enter to resume");
    t.keys(&["Tab"]);
    t.agent_says("allow?");
    let bell = t.run(&["display", "-p", "-t", "main:0", "#{window_bell_flag}"]);
    assert_eq!(bell, "1");
}

#[test]
fn a_thread_goes_to_the_top_when_it_comes_back() {
    let t = Tmux::start();
    // Times are in whole seconds.
    let next_second = || std::thread::sleep(Duration::from_millis(1100));
    t.begin("wait alpha");
    t.keys(&["N"]);
    t.sees("No project ");
    t.type_text("beta");
    t.keys(&["Enter"]);
    t.agent_says("did beta");
    t.wait("alpha below", |left, _| {
        in_order(left, &["✓ beta", "Working", "wait alpha"])
            && in_project(left, "beta", "No project")
            && in_project(left, "wait alpha", "repo")
    });
    next_second();
    t.write("go", b"");
    t.wait("alpha on top", |left, _| {
        in_order(left, &["✓ wait alpha", "✓ beta"]) && !left.contains("Working")
    });

    // Stopping and resuming leave it in its place, and a prompt doesn't.
    next_second();
    t.keys(&["x"]);
    t.sees("○ beta");
    t.keys(&["Enter"]);
    t.wait("beta in its place", |left, _| {
        in_order(left, &["✓ wait alpha", "● beta"])
    });
    t.tell("more");
    t.wait("beta on top", |left, _| {
        in_order(left, &["✓ beta", "✓ wait alpha"])
    });

    // So does coming back from being settled.
    t.keys(&["G", "s"]);
    t.sees("1 settled");
    t.keys(&["v"]);
    t.wait("alpha settled", |left, _| {
        in_order(left, &["✓ beta", "Settled", "· wait alpha"])
    });
    next_second();
    t.keys(&["G", "s"]);
    t.wait("alpha on top again", |left, _| {
        in_order(left, &["wait alpha", "✓ beta"]) && !left.contains("Settled")
    });
}

#[test]
fn a_thread_waits_for_its_background_work_out_of_the_way() {
    let t = Tmux::start();
    t.begin("monitor alpha");
    t.sees("◷ monitor alpha");
    // News that isn't the last leaves it there.
    t.write("tick", b"");
    t.agent_says("heard Build started");
    t.sees("◷ monitor alpha");
    t.keys(&["s"]);
    t.sees("still busy");
    let bell = || t.run(&["display", "-p", "-t", "main:0", "#{window_bell_flag}"]);
    assert_eq!(bell(), "0");
    t.thread("beta");
    t.wait("alpha below", |left, _| {
        in_order(left, &["✓ beta", "Working", "◷ monitor alpha"])
    });

    std::thread::sleep(Duration::from_millis(1100));
    t.write("go", b"");
    t.wait("alpha on top", |left, _| {
        in_order(left, &["✓ monitor alpha", "✓ beta"]) && !left.contains("Working")
    });

    // What woke it is told in a few words.
    t.keys(&["g", "x"]);
    t.wait("the news", |_, right| {
        in_order(right, &["You", "Build ended", "answer to Build ended"])
            && !right.contains("<task-notification>")
    });
}

#[test]
fn a_thread_waits_for_its_scheduled_prompt() {
    let t = Tmux::start();
    t.begin("later alpha");
    t.wait("alpha waiting", |left, _| {
        in_order(left, &["Working", "◷ later alpha"])
    });
    t.write("go", b"");
    t.sees("✓ later alpha");
}

#[test]
fn the_hook_is_silent_whatever_it_gets() {
    let dir = tempfile::tempdir().unwrap();
    for thread in [None, Some("unknown")] {
        let mut c = Command::new(AO);
        c.arg("hook").env("AO_HOME", dir.path());
        if let Some(thread) = thread {
            c.env("AO_THREAD_ID", thread);
        }
        // The child reads an empty stdin.
        let out = c.stdin(std::process::Stdio::null()).output().unwrap();
        assert!(out.status.success());
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
    }
}

// Organizing threads

#[test]
fn settling_hides_a_thread_until_it_is_wanted() {
    let t = Tmux::start();
    t.thread("alpha");
    t.begin("wait beta");
    t.keys(&["s"]);
    t.sees("still busy");
    t.write("go", b"");
    t.sees("✓ wait beta");
    t.keys(&["s"]);
    t.misses("✓ wait beta");
    t.sees("0 snoozed · 1 settled");

    t.keys(&["v"]);
    t.sees("· wait beta");
    t.keys(&["G", "Enter"]);
    t.agent_says("fake resume");
    t.keys(&["v"]);
    t.sees("● wait beta");
}

#[test]
fn a_snoozed_thread_wakes_when_it_is_done() {
    let t = Tmux::start();
    t.begin("wait alpha");
    t.keys(&["z"]);
    t.sees("until tomorrow 09:00");
    t.keys(&["1"]);
    t.sees("1 snoozed · 0 settled");
    t.misses("wait alpha");
    t.write("go", b"");
    t.sees("✓ wait alpha");
}

#[test]
fn y_copies_what_the_thread_is_known_by() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    let clipboard = || std::fs::read_to_string(t.path("home/clipboard")).unwrap();
    // The thread id comes first, then its name and branch.
    t.keys(&["y"]);
    t.sees("enter copy");
    t.sees("project folder");
    t.keys(&["Down", "Down", "Enter"]);
    t.sees("Copied the branch");
    assert!(clipboard().starts_with("alpha"), "{}", clipboard());
    assert_eq!(t.run(&["show-buffer"]), clipboard());
    t.keys(&["y", "Down", "Down", "Up", "Enter"]);
    t.sees("Copied the name");
    assert_eq!(clipboard(), "alpha");
    // Typing finds one.
    t.keys(&["y"]);
    t.sees("enter copy");
    t.type_text("projfold");
    t.misses("thread id");
    t.keys(&["Enter"]);
    t.sees("Copied the project folder");
    assert_eq!(clipboard(), t.path("repo"));
    t.keys(&["y"]);
    t.sees("enter copy");
    t.keys(&["Escape"]);
    t.misses("enter copy");
}

#[test]
fn search_finds_old_prompts_in_settled_threads() {
    let t = Tmux::start();
    t.thread("alpha");
    t.tell("mend the 100% fence");
    t.agent_says("did mend the 100% fence");
    t.sees("✓ alpha");
    t.keys(&["s"]);
    t.sees("1 settled");
    t.thread("beta");

    t.keys(&["/"]);
    t.type_text("100% f");
    t.wait("match", |left, _| {
        left.contains("alpha") && !left.contains("beta")
    });
    // Not a wildcard.
    t.type_text("%");
    t.misses("alpha");
    t.keys(&["Escape"]);
    t.sees("✓ beta");
}

#[test]
fn renaming_beats_the_prompt() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.keys(&["Enter"]);
    t.sees("● new thread");
    t.tell("/compact");
    t.agent_says("did /compact");
    t.sees("✓ new thread");
    t.keys(&["E"]);
    t.sees("name: new thread");
    t.type_text(" two");
    t.keys(&["Enter"]);
    t.tell("something else");
    t.agent_says("did something else");
    t.sees("✓ new thread two");
}

#[test]
fn claude_names_a_thread_when_asked() {
    let t = Tmux::start();
    t.thread("alpha");
    t.keys(&["R"]);
    t.sees("no name today");
    t.sees("✓ alpha");
    t.write("name", b"\"Fence repairs\"\n");
    t.keys(&["R"]);
    t.sees("✓ Fence repairs");
    // The agent beside it didn't notice.
    t.tell("more");
    t.agent_says("did more");
    t.sees("✓ Fence repairs");
}

#[test]
fn a_thread_without_a_prompt_cannot_be_named_by_claude() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.keys(&["Enter"]);
    t.sees("● new thread");
    t.keys(&["R"]);
    t.sees("nothing to name it");
}

#[test]
fn names_follow_the_work_until_the_user_types_one() {
    let t = Tmux::shell();
    let config = std::fs::read_to_string(t.path("home/config.toml")).unwrap();
    t.configure(&config.replace("auto_name = false\n", ""));
    t.write("name", b"Fence repairs\n");
    t.open();
    t.keys(&["a"]);
    t.sees("Add a project");
    t.keys(&["Enter"]);
    t.sees(" repo");
    t.begin("alpha");
    t.sees("✓ Fence repairs");
    // Names are dated by the second.
    std::thread::sleep(Duration::from_millis(1100));
    t.write("name", b"Gate paint\n");
    t.tell("more");
    t.sees("✓ Gate paint");

    t.keys(&["E"]);
    t.sees("name: Gate paint");
    t.type_text(" job");
    t.keys(&["Enter"]);
    t.sees("✓ Gate paint job");
    t.write("name", b"Something else\n");
    t.tell("again");
    t.agent_says("did again");
    std::thread::sleep(Duration::from_secs(3));
    t.sees("✓ Gate paint job");
    t.keys(&["R"]);
    t.sees("✓ Something else");
}

#[test]
fn pasted_prompts_name_the_thread_too() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.keys(&["Enter"]);
    t.sees("● new thread");
    // Escaped once for the JSON event, and once for the script that writes it.
    t.tell(r#"<pasted_content id=\\"0446\\">\\nmend it\\n</pasted_content>"#);
    t.sees("✓ mend it");
}

#[test]
fn a_thread_can_start_in_another_mode() {
    let t = Tmux::start();
    t.thread("alpha");
    t.agent_says("mode bypassPermissions");
    t.keys(&["n"]);
    t.sees("bypass: never asks");
    t.type_text("beta");
    t.keys(&["Tab", "Tab", "Right"]);
    t.sees("auto: asks about risky actions");
    t.keys(&["Enter"]);
    t.agent_says("mode auto");
}

#[test]
fn a_thread_can_use_chrome() {
    let t = Tmux::start();
    t.thread("alpha");
    t.agent_says("chrome unset");
    t.keys(&["n"]);
    t.sees("as in Claude's settings");
    t.type_text("beta");
    // The last field.
    t.keys(&["BTab", "Right"]);
    t.sees("on: can use your browser");
    t.keys(&["Enter"]);
    t.agent_says("chrome on");
    t.sees("✓ beta");
    // It keeps it when resumed.
    t.tell("/exit");
    t.sees("○ beta");
    t.keys(&["Enter"]);
    t.wait("resume with chrome", |_, right| {
        right.contains("fake resume") && right.contains("chrome on")
    });
}

#[test]
fn a_running_thread_gets_chrome_and_loses_it_again() {
    let t = Tmux::start();
    t.thread("alpha");
    t.agent_says("chrome unset");
    let session = session_id(&t);
    t.keys(&["C"]);
    t.sees("Chrome: on");
    t.agent_says("fake resume");
    t.agent_says("chrome on");
    t.agent_says(&format!("session {session}"));

    t.ao_says("thread chrome alpha", "can use Chrome already");
    t.ao_says("thread chrome alpha --off", "Claude's own settings");
    t.agent_says("chrome unset");
    t.sees("● alpha");

    // A stopped one stays stopped, and has it once it is resumed.
    t.keys(&["x"]);
    t.sees("○ alpha");
    t.ao_says("thread chrome alpha", "can use Chrome");
    t.sees("○ alpha");
    t.keys(&["r"]);
    t.agent_says("chrome on");
    t.sees("● alpha");

    // Starting again would end the turn.
    t.tell("wait");
    t.wait("work", |left, _| in_order(left, &["Working", "alpha"]));
    t.ao_says("thread chrome alpha --off", "is busy");
    t.keys(&["C"]);
    t.sees("the agent is busy");
    t.write("go", b"");
    t.agent_says("did wait");
}

#[test]
fn the_prompt_completes_skills_and_commands() {
    let t = Tmux::start();
    let file = |path: &str, text: &str| {
        let path = Path::new(&t.path("")).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    file(
        "claude/skills/ship/SKILL.md",
        "---\nname: ship\ndescription: Merge it when it is green\n---\nShip it.\n",
    );
    file(
        "claude/skills/quiet/SKILL.md",
        "---\nname: quiet\nuser-invocable: false\n---\n",
    );
    file(
        "repo/.claude/commands/tidy/review-all.md",
        "# Review every file\n",
    );
    file("tools/.claude-plugin/plugin.json", r#"{"name": "tools"}"#);
    file(
        "tools/skills/lint/SKILL.md",
        "---\ndescription: >\n  Lint the\n  code\n---\n",
    );
    file("off/skills/gone/SKILL.md", "---\nname: gone\n---\n");
    let installed = format!(
        r#"{{"plugins": {{"tools@m": [{{"scope": "user", "installPath": "{}"}}],
        "off@m": [{{"scope": "user", "installPath": "{}"}}]}}}}"#,
        t.path("tools"),
        t.path("off"),
    );
    file("claude/plugins/installed_plugins.json", &installed);
    file(
        "claude/settings.json",
        r#"{"enabledPlugins": {"off@m": false}}"#,
    );

    // A / at the start offers them all, with what they do.
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("/");
    t.sees("/review-all");
    t.sees("Review every file");
    t.sees("Merge it when it is green");
    t.sees("/tools:lint");
    t.sees("Lint the code");
    t.sees("tab complete");
    let screen = t.run(&["capture-pane", "-p", "-t", "main:0.0"]);
    assert!(
        !screen.contains("quiet") && !screen.contains("gone"),
        "{screen}"
    );

    // Typing narrows them, and tab completes the one chosen.
    t.type_text("sh");
    t.misses("/review-all");
    t.keys(&["Tab"]);
    t.misses("Merge it when it is green");
    t.type_text("now");
    t.keys(&["Enter"]);
    t.agent_says("did /ship now");

    // Enter completes the chosen one and starts it.
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("/");
    t.sees("/tools:lint");
    t.keys(&["Down", "Down"]);
    t.keys(&["Enter"]);
    t.agent_says("did /tools:lint");

    // Not past the command, nor in normal mode.
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("/ship ");
    t.misses("Merge it when it is green");
    t.keys(&["BSpace"]);
    t.sees("Merge it when it is green");
    t.keys(&["Escape"]);
    t.misses("Merge it when it is green");
}

#[test]
fn the_prompt_has_vim_keys() {
    let t = Tmux::start();
    // Esc leaves insert mode, and then cancels.
    t.keys(&["n"]);
    t.sees("INSERT");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.keys(&["Escape"]);
    t.misses("New thread");

    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("fix the bug");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.type_text("0cw");
    t.sees("INSERT");
    t.type_text("find");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.sees("find the bug");
    t.type_text("dd");
    t.misses("find the bug");
    t.type_text("u");
    t.sees("find the bug");
    t.keys(&["Enter"]);
    t.agent_says("did find the bug");
}

#[test]
fn an_unstarted_prompt_is_kept_per_project() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("half a thought");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.keys(&["Escape"]);
    t.misses("New thread");

    // Not in another project.
    t.keys(&["N"]);
    t.sees("New thread");
    t.misses("half a thought");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.keys(&["Escape"]);
    t.misses("New thread");

    // Not even when ao is killed.
    let shell = t.run(&["display", "-p", "-t", "main:0.0", "#{pane_pid}"]);
    let killed = Command::new("pkill").args(["-KILL", "-P", &shell]).status();
    assert!(killed.unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    t.keys(&["stty sane; clear", "Enter"]);
    t.open();
    t.keys(&["n"]);
    t.sees("half a thought");
    t.type_text(" finished");
    t.keys(&["Enter"]);
    t.agent_says("did half a thought finished");

    // Starting it is the end of it.
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("next");
    t.keys(&["Enter"]);
    t.agent_says("did next");
    t.wait("a fresh prompt", |_, right| !right.contains("thought"));
}

#[test]
fn the_prompt_has_vim_text_objects_and_visual_mode() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("fix (the old) \"bug\" now");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    // On the bracket, then into the quotes after the cursor, then the last word with its blank.
    t.type_text("0wci(");
    t.sees("INSERT");
    t.type_text("a new");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.type_text("di\"");
    t.sees("fix (a new) \"\" now");
    t.type_text("$daw");
    t.misses("now");
    t.type_text("0ved");
    t.misses("fix");
    t.sees("(a new) \"\"");

    t.type_text("ojust this");
    t.sees("INSERT");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.type_text("ggV");
    t.sees("V-LINE");
    t.type_text("d");
    t.misses("a new");
    t.keys(&["Enter"]);
    t.agent_says("did just this");
}

#[test]
fn the_prompt_has_a_block_mode() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("abc one");
    t.keys(&["M-Enter"]);
    t.type_text("abc two");
    t.keys(&["M-Enter"]);
    t.type_text("abc six");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.type_text("gg0");
    t.keys(&["C-v"]);
    t.sees("V-BLOCK");
    t.type_text("jjlld");
    t.sees("NORMAL");
    t.wait("block deleted", |left, _| {
        !left.contains("abc") && in_order(left, &[" one", " two", " six"])
    });
    // Typed on the first line, for all of them.
    t.keys(&["C-v"]);
    t.sees("V-BLOCK");
    t.type_text("jjI");
    t.sees("INSERT");
    t.type_text("x-");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    t.wait("block insert", |left, _| {
        in_order(left, &["x- one", "x- two", "x- six"])
    });
}

#[test]
fn a_block_keeps_its_column_on_short_lines() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("INSERT");
    t.type_text("abcdef");
    t.keys(&["M-Enter"]);
    t.type_text("ab");
    t.keys(&["M-Enter"]);
    t.type_text("abcdef");
    t.keys(&["Escape"]);
    t.sees("NORMAL");
    // Through the short line and out the other side, wide as on the first.
    t.type_text("gg0l");
    t.keys(&["C-v"]);
    t.sees("V-BLOCK");
    t.type_text("llljjd");
    t.wait("block deleted", |left, _| {
        in_order(left, &["Prompt    af ", "NORMAL    a ", "          af "])
    });
}

#[test]
fn a_long_prompt_wraps() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.type_text(&format!("alpha {} omega", "word ".repeat(20).trim()));
    // Without wrapping, the start would scroll out of sight.
    t.wait("wrapped prompt", |left, _| {
        let line = |word| left.lines().position(|l| l.contains(word));
        matches!((line("alpha"), line("omega")), (Some(a), Some(o)) if o > a)
    });
}

#[test]
fn an_archived_thread_can_be_brought_back() {
    let t = Tmux::start();
    t.thread("beta");
    t.keys(&["s"]);
    t.sees("1 settled");
    t.thread("alpha");
    t.keys(&["d"]);
    t.sees("Archive \"alpha\"?");
    t.keys(&["Escape"]);
    t.misses("Archive \"alpha\"?");
    t.sees("✓ alpha");
    t.archive("alpha");
    t.misses("✓ alpha");

    // The sidebar doesn't list it, not even in a search.
    t.keys(&["v"]);
    t.wait("only beta", |left, _| {
        left.contains("· beta") && !left.contains("· alpha")
    });
    t.keys(&["/"]);
    t.type_text("a");
    t.sees("· beta");
    t.type_text("lpha");
    t.misses("beta");
    t.misses("· alpha");
    t.keys(&["Escape"]);
    t.sees("· beta");

    t.ao_says("thread resume Alpha", "Resumed \"alpha\"");
    t.sees("● alpha");
    t.keys(&["g"]);
    t.agent_says("fake resume");
    t.ao_says("thread resume alpha", "\"alpha\" is already running");
    t.ao_says("thread resume gamma", "there is no thread gamma");
}

#[test]
fn an_archived_thread_is_found_with_a_fuzzy_search() {
    let t = Tmux::start();
    t.keys(&["A"]);
    t.sees("there are no archived threads");
    t.thread("mend the login page");
    t.tell("paint the 100% fence");
    t.agent_says("did paint the 100% fence");
    t.sees("✓ mend the login page");
    t.archive("mend the login page");
    t.thread("long pagination");
    t.archive("long pagination");
    t.thread("gamma");

    t.keys(&["A"]);
    t.wait("the latest first, without open threads", |left, _| {
        let list = left.split("Archived threads").nth(1).unwrap_or_default();
        in_order(list, &["long pagination", "mend the login page"]) && !list.contains("gamma")
    });
    let search = |text: &str| {
        t.keys(&["BSpace"; 20]);
        t.sees("long pagination");
        t.type_text(text);
    };
    // Both have the letters, but only one has the word.
    t.type_text("login");
    t.wait("the best first", |left, _| {
        in_order(left, &["mend the login page", "long pagination"])
    });
    let only_login = |left: &str| left.contains("mend the login") && !left.contains("long pag");
    // Words in any order, with letters left out, and in the project's name.
    search("PGE mnd repo");
    t.wait("match in the name", |left, _| only_login(left));
    search("100% fen");
    t.wait("match in a prompt", |left, _| only_login(left));
    t.type_text("x");
    t.sees("No matches");
    t.keys(&["Enter"]);
    t.sees("No matches");
    t.keys(&["BSpace"]);
    t.wait("match again", |left, _| only_login(left));

    t.keys(&["Enter"]);
    t.misses("Archived threads");
    t.sees("● mend the login page");
    t.agent_says("fake resume");
    t.sees("gamma");
    // The agent has the focus.
    assert_eq!(focus(&t), "1");

    t.keys(&["A"]);
    t.wait("only the other one", |left, _| {
        let list = left.split("Archived threads").nth(1).unwrap_or_default();
        list.contains("long pagination") && !list.contains("login")
    });
    t.keys(&["Escape"]);
    t.misses("Archived threads");
}

#[test]
fn an_agent_brings_back_an_archived_thread() {
    let t = Tmux::start();
    t.thread("alpha");
    t.archive("alpha");
    t.thread("beta");
    // The name is also that of a thread that runs, which can't be meant.
    t.thread("alpha");
    t.tell("run ao thread restore alpha");
    t.agent_says("Restored \"alpha\"");
    t.sees("● alpha");
    // The one that did it is still shown.
    t.agent_says("did alpha");
}

#[test]
fn a_stopped_thread_is_resumed_from_a_shell() {
    let t = Tmux::start();
    t.thread("alpha");
    t.keys(&["x"]);
    t.sees("○ alpha");
    t.ao_says("thread restore alpha", "\"alpha\" is not archived");
    t.ao_says("thread resume alpha", "Resumed \"alpha\"");
    t.agent_says("fake resume");
    t.sees("● alpha");
}

#[test]
fn deleting_for_good_keeps_the_projects_files() {
    let t = Tmux::start();
    t.thread("write one");
    t.archive("write one");
    t.ao_says("thread delete 'write one'", "Deleted \"write one\"");
    assert_eq!(t.list("--all"), "No threads yet\n");
    assert!(Path::new(&t.path("repo/written.txt")).exists());
}

#[test]
fn only_archived_threads_can_be_deleted() {
    let t = Tmux::start();
    t.thread("alpha");
    t.ao_says("thread delete --force alpha", "\"alpha\" is not archived");
    t.sees("✓ alpha");
    t.tell("more");
    t.agent_says("did more");
}

// Threads without a project

#[test]
fn a_thread_without_a_project_from_start_to_delete() {
    let t = Tmux::shell();
    // Even when ao's own folder is in a repository, such as a home folder kept in git.
    let mut init = Command::new("git");
    init.args(["init", "-q", &t.path("home")]);
    assert!(init.status().unwrap().success());
    t.open();
    t.sees("No projects yet");
    t.keys(&["n"]);
    t.sees("New thread");
    t.sees("No project ");
    t.misses("Work in");
    t.type_text("write one");
    t.keys(&["Enter"]);
    t.agent_says("did write one");
    t.wait("its place", |left, _| {
        in_project(left, "✓ write one", "No project")
    });
    let scratch = t.path("home/scratch");
    let folders = || -> Vec<_> {
        let entries = std::fs::read_dir(&scratch).unwrap();
        entries.map(|e| e.unwrap().path()).collect()
    };
    let folder = folders().remove(0);
    let name = folder.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("write-one-"), "{name}");
    assert!(folder.join("written.txt").exists());
    t.keys(&["l"]);
    t.sees("not in a git repository");

    t.begin("alpha");
    t.agent_says("did alpha");
    t.sees("✓ alpha");
    assert_eq!(folders().len(), 2);
    // Archiving leaves the folder.
    t.archive("alpha");
    t.misses("✓ alpha");
    assert_eq!(folders().len(), 2);
    // Nothing is in this one.
    t.ao_says("thread delete alpha", "Deleted \"alpha\"");
    assert_eq!(folders(), std::slice::from_ref(&folder));

    t.archive("write one");
    t.sees("No projects yet");
    t.ao_says("thread delete 'write one'", "  written.txt");
    assert!(folder.join("written.txt").exists());
    t.ao_says("thread delete --force 'write one'", "Deleted \"write one\"");
    assert!(folders().is_empty());
    assert_eq!(t.list("--all"), "No threads yet\n");
}

/// Start a thread without a project, and give back its folder.
#[track_caller]
fn begin_without_project(t: &Tmux, prompt: &str) -> String {
    t.keys(&["N"]);
    t.sees("New thread");
    t.type_text(prompt);
    t.keys(&["Enter"]);
    t.agent_says(&format!("did {prompt}"));
    let entries = std::fs::read_dir(t.path("home/scratch")).unwrap();
    let mut folders = entries.map(|e| e.unwrap().path());
    let folder = folders.find(|f| f.to_str().unwrap().contains(&format!("/{prompt}-")));
    folder.unwrap().to_str().unwrap().into()
}

#[test]
fn claude_trusts_the_folder_of_a_thread_without_a_project() {
    let t = Tmux::start();
    std::fs::create_dir(t.path("claude")).unwrap();
    let state = t.path("claude/.claude.json");
    let before = r#"{
  "numStartups": 3,
  "projects": {
    "/elsewhere": {
      "hasTrustDialogAccepted": false
    }
  },
  "account": "me"
}"#;
    std::fs::write(&state, before).unwrap();
    // The user's own folders are for them to trust.
    t.begin_in_worktree("beta");
    t.agent_says("did beta");
    assert_eq!(std::fs::read_to_string(&state).unwrap(), before);

    let folder = begin_without_project(&t, "alpha");
    // Nothing else changes.
    let entry = format!(
        "    }},\n    \"{folder}\": {{\n      \"hasTrustDialogAccepted\": true\n    }}\n  }},"
    );
    let after = before.replace("    }\n  },", &entry);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), after);

    // No lock or half-written file stays behind.
    let files = std::fs::read_dir(t.path("claude")).unwrap();
    assert_eq!(files.count(), 1);
}

#[test]
fn claudes_settings_are_left_alone_when_they_cannot_be_changed() {
    let t = Tmux::start();
    std::fs::create_dir(t.path("claude")).unwrap();
    let state = t.path("claude/.claude.json");
    std::fs::write(&state, "{ half").unwrap();
    begin_without_project(&t, "alpha");
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "{ half");

    // Claude is writing, for longer than ao waits.
    std::fs::write(&state, "{}").unwrap();
    std::fs::create_dir(t.path("claude/.claude.json.lock")).unwrap();
    begin_without_project(&t, "beta");
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "{}");
    assert!(Path::new(&t.path("claude/.claude.json.lock")).exists());
}

#[test]
fn projects_without_threads_come_last() {
    let t = Tmux::start();
    t.misses("No project");
    t.keys(&["N"]);
    t.sees("No project ");
    t.type_text("alpha");
    t.keys(&["Enter"]);
    t.agent_says("did alpha");
    t.wait("order", |left, _| {
        in_order(left, &["✓ alpha", "Projects without open threads", " repo"])
    });
    // The empty project can still be selected, and a new thread goes there.
    t.keys(&["G"]);
    t.thread("beta");
    t.wait("project", |left, _| {
        in_project(left, "✓ beta", "repo") && !left.contains("Projects without")
    });
    // In the form, the choice wraps around to it.
    t.keys(&["n"]);
    t.sees("Work in");
    t.keys(&["Tab", "Right"]);
    t.misses("Work in");
    t.keys(&["Escape"]);
}

#[test]
fn adding_a_project_searches_for_repositories() {
    let t = Tmux::shell();
    let config = std::fs::read_to_string(t.path("home/config.toml")).unwrap();
    t.configure(&format!("{config}project_search_depth = 2\n"));
    for repo in [
        "code/apps/one",
        "code/two",
        "code/deep/er/three",
        "code/.hidden/four",
    ] {
        std::fs::create_dir_all(t.path(repo)).unwrap();
        let mut init = Command::new("git");
        init.args(["init", "-q"]).current_dir(t.path(repo));
        assert!(init.status().unwrap().success());
    }
    // Not a repository, so only found when typed in.
    std::fs::create_dir(t.path("code/notes")).unwrap();
    t.open();
    t.keys(&["a"]);
    t.sees("Add a project");
    // The folder ao runs in comes first.
    t.wait("repositories", |left, _| {
        in_order(left, &["/repo", "code/apps/one", "code/two"])
    });
    t.misses("three");
    t.misses("four");
    t.type_text("two");
    t.misses("apps/one");
    t.keys(&["Enter"]);
    t.sees(" two");
    // What is listed already is left out.
    t.keys(&["a"]);
    t.sees("code/apps/one");
    t.misses("code/two");
    t.type_text(&t.path("code/notes"));
    t.keys(&["Enter"]);
    t.sees(" notes");
}

#[test]
fn an_archived_project_comes_back_when_added_again() {
    let t = Tmux::start();
    t.keys(&["d"]);
    t.sees("Archive the project \"repo\"?");
    t.keys(&["Escape"]);
    t.misses("esc go back");
    t.sees(" repo");
    t.keys(&["d"]);
    t.sees("Archive the project \"repo\"?");
    t.keys(&["Enter"]);
    t.sees("No projects yet");
    t.keys(&["a"]);
    t.sees("Add a project");
    t.keys(&["Enter"]);
    t.sees(" repo");
    // A new thread brings it back too.
    t.keys(&["d", "Enter"]);
    t.sees("No projects yet");
    t.ao_says("new --project repo gamma", "gamma");
    t.wait("project back", |left, _| left.contains(" repo"));
}

// The mouse

#[test]
fn a_click_selects_a_thread_or_a_project() {
    let t = Tmux::start();
    let mouse = || t.run(&["display", "-p", "-t", "main:0.0", "#{mouse_any_flag}"]);
    assert_eq!(mouse(), "1");
    t.thread("alpha");
    t.thread("beta");
    t.click("✓ alpha");
    t.agent_says("did alpha");
    t.click("✓ beta");
    t.agent_says("did beta");

    t.keys(&["E"]);
    t.sees("name: beta");
    // The mouse can't change what is being renamed.
    t.click("✓ alpha");
    t.type_text("2");
    t.keys(&["Enter"]);
    t.sees("✓ beta2");
    t.agent_says("did beta");

    // A heading does nothing, and the project below it can be selected.
    std::fs::create_dir(t.path("empty")).unwrap();
    t.keys(&["a"]);
    t.sees("Add a project");
    t.keys(&["C-u"]);
    t.type_text(&t.path("empty"));
    t.keys(&["Enter"]);
    t.sees("Projects without");
    t.click("✓ alpha");
    t.agent_says("did alpha");
    t.click("Projects without");
    t.click(" empty");
    t.wait("no agent", |_, right| !right.contains("did alpha"));

    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    assert_eq!(mouse(), "0");
}

#[test]
fn the_wheel_scrolls_the_list() {
    let t = Tmux::start();
    for prompt in ["alpha", "beta", "gamma", "delta"] {
        t.thread(prompt);
    }
    t.run(&["resize-window", "-t", "main:0", "-x", "120", "-y", "8"]);
    t.misses("✓ alpha");
    t.sees("✓ delta");
    // Further than the list goes.
    for _ in 0..5 {
        t.mouse(65, "? keys");
    }
    t.wait("the end", |left, _| {
        left.contains("✓ alpha") && !left.contains("✓ delta")
    });
    // The selection stays.
    t.agent_says("did delta");
    t.mouse(64, "? keys");
    t.sees("✓ beta");
    t.click("✓ beta");
    t.agent_says("did beta");

    // A key brings the selected thread back on screen.
    t.keys(&["g"]);
    t.sees("✓ delta");
    for _ in 0..5 {
        t.mouse(65, "? keys");
    }
    t.misses("✓ delta");
    t.keys(&["k"]);
    t.sees("✓ delta");
}

// Threads started with `ao thread create`

#[test]
fn an_agent_starts_a_thread_in_the_background() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.type_text("alpha");
    t.keys(&["Tab", "Tab", "Right"]);
    t.sees("auto: asks about risky actions");
    t.keys(&["Enter"]);
    t.sees("✓ alpha");
    t.tell("run ao thread create 'write beta'");
    t.agent_says("Started \"write beta\"");
    t.sees("✓ write beta");
    // The one that started it is still shown.
    t.agent_says("did alpha");
    assert!(Path::new(&t.path("repo/written.txt")).exists());
    t.keys(&["g"]);
    t.agent_says("did write beta");
    // It asks as much as the one that started it.
    t.agent_says("mode auto");
}

#[test]
fn an_agent_starts_a_thread_in_a_worktree() {
    let t = Tmux::start();
    t.thread("alpha");
    t.tell("run ao thread create --worktree --branch side --base main 'write beta'");
    t.agent_says("on the new branch side, from main");
    t.sees("✓ write beta");
    assert!(Path::new(&t.path("repo__worktrees/side/setup.txt")).exists());
    assert!(Path::new(&t.path("repo__worktrees/side/written.txt")).exists());
    t.tell("run ao thread create --worktree --branch side gamma");
    t.agent_says("branch side already exists");
    t.misses("gamma");
}

#[test]
fn an_agent_starts_a_thread_with_chrome() {
    let t = Tmux::start();
    t.thread("alpha");
    t.tell("run ao thread create --chrome beta");
    t.sees("✓ beta");
    t.keys(&["g"]);
    t.agent_says("did beta");
    t.agent_says("chrome on");
}

#[test]
fn an_agent_starts_a_thread_in_another_project() {
    let t = Tmux::start();
    t.keys(&["N"]);
    t.sees("No project ");
    t.type_text("alpha");
    t.keys(&["Enter"]);
    t.sees("✓ alpha");
    // Its own project, unless it names another.
    t.tell("run ao thread create beta");
    t.wait("beta", |left, _| in_project(left, "✓ beta", "No project"));
    t.tell("run ao thread create --project repo gamma");
    t.wait("gamma", |left, _| in_project(left, "✓ gamma", "repo"));
    t.tell("run ao thread create --project nope delta");
    t.agent_says("there is no project nope, only: No project, repo");
    t.misses("delta");
}

#[test]
fn a_shell_starts_a_thread_in_the_folders_project() {
    let t = Tmux::start();
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.keys(&["mkdir sub; cd sub; clear", "Enter"]);
    t.keys(&[AO, " thread create 'write alpha'", "Enter"]);
    t.sees("Started \"write alpha\"");
    t.keys(&["cd /; clear", "Enter"]);
    t.keys(&[AO, " thread create beta", "Enter"]);
    t.sees("this folder is in no project");
    // The sidebar finds it running.
    t.open();
    t.sees("✓ write alpha");
    t.agent_says("fake startup");
}

// Threads that start later

#[test]
fn a_shell_schedules_a_thread() {
    let t = Tmux::start();
    t.thread("alpha");
    t.ao_says(
        "thread create --at 5s 'write beta'",
        "Scheduled \"write beta\" for ",
    );
    t.wait("beta below alpha", |left, _| {
        in_order(left, &["alpha", "Scheduled", "◇ write beta"])
    });
    let list = t.list("");
    let line = list.lines().find(|l| l.contains("write beta")).unwrap();
    assert!(
        line.contains("scheduled") && line.contains("(starts "),
        "{list}"
    );
    assert!(!Path::new(&t.path("repo/written.txt")).exists());
    t.sees("✓ write beta");
    // The selected one is still shown.
    t.agent_says("did alpha");
    assert!(Path::new(&t.path("repo/written.txt")).exists());
    assert!(!t.list("").contains("(starts "));
}

#[test]
fn a_thread_is_scheduled_in_the_sidebar_and_started_early() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.type_text("alpha");
    t.keys(&["BTab", "BTab"]);
    t.type_text("someday");
    t.keys(&["Enter"]);
    t.sees("\"someday\" is not a time");
    t.keys(&["BSpace"; 7]);
    t.type_text("3h");
    t.keys(&["Enter"]);
    t.sees("◇ alpha");
    t.sees("in 2h");
    t.agent_says("Starts at ");

    // Opening ao starts the others, but not this one.
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.open();
    t.sees("◇ alpha");
    t.keys(&["s"]);
    t.sees("it is scheduled");
    t.keys(&["Enter"]);
    t.agent_says("did alpha");
    t.sees("✓ alpha");
}

#[test]
fn a_scheduled_thread_starts_late_when_ao_was_closed() {
    let t = Tmux::start();
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.ao_says("thread create --at 1s 'write alpha'", "ao is not open");
    std::thread::sleep(Duration::from_secs(2));
    assert!(!Path::new(&t.path("repo/written.txt")).exists());
    t.keys(&["clear", "Enter"]);
    t.open();
    t.sees("✓ write alpha");
}

#[test]
fn an_archived_thread_is_no_longer_scheduled() {
    let t = Tmux::start();
    t.ao("thread create --at 6s 'write alpha'");
    t.sees("◇ write alpha");
    t.keys(&["g"]);
    t.archive("write alpha");
    std::thread::sleep(Duration::from_secs(7));
    assert!(t.list("--all").contains("archived"));
    assert!(!Path::new(&t.path("repo/written.txt")).exists());
}

#[test]
fn a_scheduled_worktree_is_made_when_it_starts() {
    let t = Tmux::start();
    let create = "thread create --worktree --branch side";
    t.ao_says(&format!("{create} --at 5s 'write alpha'"), "Scheduled");
    assert!(!Path::new(&t.path("repo__worktrees/side")).exists());
    t.ao_says(
        &format!("{create} beta"),
        "branch side is for the scheduled thread",
    );
    t.sees("✓ write alpha");
    assert!(Path::new(&t.path("repo__worktrees/side/written.txt")).exists());
}

#[test]
fn times_are_understood_or_refused() {
    let t = Tmux::start();
    for at in [
        "0:00",
        "'tomorrow 9:00'",
        "2999-12-31T09:00",
        "'2999-12-31 09:00'",
        "'in 2h 30m'",
    ] {
        t.ao_says(&format!("thread create --at {at} alpha"), "Scheduled");
    }
    for at in [
        "2999-12-31T09:00:00",
        "2999-12-31T09:00:00.5",
        "2999-12-31T09:00Z",
        "2999-12-31T09:00:00Z",
        "2999-12-31T09:00:00+01:00",
        "PT2H",
    ] {
        t.ao_says(&format!("thread create --at {at} alpha"), "Scheduled");
    }
    // The same moment, whatever the offset and the time zone here.
    let said = |at: &str| t.ao(&format!("thread create --at {at} alpha"));
    let utc = said("2999-12-31T09:00:00Z");
    assert_eq!(utc, said("2999-12-31T14:00:00+05:00"));
    assert_ne!(utc, said("2999-12-31T09:00:00+05:00"));
    for at in ["'2020-01-01 09:00'", "2020-01-01T09:00:00Z"] {
        t.ao_says(&format!("thread create --at {at} beta"), "is in the past");
    }
    for at in ["25:00", "2999-12-31", "'someday 9:00'"] {
        t.ao_says(&format!("thread create --at {at} beta"), "is not a time");
    }
    assert!(!t.list("").contains("beta"));
}

// Archiving with `ao thread archive`

#[test]
fn a_shell_archives_a_thread_by_name() {
    let t = Tmux::start();
    t.thread("alpha");
    t.thread("beta");
    // Its agent and terminal are on screen, and go.
    open_terminal(&t);
    t.run(&["new-window", "-d", "-t", "main:", "-n", "shell"]);
    let home = format!("AO_HOME={}", t.path("home"));
    let ao = |args: &str| {
        let line = format!("clear; {home} {AO} thread archive {args}");
        t.run(&["send-keys", "-t", "main:shell", &line, "Enter"]);
    };
    let says = |text: &str| {
        t.wait(text, |_, _| {
            t.run(&["capture-pane", "-p", "-J", "-t", "main:shell"])
                .contains(text)
        });
    };
    ao("Beta");
    says("Archived \"beta\"");
    t.misses("✓ beta");
    t.agent_says("did alpha");
    assert_eq!(t.panes(), 2);

    ao("beta");
    says("\"beta\" is archived already");
    ao("gamma");
    says("there is no thread gamma");
    ao("");
    says("this runs in no thread");

    // The conversation goes on where it was.
    t.ao_says("thread resume beta", "Resumed \"beta\"");
    t.sees("● beta");
    t.keys(&["g"]);
    t.agent_says("fake resume");
}

#[test]
fn threads_with_the_same_name_are_archived_by_id() {
    let t = Tmux::start();
    t.thread("alpha");
    t.begin("alpha");
    t.wait("both", |left, _| left.matches("✓ alpha").count() == 2);
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.keys(&[&format!("clear; {AO} thread archive alpha"), "Enter"]);
    t.sees("several threads are called alpha");
    t.sees("/repo");
    let screen = t.run(&["capture-pane", "-p", "-t", "main:0.0"]);
    let line = screen.lines().find(|l| l.contains("  alpha  ")).unwrap();
    let id = line.split_whitespace().next().unwrap();
    t.keys(&[&format!("clear; {AO} thread archive {id}"), "Enter"]);
    t.sees("Archived \"alpha\"");
    t.open();
    t.wait("one", |left, _| left.matches("✓ alpha").count() == 1);
}

#[test]
fn an_agent_archives_its_own_worktree_thread() {
    let t = Tmux::start();
    t.begin_in_worktree("write one");
    t.agent_says("did write one");
    t.sees("✓ write one");
    let worktree = t.path("repo__worktrees/write-one");
    t.tell("run ao thread archive");
    t.misses("✓ write one");
    t.worktree_goes("write-one");
    nothing_else_runs(&t);

    t.ao_says("thread resume 'write one'", "Resumed \"write one\"");
    t.agent_says("fake resume");
    let written = Path::new(&worktree).join("written.txt");
    assert_eq!(std::fs::read_to_string(written).unwrap(), "write one\n");
}

#[test]
fn a_thread_goes_on_when_its_worktree_cannot_be_saved() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    t.sees("✓ alpha");
    let nested = t.path("repo__worktrees/alpha/nested");
    t.git(&["init", "-q", &nested]);
    t.git(&["-C", &nested, "commit", "-qm", "inner", "--allow-empty"]);
    t.tell("run ao thread archive");
    t.agent_says("can't save the git repository");
    t.sees("✓ alpha");
    t.tell("beta");
    t.agent_says("did beta");
}

#[test]
fn archiving_from_a_shell_needs_tmux() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(AO)
        .args(["thread", "archive", "alpha"])
        .env("AO_HOME", dir.path())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("start it inside a tmux session"));
}

// Listing with `ao thread list`

impl Tmux {
    fn list(&self, args: &str) -> String {
        self.ao(&format!("thread list {args}"))
    }
}

/// The words on the list's line for this thread, the ID first.
#[track_caller]
fn listed(list: &str, thread: &str) -> Vec<String> {
    let line = list.lines().find(|l| l.ends_with(&format!("  {thread}")));
    let line = line.unwrap_or_else(|| panic!("no {thread} in\n{list}"));
    line.split_whitespace().map(String::from).collect()
}

#[test]
fn threads_are_listed_with_their_ids() {
    let t = Tmux::start();
    assert_eq!(t.list(""), "No threads yet\n");
    t.thread("alpha");
    t.thread("beta");
    let list = t.list("");
    assert!(in_order(&list, &["ID", "beta", "alpha"]), "{list}");
    assert_eq!(listed(&list, "alpha")[1..], ["done", "repo", "alpha"]);

    // The ID is what the other commands take.
    let id = &listed(&list, "alpha")[0];
    t.tell(&format!("run ao thread archive {id}"));
    t.agent_says("Archived \"alpha\"");
    assert!(!t.list("").contains("alpha"));
    let list = t.list("--all");
    assert_eq!(listed(&list, "alpha")[..3], [id, "archived", "repo"]);
    assert_eq!(listed(&list, "beta")[1], "done");
    t.sees("✓ beta");
    t.archive("beta");
    assert!(t.list("").starts_with("No open threads"));
}

#[test]
fn an_agent_that_is_gone_is_listed_as_stopped() {
    let t = Tmux::start();
    t.begin("wait");
    t.sees("wait");
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.wait("work", |_, _| listed(&t.list(""), "wait")[1] == "working");
    t.run(&["kill-session", "-t", "ao-agents"]);
    assert_eq!(listed(&t.list(""), "wait")[1], "stopped");
}

#[test]
fn an_agent_is_told_its_threads_id() {
    let t = Tmux::start();
    t.thread("alpha");
    t.thread("beta");
    t.tell("run printenv about > about.txt");
    t.agent_says("did run printenv");
    let about = std::fs::read_to_string(t.path("repo/about.txt")).unwrap();
    let list = t.list("");
    assert!(about.contains(&listed(&list, "beta")[0]), "{about}");
    assert!(!about.contains(&listed(&list, "alpha")[0]), "{about}");
}

// Importing

const PROMPT: &str = r#"{"type":"user","cwd":"CWD","entrypoint":"cli","origin":{"kind":"human"},"timestamp":"2026-12-01T10:00:00.000Z","message":{"role":"user","content":"mend the fence"}}"#;
const ANSWER: &str = r#"{"type":"assistant","cwd":"CWD","timestamp":"2026-12-01T10:01:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"The fence is mended"}]}}"#;
const TITLE: &str = r#"{"type":"ai-title","aiTitle":"Fence repairs"}"#;

#[test]
fn an_imported_session_can_be_searched_and_resumed() {
    let t = Tmux::start();
    let id = "11111111-1111-4111-8111-111111111111";
    let lines = [
        r#"{"type":"permission-mode","permissionMode":"plan"}"#,
        r#"{"type":"user","cwd":"CWD","isMeta":true,"message":{"role":"user","content":"not a prompt"}}"#,
        PROMPT,
        r#"{"type":"user","cwd":"CWD","toolUseResult":{},"message":{"role":"user","content":[{"type":"tool_result","content":"a tool's output"}]}}"#,
        ANSWER,
        r#"{"type":"user","cwd":"CWD","origin":{"kind":"human"},"message":{"role":"user","content":"<command-message>paint</command-message>\n<command-name>/paint</command-name>\n<command-args>it green</command-args>"}}"#,
        r#"{"type":"assistant","cwd":"CWD","message":{"role":"assistant","content":[{"type":"text","text":"It is green now"}]}}"#,
        TITLE,
        r#"{"type":"assistant","cwd":"CW"#,
    ];
    t.session("repo", id, &lines);

    t.keys(&["i"]);
    t.sees("Fence repairs");
    t.keys(&["Enter"]);
    t.sees("○ Fence repairs");
    t.wait("last turn", |_, right| {
        in_order(
            right,
            &["enter to resume", "/paint it green", "It is green now"],
        )
    });
    t.keys(&["/"]);
    t.type_text("mend the");
    t.sees("○ Fence repairs");
    t.type_text("not a prompt");
    t.misses("Fence repairs");
    t.keys(&["Escape"]);

    // It is a thread now.
    t.keys(&["i"]);
    t.sees("No sessions to import");
    t.keys(&["Escape"]);
    t.misses("No sessions to import");

    t.keys(&["Enter"]);
    t.agent_says("fake resume");
    t.agent_says(&format!("session {id}"));
    t.agent_says("mode plan");
    t.tell("more");
    t.agent_says("did more");
    t.sees("✓ Fence repairs");
}

#[test]
fn only_the_projects_resumable_sessions_are_listed() {
    let t = Tmux::start();
    let id = |n: u8| format!("{n}1111111-1111-4111-8111-111111111111");
    let titled = |title: &str| TITLE.replace("Fence repairs", title);
    let tree = t.path("elsewhere");
    t.git(&["worktree", "add", "-q", "-b", "side", &tree]);
    std::fs::create_dir(t.path("repo/sub")).unwrap();
    std::fs::create_dir(t.path("repo-two")).unwrap();
    let script = PROMPT.replace("\"cli\"", "\"sdk-cli\"");
    t.session("repo", &id(1), &[PROMPT, ANSWER]);
    t.session("repo/sub", &id(2), &[PROMPT, &titled("Below")]);
    t.session("elsewhere", &id(3), &[PROMPT, &titled("Worktree")]);
    t.session("repo-two", &id(4), &[PROMPT, &titled("Neighbour")]);
    t.session("repo/gone", &id(5), &[PROMPT, &titled("Gone")]);
    t.session("repo", &id(6), &[&script, &titled("Script")]);
    t.session("repo", &id(7), &[&titled("Empty")]);

    t.keys(&["i"]);
    // Without a title, the first prompt is used.
    t.wait("three sessions", |left, _| {
        ["mend the fence", "Below", "Worktree"]
            .iter()
            .all(|s| left.contains(s))
            && !["Neighbour", "Gone", "Script", "Empty"]
                .iter()
                .any(|s| left.contains(s))
    });
    t.type_text("workt");
    t.misses("Below");
    t.keys(&["Enter"]);
    t.sees("○ Worktree");
    t.wait("its folder", |_, right| right.contains("elsewhere"));

    // The worktree isn't ao's to delete.
    t.archive("Worktree");
    t.ao_says("thread delete Worktree", "Deleted \"Worktree\"");
    assert!(Path::new(&tree).exists());
}

// The editor

/// Start ao in a shell with this $EDITOR, in a terminal: popups need one to open in.
fn start_with_editor(t: &Tmux, editor: &str) {
    let attach = format!("env -u TMUX tmux -S {} attach -t main", t.path("tmux"));
    let size = ["-x", "120", "-y", "40"];
    t.run(
        &[
            &["new-session", "-d", "-s", "terminal"],
            &size[..],
            &[&attach],
        ]
        .concat(),
    );
    t.wait("terminal", |_, _| {
        t.run(&["list-clients", "-F", "#{session_name}"]) == "main"
    });
    t.keys(&[&format!("export EDITOR='{editor}'; clear"), "Enter"]);
    t.open();
    t.keys(&["a"]);
    t.sees("Add a project");
    t.keys(&["Enter"]);
    t.sees(" repo");
}

#[test]
fn the_editor_opens_the_project_or_the_threads_worktree() {
    let t = Tmux::shell();
    // Writes down where it was started, and its arguments.
    let (script, log) = (t.path("editor"), t.path("opened"));
    std::fs::write(&script, format!("echo \"$PWD $*\" >> '{log}'\n")).unwrap();
    start_with_editor(&t, &format!("sh {script} --wait"));
    let opened = || std::fs::read_to_string(&log).unwrap_or_default();

    t.keys(&["e"]);
    let project = format!("{} --wait\n", t.path("repo"));
    t.wait("editor in the project", |_, _| opened() == project);

    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    t.keys(&["e"]);
    t.wait("editor in the worktree", |_, _| {
        let all = opened();
        let last = all.strip_prefix(&project).unwrap_or_default();
        last.starts_with(&t.path("repo__worktrees/")) && last.ends_with(" --wait\n")
    });
}

#[test]
fn an_editor_that_fails_shows_why() {
    let t = Tmux::shell();
    start_with_editor(&t, "no-such-editor");
    t.keys(&["e"]);
    t.wait("error", |_, _| {
        let screen = t.run(&["capture-pane", "-p", "-t", "terminal:"]);
        screen.contains("no-such-editor") && screen.contains("Press enter to close.")
    });
}

#[test]
fn the_config_opens_in_the_editor_and_counts_at_once() {
    let t = Tmux::shell();
    // Writes down what it opened, and changes the mode in it.
    let (script, log) = (t.path("editor"), t.path("opened"));
    let edit = format!("echo \"$PWD $*\" > '{log}'\necho 'mode = \"auto\"' >> \"$1\"\n");
    std::fs::write(&script, edit).unwrap();
    start_with_editor(&t, &format!("sh {script}"));
    t.keys(&["c"]);
    t.sees("Config reloaded");
    let (home, file) = (t.path("home"), t.path("home/config.toml"));
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!("{home} {file}\n")
    );
    t.keys(&["n"]);
    t.sees("auto: asks about risky actions");
}

#[test]
fn a_broken_config_keeps_the_last_good_one() {
    let t = Tmux::start();
    t.configure("mode = 3\n");
    t.sees("config.toml: wanted string");
    t.keys(&["n"]);
    t.sees("bypass: never asks");
}

#[test]
fn without_an_editor_it_says_so() {
    let t = Tmux::shell();
    start_with_editor(&t, "");
    t.keys(&["e"]);
    t.sees("$EDITOR is not set");
}

// Terminals

/// Press t, and wait for a new terminal that has the focus.
#[track_caller]
fn open_terminal(t: &Tmux) {
    t.run(&["set", "-g", "default-shell", "/bin/sh"]);
    t.keys(&["t"]);
    t.wait("terminal", |_, _| t.panes() == 3 && focus(t) == "2");
}

fn focus(t: &Tmux) -> String {
    t.run(&["display", "-p", "-t", "main:0", "#{pane_index}"])
}

/// Type a line into the terminal below the agent.
fn type_in_terminal(t: &Tmux, text: &str) {
    t.run(&["send-keys", "-t", "main:0.2", text, "Enter"]);
}

#[track_caller]
fn terminal_says(t: &Tmux, text: &str) {
    t.wait(&format!("{text} in the terminal"), |_, _| {
        let screen = t.run(&["capture-pane", "-p", "-J", "-t", "main:0.2"]);
        screen.lines().any(|l| l.trim_end() == text)
    });
}

/// Wait until only the sidebar and the empty pane beside it are left, in all sessions.
#[track_caller]
fn nothing_else_runs(t: &Tmux) {
    t.wait("end of the terminal", |_, _| {
        t.run(&["list-panes", "-a"]).lines().count() == 2
    });
}

#[test]
fn a_terminal_stays_with_its_thread() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    open_terminal(&t);
    type_in_terminal(&t, "mine=alpha; echo \"in $PWD\"");
    terminal_says(&t, &format!("in {}", t.path("repo__worktrees/alpha")));

    // Another thread has none until it is asked for, and then its own.
    t.thread("beta");
    t.wait("no terminal", |_, _| t.panes() == 2);
    open_terminal(&t);
    type_in_terminal(&t, "echo \"beta has [$mine]\"");
    terminal_says(&t, "beta has []");
    t.keys(&["G"]);
    t.agent_says("did alpha");
    type_in_terminal(&t, "echo \"alpha has [$mine]\"");
    terminal_says(&t, "alpha has [alpha]");

    // t goes to the one there is.
    t.run(&["select-pane", "-t", "main:0.0"]);
    t.keys(&["t"]);
    t.wait("focus", |_, _| focus(&t) == "2");
    assert_eq!(t.panes(), 3);

    // It outlasts the agent and the sidebar.
    t.keys(&["x"]);
    t.sees("○ alpha");
    terminal_says(&t, "alpha has [alpha]");
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.open();
    terminal_says(&t, "alpha has [alpha]");
    t.agent_says("Press enter to resume");
}

/// Whether the thread is marked as having a terminal.
fn is_marked(screen: &str, thread: &str) -> bool {
    let mut lines = screen.lines().skip_while(|l| !l.contains(thread));
    lines.nth(1).is_some_and(|l| l.trim_end().ends_with(" >_"))
}

#[test]
fn the_list_marks_threads_with_a_terminal() {
    let t = Tmux::start();
    t.thread("alpha");
    open_terminal(&t);
    t.wait("mark", |left, _| is_marked(left, "alpha"));
    // On a cyan background, also in the selected thread.
    let colors = t.run(&["capture-pane", "-p", "-e", "-t", "main:0.0"]);
    assert!(colors.contains("48;5;6m >_ "), "{colors:?}");
    // Also while another thread is shown, and after a restart.
    t.thread("beta");
    let only_alpha = |left: &str, _: &str| is_marked(left, "alpha") && !is_marked(left, "beta");
    t.wait("mark on alpha only", only_alpha);
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.open();
    t.wait("mark on alpha only", only_alpha);

    t.keys(&["G"]);
    t.wait("terminal", |_, _| t.panes() == 3);
    type_in_terminal(&t, "exit");
    t.misses(">_");
}

#[test]
fn a_long_branch_name_leaves_room_for_the_mark() {
    let t = Tmux::start();
    t.begin_in_worktree("extraordinarily longwinded branchname");
    t.agent_says("did extraordinarily");
    open_terminal(&t);
    t.wait("mark", |left, _| {
        is_marked(left, "✓ extraordinarily") && left.contains("…  >_")
    });
}

#[test]
fn leaving_the_shell_closes_the_terminal() {
    let t = Tmux::start();
    t.thread("alpha");
    open_terminal(&t);
    type_in_terminal(&t, "exit");
    t.wait("end of the terminal", |_, _| t.panes() == 2);
    // At once, before ao has looked again.
    open_terminal(&t);
    type_in_terminal(&t, "exit");
    t.wait("end of the terminal", |_, _| t.panes() == 2);
    t.thread("beta");
    t.keys(&["G"]);
    t.agent_says("did alpha");
    t.misses("tmux:");
}

#[test]
fn closing_the_agents_pane_keeps_the_terminal() {
    let t = Tmux::start();
    t.thread("alpha");
    open_terminal(&t);
    type_in_terminal(&t, "echo still $((40 + 2))");
    terminal_says(&t, "still 42");
    t.run(&["kill-pane", "-t", "main:0.1"]);
    t.sees("○ alpha");
    t.agent_says("Press enter to resume");
    terminal_says(&t, "still 42");
    assert_eq!(t.panes(), 3);
}

#[test]
fn settling_or_archiving_a_thread_closes_its_terminal() {
    let t = Tmux::start();
    t.thread("alpha");
    open_terminal(&t);
    t.keys(&["s"]);
    t.sees("1 settled");
    nothing_else_runs(&t);

    t.thread("beta");
    open_terminal(&t);
    t.archive("beta");
    nothing_else_runs(&t);
}

// Pull requests

/// Start ao in a shell where opening a page runs this script instead of the browser, and where
/// GitHub answers what `github_says` gives it.
fn start_with_browser(script: &str) -> Tmux {
    let t = Tmux::shell();
    std::fs::create_dir(t.path("bin")).unwrap();
    github_says(&t, r#"{"data":{}}"#);
    let gh = "cat \"$(dirname \"$0\")/answer\"; echo 'not logged in' >&2; exit 1";
    for (name, script) in [("open", script), ("xdg-open", script), ("gh", gh)] {
        use std::os::unix::fs::PermissionsExt;
        let file = t.path(&format!("bin/{name}"));
        std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let path = format!("export PATH='{}':\"$PATH\"; clear", t.path("bin"));
    t.keys(&[&path, "Enter"]);
    t.open();
    t.keys(&["a"]);
    t.sees("Add a project");
    t.keys(&["Enter"]);
    t.sees(" repo");
    t
}

/// The ID of the session that the agent beside the sidebar has.
fn session_id(t: &Tmux) -> String {
    let screen = t.run(&["capture-pane", "-p", "-t", "main:0.1"]);
    let id = screen.lines().find_map(|l| l.strip_prefix("session "));
    id.expect("the agent shows its session").trim().into()
}

/// What Claude records when it works on a pull request.
fn pr_link(number: u32) -> String {
    format!(
        r#"{{"type":"pr-link","sessionId":"s","prNumber":{number},"prUrl":"https://github.com/o/r/pull/{number}","prRepository":"o/r"}}"#
    )
}

fn github_says(t: &Tmux, answer: &str) {
    std::fs::write(t.path("bin/answer"), answer).unwrap();
}

/// The color of this text in the sidebar, as a terminal's number for it.
fn color(t: &Tmux, text: &str) -> Option<u8> {
    let screen = t.run(&["capture-pane", "-p", "-e", "-t", "main:0.0"]);
    let before = screen.split_once(text)?.0;
    let code = before.rsplit_once("38;5;")?.1;
    let end = code.find(|c: char| !c.is_ascii_digit())?;
    code[..end].parse().ok()
}

/// The line below the thread's name.
fn place(screen: &str, thread: &str) -> String {
    let mut lines = screen.lines().skip_while(|l| !l.contains(thread));
    lines.nth(1).unwrap_or_default().trim().into()
}

#[test]
fn a_threads_pull_request_is_listed_and_opened() {
    let t = start_with_browser("echo \"$1\" >> \"$(dirname \"$0\")/opened\"");
    let opened = || std::fs::read_to_string(t.path("bin/opened")).unwrap_or_default();
    t.thread("alpha");
    let alpha = session_id(&t);
    t.thread("beta");
    t.keys(&["p"]);
    t.sees("the thread has no pull request");

    // Only the thread it belongs to has it, though both work in the same folder.
    let said =
        r#"{"type":"user","message":{"content":"a \"pr-link\" to #7"},"prUrl":"https://x/7"}"#;
    let (first, second) = (pr_link(12), pr_link(34));
    t.session("repo", &alpha, &[&first, said, ""]);
    t.wait("pull request", |left, _| {
        place(left, "alpha").ends_with("#12") && place(left, "beta") == "repo"
    });
    t.keys(&["G"]);
    t.agent_says("did alpha");
    t.keys(&["p"]);
    t.wait("page", |_, _| {
        opened() == "https://github.com/o/r/pull/12\n"
    });

    // The last one counts, once its line is complete.
    let (start, end) = second.split_at(40);
    t.session("repo", &alpha, &[&first, said, start]);
    std::thread::sleep(Duration::from_millis(1500));
    t.sees("#12");
    t.session(
        "repo",
        &alpha,
        &[&first, said, &format!("{start}{end}"), ""],
    );
    t.sees("#34");

    // It stays next to the terminal's mark, and after a restart without the session's file.
    open_terminal(&t);
    t.wait("both", |left, _| place(left, "alpha").ends_with("#34  >_"));
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    std::fs::remove_dir_all(t.path("claude")).unwrap();
    t.open();
    t.sees("#34");
}

#[test]
fn a_browser_that_fails_shows_why() {
    let t = start_with_browser("echo 'no browser here' >&2; exit 1");
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.sees("#12");
    t.keys(&["p"]);
    t.sees("open: no browser here");
}

#[test]
fn a_pull_requests_color_says_how_it_stands() {
    let t = start_with_browser("");
    t.thread("alpha");
    let session = session_id(&t);
    let mut links = String::new();
    let (gray, red, green, yellow, blue, magenta, white) = (8, 1, 2, 3, 4, 5, 15);
    let cases = [
        // State, draft, mergeable, merge state, checks
        ("OPEN", false, "MERGEABLE", "CLEAN", "SUCCESS", green),
        ("OPEN", false, "MERGEABLE", "BLOCKED", "PENDING", yellow),
        ("OPEN", false, "MERGEABLE", "BLOCKED", "FAILURE", red),
        ("OPEN", false, "CONFLICTING", "DIRTY", "SUCCESS", red),
        ("OPEN", false, "MERGEABLE", "BLOCKED", "SUCCESS", blue),
        ("OPEN", true, "MERGEABLE", "BLOCKED", "FAILURE", white),
        ("OPEN", false, "UNKNOWN", "UNKNOWN", "SUCCESS", gray),
        ("CLOSED", false, "MERGEABLE", "BLOCKED", "SUCCESS", gray),
        ("MERGED", false, "UNKNOWN", "UNKNOWN", "SUCCESS", magenta),
    ];
    for (i, (state, draft, mergeable, merge, checks, expected)) in cases.into_iter().enumerate() {
        // A new pull request is asked about right away.
        let number = 101 + i as u32;
        github_says(
            &t,
            &format!(
                r#"{{"data":{{"p0":{{"state":"{state}","isDraft":{draft},"mergeable":"{mergeable}","mergeStateStatus":"{merge}","commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{{"state":"{checks}"}}}}}}]}}}}}}}}"#
            ),
        );
        links += &format!("{}\n", pr_link(number));
        t.session("repo", &session, &[&links]);
        let label = format!("#{number}");
        t.wait(&format!("{expected} for {label}"), |_, _| {
            color(&t, &label) == Some(expected)
        });
    }
}

#[test]
fn without_github_the_pull_request_is_still_listed() {
    let t = start_with_browser("");
    github_says(&t, "");
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.sees("no pull request colors: gh: not");
    t.sees("#12");
    assert_eq!(color(&t, "#12"), Some(8));
}

/// What GitHub says about one pull request by the user, "me": its last commit, how that
/// commit's checks went, whether it conflicts, and its reviews by who wrote them.
fn pull_request(commit: &str, checks: &str, mergeable: &str, reviews: &[(&str, &str)]) -> String {
    let merge = if mergeable == "CONFLICTING" {
        "DIRTY"
    } else {
        "BLOCKED"
    };
    let reviews: Vec<String> = reviews
        .iter()
        .map(|(id, by)| format!(r#"{{"id":"{id}","author":{{"login":"{by}"}}}}"#))
        .collect();
    format!(
        r#"{{"data":{{"viewer":{{"login":"me"}},"p0":{{"state":"OPEN","isDraft":false,"mergeable":"{mergeable}","mergeStateStatus":"{merge}","author":{{"login":"me"}},"commits":{{"nodes":[{{"commit":{{"oid":"{commit}","statusCheckRollup":{{"state":"{checks}"}}}}}}]}},"reviews":{{"nodes":[{}]}}}}}}}}"#,
        reviews.join(",")
    )
}

/// Leave following up to the user, from the next time the sidebar opens.
fn manual_follow_up(t: &Tmux) {
    let file = t.path("home/config.toml");
    let config = std::fs::read_to_string(&file).unwrap();
    std::fs::write(file, config + "auto_follow_up = false\n").unwrap();
}

/// Quit and open the sidebar again, which asks GitHub right away.
fn reopen(t: &Tmux) {
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    t.open();
}

fn sidebar(t: &Tmux) -> String {
    t.run(&["capture-pane", "-p", "-t", "main:0.0"])
}

#[test]
fn a_pull_request_that_needs_work_brings_its_thread_back() {
    let t = start_with_browser("");
    manual_follow_up(&t);
    let red = 1;
    // What it needed when it was found is old news.
    github_says(&t, &pull_request("a0", "FAILURE", "MERGEABLE", &[]));
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("red", |_, _| color(&t, "#12") == Some(red));
    assert!(!sidebar(&t).contains("checks failed"));
    t.thread("beta");
    t.wait("beta on top", |left, _| in_order(left, &["beta", "alpha"]));
    t.keys(&["f"]);
    t.sees("nothing to follow up on");

    // A new commit fails and conflicts. The user's own review is no news.
    github_says(
        &t,
        &pull_request("a1", "FAILURE", "CONFLICTING", &[("r1", "me")]),
    );
    // Times are in seconds: alpha comes back after beta's turn ended.
    std::thread::sleep(Duration::from_millis(1100));
    reopen(&t);
    t.wait("alpha on top", |left, _| {
        in_order(left, &["alpha", "conflicts, checks failed", "beta"])
    });
    t.keys(&["Tab"]);
    t.sees("f follow up");
    t.keys(&["f"]);
    t.sees("Asked the agent to follow up");
    t.agent_says("did Pull request https://github.com/o/r/pull/12 has conflicts");
    t.misses("checks failed");

    // Once is enough.
    reopen(&t);
    t.wait("red", |_, _| color(&t, "#12") == Some(red));
    assert!(!sidebar(&t).contains("checks failed"));
}

#[test]
fn a_review_wakes_a_settled_thread_until_the_user_takes_over() {
    let t = start_with_browser("");
    manual_follow_up(&t);
    github_says(&t, &pull_request("a0", "SUCCESS", "MERGEABLE", &[]));
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("blue", |_, _| color(&t, "#12") == Some(4));
    t.keys(&["s"]);
    t.sees("1 settled");

    github_says(
        &t,
        &pull_request("a0", "SUCCESS", "MERGEABLE", &[("r1", "someone")]),
    );
    reopen(&t);
    t.wait("alpha back", |left, _| in_order(left, &["alpha", "review"]));
    t.keys(&["Tab", "Enter"]);
    t.tell("mine");
    t.agent_says("did mine");
    t.misses("review");
}

#[test]
fn the_agent_is_told_once_when_its_pull_request_is_approved() {
    let t = start_with_browser("");
    let blue = 4;
    let says = |decision: &str, latest: &[&str], setback: &str| {
        let list = |key: &str, values: &[&str]| {
            let nodes: Vec<String> = values
                .iter()
                .map(|v| format!(r#"{{"{key}":"{v}"}}"#))
                .collect();
            format!(r#"{{"nodes":[{}]}}"#, nodes.join(","))
        };
        let setbacks: &[&str] = if setback.is_empty() { &[] } else { &[setback] };
        let more = format!(
            r#""reviewDecision":{decision},"latestOpinionatedReviews":{},"setbacks":{},"reviews":"#,
            list("state", latest),
            list("id", setbacks),
        );
        let answer = pull_request("a0", "SUCCESS", "MERGEABLE", &[]);
        github_says(&t, &answer.replace(r#""reviews":"#, &more));
    };
    let agent = || t.run(&["capture-pane", "-p", "-t", "main:0.1"]);
    let told = "did Pull request https://github.com/o/r/pull/12 was approved.";

    says(r#""REVIEW_REQUIRED""#, &["APPROVED"], "");
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("blue", |_, _| color(&t, "#12") == Some(blue));
    t.thread("beta");
    reopen(&t);
    t.wait("blue", |_, _| color(&t, "#12") == Some(blue));
    t.click("alpha");
    t.agent_says("did alpha");
    assert!(!agent().contains(told));
    t.click("beta");
    t.agent_says("did beta");

    says(r#""APPROVED""#, &["APPROVED", "APPROVED"], "");
    // Times are in seconds: alpha comes back after beta's turn ended.
    std::thread::sleep(Duration::from_millis(1100));
    reopen(&t);
    t.wait("alpha back on top", |left, _| {
        in_order(left, &["alpha", "beta"])
    });
    t.click("alpha");
    t.agent_says(told);

    // From here on it is left to the user, which shows what counts as news.
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    manual_follow_up(&t);
    // One more approval is none.
    says(r#""APPROVED""#, &["APPROVED", "APPROVED", "APPROVED"], "");
    t.open();
    t.wait("blue", |_, _| color(&t, "#12") == Some(blue));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sidebar(&t).contains("approved"));

    // Nor is one next to a request for changes, where no reviews are required.
    says("null", &["APPROVED", "CHANGES_REQUESTED"], "r1");
    reopen(&t);
    t.wait("blue", |_, _| color(&t, "#12") == Some(blue));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sidebar(&t).contains("approved"));

    // Once that is out of the way, it is approved again.
    says("null", &["APPROVED", "APPROVED"], "r1");
    reopen(&t);
    t.sees("approved");
}

#[test]
fn the_agent_is_told_once_per_commit_when_all_checks_passed() {
    let t = start_with_browser("");
    let (yellow, blue) = (3, 4);
    let says = |commit: &str, checks: &str| {
        github_says(&t, &pull_request(commit, checks, "MERGEABLE", &[]));
    };
    says("a0", "PENDING");
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(yellow));
    t.thread("beta");
    reopen(&t);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(yellow));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sidebar(&t).contains("checks passed"));

    says("a0", "SUCCESS");
    // Times are in seconds: alpha comes back after beta's turn ended.
    std::thread::sleep(Duration::from_millis(1100));
    reopen(&t);
    t.wait("alpha back on top", |left, _| {
        in_order(left, &["alpha", "beta"])
    });
    t.click("alpha");
    t.agent_says("did All checks of pull request https://github.com/o/r/pull/12 passed.");

    // From here on it is left to the user, which shows what counts as news.
    t.keys(&["q"]);
    t.wait("sidebar gone", |_, _| t.panes() == 1);
    manual_follow_up(&t);
    // The same commit is none.
    t.open();
    t.wait("blue", |_, _| color(&t, "#12") == Some(blue));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sidebar(&t).contains("checks passed"));

    // The next one is.
    says("a1", "SUCCESS");
    reopen(&t);
    t.sees("checks passed");
}

/// A thread that is busy with this prompt, with another one selected and its pull request fine.
fn busy_with_pull_request(prompt: &str, sign: &str) -> Tmux {
    let t = start_with_browser("");
    github_says(&t, &pull_request("a0", "PENDING", "MERGEABLE", &[]));
    t.begin(prompt);
    t.sees(&format!("{sign} {prompt}"));
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(3));
    t.thread("beta");
    // Until now nothing was wrong.
    reopen(&t);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(3));
    std::thread::sleep(Duration::from_millis(500));
    github_says(&t, &pull_request("a1", "FAILURE", "MERGEABLE", &[]));
    reopen(&t);
    t.wait("red", |_, _| color(&t, "#12") == Some(1));
    t
}

const ASKED_TO_FIX: &str = "did The checks of pull request https://github.com/o/r/pull/12 failed";

#[test]
fn an_agent_waiting_for_background_work_is_told_without_a_restart() {
    let t = busy_with_pull_request("monitor alpha", "◷");
    t.misses("checks failed");
    t.click("monitor alpha");
    t.agent_says("The checks of pull request");
    t.write("tick", b"");
    t.write("go", b"");
    t.agent_says(ASKED_TO_FIX);
    // It heard the end of its work too, so it is still the same one.
    t.agent_says("heard Build ended");
    t.agent_says("fake startup");
}

#[test]
fn an_agent_waiting_for_an_answer_is_told_after_it() {
    let t = busy_with_pull_request("ask alpha", "!");
    std::thread::sleep(Duration::from_millis(1500));
    t.click("ask alpha");
    t.agent_says("allow?");
    let agent = t.run(&["capture-pane", "-p", "-t", "main:0.1"]);
    assert!(!agent.contains("The checks"), "{agent}");
    t.keys(&["f"]);
    t.sees("waits for your answer");
    t.tell("yes");
    t.agent_says("did ask alpha");
    // Not while the user is there.
    t.sees("checks failed");
    t.click("beta");
    t.misses("checks failed");
    t.click("ask alpha");
    t.agent_says(ASKED_TO_FIX);
}

#[test]
fn agents_follow_up_by_themselves_a_few_times_in_a_row() {
    let t = start_with_browser("");
    let red = 1;
    github_says(&t, &pull_request("a0", "PENDING", "MERGEABLE", &[]));
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(3));
    t.thread("beta");

    // Each new commit fails again. Once the answer is in, the agent is at work on it.
    let fails = |commit: &str| {
        github_says(&t, &pull_request(commit, "FAILURE", "MERGEABLE", &[]));
        reopen(&t);
        t.wait("red", |_, _| color(&t, "#12") == Some(red));
    };
    fails("a1");
    assert!(!sidebar(&t).contains("checks failed"));
    // Its turn is over once it comes back to the top.
    t.wait("alpha back on top", |left, _| {
        in_order(left, &["alpha", "beta"])
    });
    t.click("alpha");
    t.agent_says("did The checks of pull request https://github.com/o/r/pull/12 failed");
    for commit in ["a2", "a3"] {
        fails(commit);
        assert!(!sidebar(&t).contains("checks failed"));
    }

    // Then it is the user's turn, and after them ao's again.
    fails("a4");
    t.sees("checks failed");
    t.click("alpha");
    t.keys(&["f"]);
    t.misses("checks failed");
    t.agent_says("did The checks of pull request");
    fails("a5");
    assert!(!sidebar(&t).contains("checks failed"));
}

#[test]
fn only_the_original_follows_up_on_a_pull_request_its_clone_has_too() {
    let t = start_with_browser("");
    github_says(&t, &pull_request("a0", "PENDING", "MERGEABLE", &[]));
    t.thread("alpha");
    t.session("repo", &session_id(&t), &[&pr_link(12), ""]);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(3));
    t.keys(&["Y"]);
    t.agent_says("fake fork");
    t.wait("both with it", |left, _| left.matches("#12").count() == 2);
    // Neither is watched.
    t.thread("beta");

    // Until now nothing was wrong, for the clone too.
    reopen(&t);
    t.wait("yellow", |_, _| color(&t, "#12") == Some(3));
    std::thread::sleep(Duration::from_millis(500));
    github_says(&t, &pull_request("a1", "FAILURE", "MERGEABLE", &[]));
    reopen(&t);
    t.sees("checks failed");
    t.click("alpha (copy)");
    t.agent_says("fake fork");
    t.wait("only the clone's left to the user", |left, right| {
        left.matches("checks failed").count() == 1 && !right.contains("did The checks")
    });
    t.keys(&["G"]);
    t.wait("the original at it", |_, _| {
        ["g", "j", "j"].iter().any(|k| {
            t.keys(&[k]);
            std::thread::sleep(Duration::from_millis(300));
            let agent = t.run(&["capture-pane", "-p", "-t", "main:0.1"]);
            agent.contains("fake resume") && agent.contains("did The checks")
        })
    });
}

#[test]
fn only_web_pages_are_opened() {
    let t = start_with_browser("exit 1");
    t.thread("alpha");
    let odd = pr_link(12).replace("https://github.com", "file:///etc");
    t.session("repo", &session_id(&t), &[&pr_link(34), &odd, ""]);
    t.sees("#34");
}

#[test]
fn a_terminal_needs_a_thread() {
    let t = Tmux::start();
    t.keys(&["t"]);
    t.sees("no thread selected");
    assert_eq!(t.panes(), 2);
}

// Moving to another folder

#[test]
fn a_thread_moves_to_another_project_and_goes_on_there() {
    let t = Tmux::start();
    std::fs::create_dir_all(t.path("code/other/sub")).unwrap();
    t.ao_says(&format!("project create {}", t.path("code/other")), "Added");
    t.thread("alpha");
    let session = session_id(&t);
    t.keys(&["m"]);
    t.sees("Move \"alpha\" to");
    // Not the folder it is in.
    t.wait("the other project", |left, _| {
        let list = left.split("Move \"alpha\"").nth(1).unwrap_or_default();
        list.contains("code/other") && !list.contains("/repo ")
    });
    t.type_text("nowhere");
    t.sees("No matches");
    t.keys(&["Enter"]);
    t.sees("there is no such folder");
    t.keys(&["BSpace"; 7]);
    t.sees("code/other");
    t.keys(&["Enter"]);
    t.misses("Move \"alpha\"");
    t.agent_says("fake resume");
    t.agent_says(&format!("session {session}"));
    t.wait("its new project", |left, _| {
        in_project(left, "● alpha", "other")
    });
    t.tell("write one");
    t.agent_says("did write one");
    assert!(Path::new(&t.path("code/other/written.txt")).exists());

    // A stopped one stays stopped, and a typed folder is taken too.
    t.sees("✓ alpha");
    t.keys(&["x"]);
    t.sees("○ alpha");
    t.keys(&["m"]);
    t.sees("Move \"alpha\" to");
    t.type_text(&t.path("code/other/sub"));
    t.keys(&["Enter"]);
    t.misses("Move \"alpha\"");
    t.wait("the same project", |left, _| {
        in_project(left, "○ alpha", "other")
    });
    t.keys(&["r"]);
    t.agent_says("fake resume");
    t.tell("write two");
    t.agent_says("did write two");
    assert!(Path::new(&t.path("code/other/sub/written.txt")).exists());
}

#[test]
fn a_shell_moves_a_thread_and_its_worktree_stays() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    t.sees("✓ alpha");
    let worktree = t.path("repo__worktrees/alpha");
    let repo = t.path("repo");
    t.ao_says("thread move alpha /no/such", "there is no folder /no/such");
    t.ao_says(&format!("thread move alpha {worktree}"), "already");
    let out = t.ao(&format!("thread move alpha {repo}"));
    assert!(out.contains(&format!("Moved \"alpha\" to {repo}")), "{out}");
    assert!(out.contains(&format!("remove now: {worktree}")), "{out}");
    t.agent_says("fake resume");
    t.sees("● alpha");
    t.tell("write one");
    t.agent_says("did write one");
    assert!(Path::new(&t.path("repo/written.txt")).exists());

    // A worktree it only moved to is not ao's to remove, and belongs to the same project.
    t.sees("✓ alpha");
    t.ao_says(&format!("thread move alpha {worktree}"), "Moved");
    t.wait("the same project", |left, _| {
        in_project(left, "● alpha", "repo")
    });
    t.archive("alpha");
    t.misses("● alpha");
    t.ao_says(&format!("thread move alpha {repo}"), "is archived");
    t.ao_says("thread delete alpha", "Deleted");
    assert!(Path::new(&worktree).join("setup.txt").exists());
    assert!(t.git(&["branch"]).contains("alpha"));
}

#[test]
fn a_busy_thread_does_not_move() {
    let t = Tmux::start();
    t.begin("wait");
    t.wait("work", |left, _| in_order(left, &["Working", "wait"]));
    t.ao_says(&format!("thread move wait {}", t.path("code")), "is busy");
    t.keys(&["m"]);
    t.sees("the agent is busy");
    t.write("go", b"");
    t.agent_says("did wait");
}

// Cloning

#[test]
fn a_clone_goes_on_from_a_copy_of_the_conversation() {
    let t = Tmux::start();
    t.thread("alpha");
    let original = session_id(&t);
    t.keys(&["Y"]);
    t.sees("● alpha (copy)");
    t.agent_says("fake fork");
    t.agent_says(&format!("copy of {original}"));
    let copy = session_id(&t);
    assert_ne!(copy, original);
    assert_eq!(focus(&t), "1");

    // Without a prompt of its own, Claude has saved no copy to resume.
    t.keys(&["x"]);
    t.sees("○ alpha (copy)");
    t.agent_says("Press enter to resume the conversation");
    t.agent_says("answer to alpha");
    t.keys(&["r"]);
    t.agent_says(&format!("copy of {original}"));
    let copy = session_id(&t);

    t.tell("beta");
    t.agent_says("did beta");
    t.sees("✓ alpha (copy)");
    t.keys(&["x"]);
    t.sees("○ alpha (copy)");
    t.keys(&["r"]);
    t.agent_says("fake resume");
    t.agent_says(&format!("session {copy}"));

    // The original is as it was, and only the clone has the new prompt.
    t.keys(&["/"]);
    t.type_text("beta");
    t.wait("only the clone", |left, _| {
        left.contains("alpha (copy)") && left.matches("alpha").count() == 1
    });
    t.keys(&["Escape"]);
    t.wait("both", |left, _| left.matches("alpha").count() == 2);
    t.keys(&["G"]);
    t.agent_says("fake startup");
    t.agent_says(&format!("session {original}"));
}

#[test]
fn a_busy_thread_is_cloned_and_works_on() {
    let t = Tmux::start();
    t.begin("wait");
    // It is listed as working while it starts, too.
    t.wait("work", |_, _| t.ao("thread list").contains("working"));
    t.keys(&["Y"]);
    t.agent_says("fake fork");
    t.wait("the original at work", |left, _| {
        in_order(left, &["● wait (copy)", "Working"])
    });
    t.write("go", b"");
    t.sees("✓ wait");
}

#[test]
fn a_thread_without_a_prompt_cannot_be_cloned() {
    let t = Tmux::start();
    t.keys(&["n"]);
    t.sees("New thread");
    t.keys(&["Enter"]);
    t.agent_says("fake startup");
    t.keys(&["Y"]);
    t.sees("nothing to clone yet");
}

#[test]
fn a_worktree_stays_while_a_clone_works_in_it() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    t.sees("✓ alpha");
    t.keys(&["Y"]);
    t.agent_says("fake fork");
    t.tell("write one");
    t.agent_says("did write one");
    t.sees("✓ alpha (copy)");
    let worktree = t.path("repo__worktrees/alpha");
    assert!(Path::new(&worktree).join("written.txt").exists());

    let list = t.ao("thread list");
    let line = list.lines().find(|l| l.ends_with(" alpha"));
    let id = line.unwrap().split_whitespace().next().unwrap();
    t.ao_says(&format!("thread archive {id}"), "Archived");
    assert!(Path::new(&worktree).join("written.txt").exists());

    // Deleting the clone leaves the original's branch and worktree alone.
    t.ao_says("thread archive 'alpha (copy)'", "Archived");
    t.ao_says("thread delete 'alpha (copy)'", "Deleted");
    assert!(Path::new(&worktree).join("written.txt").exists());
    assert!(t.git(&["branch"]).contains("alpha"));
}

// Worktrees

#[test]
fn a_worktree_from_start_to_delete() {
    let t = Tmux::start();
    t.begin_in_worktree("write one");
    t.agent_says("did write one");
    let worktree = t.path("repo__worktrees/write-one");
    let worktree = Path::new(&worktree);
    assert!(worktree.join("setup.txt").exists());
    assert!(worktree.join("written.txt").exists());

    t.sees("✓ write one");
    t.archive("write one");
    t.worktree_goes("write-one");
    t.ao_says("thread delete 'write one'", "uncommitted: written.txt");
    assert_eq!(listed(&t.list("--all"), "write one")[1], "archived");
    t.ao_says("thread delete --force 'write one'", "Deleted \"write one\"");
    assert!(!worktree.exists());
    // Nothing is left behind, in branches or elsewhere.
    let refs = t.git(&["for-each-ref", "--format=%(refname)"]);
    assert_eq!(refs, "refs/heads/main\n");
}

#[test]
fn a_worktree_another_thread_works_in_is_not_deleted() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    t.sees("✓ alpha");
    let id = "11111111-1111-4111-8111-111111111111";
    t.session("repo__worktrees/alpha", id, &[PROMPT, TITLE]);
    t.keys(&["i"]);
    t.sees("Fence repairs");
    t.keys(&["Enter"]);
    t.sees("○ Fence repairs");
    t.click("✓ alpha");
    t.agent_says("did alpha");
    t.archive("alpha");
    t.misses("✓ alpha");
    t.ao_says(
        "thread delete --force alpha",
        "another thread works in its worktree",
    );
    assert!(Path::new(&t.path("repo__worktrees/alpha/setup.txt")).exists());
    // It can come back, as its worktree never left.
    t.ao_says("thread resume alpha", "Resumed \"alpha\"");
    t.sees("● alpha");
}

/// A worktree thread, "alpha", with a commit and every kind of uncommitted change. Archived.
fn archive_a_worktree(t: &Tmux) {
    t.write("edited", b"old\n");
    t.write("removed", b"old\n");
    t.git(&["add", "."]);
    t.git(&["commit", "-qm", "files"]);
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    let tree = t.path("repo__worktrees/alpha");
    t.git(&["-C", &tree, "commit", "-qm", "work", "--allow-empty"]);
    let tree = Path::new(&tree);
    std::fs::write(tree.join("edited"), "new\n").unwrap();
    std::fs::remove_file(tree.join("removed")).unwrap();
    std::fs::create_dir(tree.join("sub")).unwrap();
    std::fs::write(tree.join("sub/added"), "new\n").unwrap();
    t.sees("✓ alpha");
    t.archive("alpha");
    t.worktree_goes("alpha");
}

const CHANGES: &str = " M edited\n D removed\n?? setup.txt\n?? sub/added\n";

#[test]
fn an_archived_worktree_comes_back_with_its_changes() {
    let t = Tmux::start();
    archive_a_worktree(&t);
    let tree = t.path("repo__worktrees/alpha");
    let status = || t.git(&["-C", &tree, "status", "--porcelain", "-uall"]);
    let log = || t.git(&["-C", &tree, "log", "-1", "--format=%s %D"]);
    t.ao_says("thread resume alpha", "Resumed \"alpha\"");
    t.agent_says("fake resume");
    assert_eq!(status(), CHANGES);
    assert_eq!(log(), "work HEAD -> alpha\n");

    // Again, and now its branch is deleted meanwhile.
    t.sees("● alpha");
    t.archive("alpha");
    t.worktree_goes("alpha");
    t.git(&["branch", "-D", "alpha"]);
    t.ao_says("thread resume alpha", "Resumed \"alpha\"");
    t.agent_says("fake resume");
    assert_eq!(status(), CHANGES);
    assert_eq!(log(), "work HEAD -> alpha\n");
}

#[test]
fn an_archived_worktree_leaves_a_branch_that_moved_on_alone() {
    let t = Tmux::start();
    archive_a_worktree(&t);
    t.git(&["switch", "-q", "alpha"]);
    t.write("edited", b"later\n");
    t.git(&["commit", "-qam", "later"]);
    let tree = t.path("repo__worktrees/alpha");
    t.ao_says("thread resume alpha", "Resumed \"alpha\"");
    t.agent_says("fake resume");
    let status = t.git(&["-C", &tree, "status", "--porcelain", "-uall"]);
    assert_eq!(status, CHANGES);
    let log = t.git(&["-C", &tree, "log", "-1", "--format=%s %D"]);
    assert_eq!(log, "work HEAD\n");
    assert_eq!(t.git(&["log", "-1", "--format=%s", "alpha"]), "later\n");
}

#[test]
fn a_worktree_that_cannot_be_saved_is_not_archived() {
    let t = Tmux::start();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
    t.sees("✓ alpha");
    // Git would only note which commit this one is at.
    let nested = t.path("repo__worktrees/alpha/nested");
    t.git(&["init", "-q", &nested]);
    t.git(&["-C", &nested, "commit", "-qm", "inner", "--allow-empty"]);
    t.archive("alpha");
    t.sees("can't save the git repository");
    t.sees("○ alpha");
    assert!(Path::new(&nested).exists());
}

#[test]
fn an_approved_envrc_is_approved_in_worktrees_too() {
    let t = Tmux::start();
    t.commit_envrc();
    t.direnv_allow();
    t.begin_in_worktree("alpha");
    t.agent_says("did alpha");
}

#[test]
fn an_envrc_the_user_has_not_approved_stays_blocked() {
    let t = Tmux::start();
    t.commit_envrc();
    t.begin_in_worktree("alpha");
    t.agent_says(".envrc is blocked");
    t.sees("✕ alpha");
}

#[test]
fn approving_another_envrc_is_not_enough() {
    let t = Tmux::start();
    t.commit_envrc();
    // The worktree gets the committed one.
    t.write(".envrc", b"export FROM_ENVRC=2\n");
    t.direnv_allow();
    t.begin_in_worktree("alpha");
    t.agent_says(".envrc is blocked");
    t.sees("✕ alpha");
}

#[test]
fn a_taken_branch_name_is_refused() {
    let t = Tmux::start();
    t.git(&["branch", "taken"]);
    t.keys(&["n"]);
    t.sees("New thread");
    t.keys(&["Tab", "Tab", "Tab", "Right", "Tab"]);
    t.type_text("taken");
    t.keys(&["Enter"]);
    t.sees("branch taken already exists");
}

// Projects with `ao project`

#[test]
fn projects_are_created_listed_and_archived_from_a_shell() {
    let t = Tmux::shell();
    t.ao_says("project list", "No projects yet");
    // The repository it runs in, unless told another folder.
    t.ao_says(
        "project create",
        &format!("Added \"repo\", in {}", t.path("repo")),
    );
    t.ao_says("project create .", "\"repo\" is a project already");
    t.ao_says(
        &format!("project create {}", t.path("code")),
        "Added \"code\"",
    );
    t.ao_says("project create nope", "there is no folder nope");
    let list = t.ao("project list");
    assert!(in_order(&list, &["NAME", "code", "repo"]), "{list}");
    assert!(!list.contains("No project"), "{list}");

    t.ao_says("project archive code", "Archived \"code\"");
    t.ao_says("project archive code", "\"code\" is archived already");
    t.ao_says("project archive nope", "there is no project nope");
    assert!(!t.ao("project list").contains("code"));
    let list = t.ao("project list --all");
    let line = list.lines().find(|l| l.starts_with("code ")).unwrap();
    assert!(line.contains("archived"), "{list}");

    // Restoring brings it back, and so does creating it again.
    t.ao_says("project restore repo", "\"repo\" is not archived");
    t.ao_says("project restore code", "Restored \"code\"");
    assert!(t.ao("project list").contains("code"));
    t.ao_says("project archive code", "Archived \"code\"");
    t.ao_says(
        &format!("project create {}", t.path("code")),
        "Restored \"code\"",
    );
    assert!(t.ao("project list").contains("code"));
    t.open();
    t.sees(" code");
    t.sees(" repo");
}

#[test]
fn a_project_with_open_threads_is_not_archived() {
    let t = Tmux::start();
    t.thread("alpha");
    t.ao_says(
        "project archive repo",
        "\"repo\" still has threads that aren't archived",
    );
    t.archive("alpha");
    t.ao_says("project archive repo", "Archived \"repo\"");
    t.ao_says("project list", "No open projects");
}

#[test]
fn an_agent_still_starts_a_thread_the_old_way() {
    let t = Tmux::start();
    t.thread("alpha");
    t.tell("run ao new beta");
    t.sees("✓ beta");
}

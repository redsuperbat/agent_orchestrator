# agent_orchestrator

`ao` runs many Claude Code threads side by side in tmux. The sidebar lists the threads of all your projects, those that need you first, and the selected one's real Claude Code session runs beside it. Threads outlast their agent: quit, reboot, and resume them later.

## Install

```sh
nix build            # result/bin/ao
nix profile install  # or add this flake as an input and use packages.${system}.default
```

It needs `tmux`, `git` and `claude` on your `PATH`. `lazygit`, `direnv` and `gh` are used when you have them.

Run `ao` inside tmux. Press `a` to add a project, then `n` to start a thread. For something that belongs to no project, press `N`. Most of this can be done from a shell too: see [Command line](#command-line).

## Keys

| Key | Action |
| --- | --- |
| `j` / `k`, `g` / `G` | Select a thread and show it |
| click, wheel | Select a thread and show it, scroll the list |
| `enter` | Go to the agent; resumes it when stopped |
| `tab` | Next thread that needs you |
| `n` | New thread, optionally in a new worktree or with Claude in Chrome |
| `N` | New thread without a project |
| `i` | Import a Claude Code session as a thread |
| `a` | Add a project: search the git repositories in `project_search`, or type a folder |
| `l` | Open lazygit in the thread's folder |
| `e` | Run `$EDITOR` in the thread's folder, or an empty project's |
| `c` | Edit ao's config in `$EDITOR` |
| `t` | Open the thread's terminal, or go to it |
| `p` | Open the thread's pull request in the browser |
| `f` | Have the agent follow up, such as on its pull request |
| `r` / `x` | Resume / stop the agent |
| `R` | Have Claude name the thread after what it is working on |
| `E` | Edit the name |
| `m` | Move the thread to another folder: pick a worktree, project or repository, or type one |
| `C` | Turn Claude in Chrome on or off for the thread |
| `Y` | Clone the thread: a new one that goes on from a copy of its conversation |
| `s` | Settle a finished thread; again to undo |
| `z` | Snooze; again to wake. It also wakes when it needs you |
| `v` | List snoozed and settled threads too |
| `/` | Search titles, branches, projects and prompts |
| `d` | Archive the thread, or an empty project. Adding the project again brings it back |
| `A` | Search archived threads, to bring one back |
| `q` | Quit; agents and terminals keep running |

With `set -g mouse on` in your tmux config, the mouse works in the sidebar from any pane. Without it, only while the sidebar is focused.

To get back from the agent to the sidebar, use your tmux keys for moving between panes. Or run `ao` in any other pane: there is only one sidebar, and a second `ao` takes you to it.

### The prompt

The prompt of a new thread wraps long lines and has basic Vim keys. It starts in insert mode, where `enter` starts the thread and `alt+enter` adds a line. `esc` goes to normal mode, and `esc` again cancels. In normal mode:

| Keys | Action |
| --- | --- |
| `h j k l`, `w b e`, `0 ^ $`, `gg G` | Move |
| `i a I A o O` | Insert |
| `x X D C s S J r` | Edit |
| `d c y` with `w b e 0 ^ $ h l`, or doubled | Delete, change, copy |
| `d c y` with `i` or `a` and `w W ( b [ { B <` or a quote | The same with a text object, such as `ciw`, `di"` or `da(` |
| `p P`, `u`, `ctrl+r` | Paste, undo, redo |
| `v`, `V` | Select characters, or whole lines. Then move, `o` to the other end, `iw` or another text object, and `y d c p` |
| `ctrl+v` | Select a block. Then `y d c r`, or `I` / `A` to type before or after it on each line when you press `esc` |

### Order

The list works like an inbox. From top to bottom:

1. Threads that wait for you: a permission, a question, or a dialog at startup.
2. Threads where it is your turn. One goes to the top when its agent finishes, fails or is interrupted, and when you wake it or undo settling it.
3. **Working**, by your latest prompt. Threads whose agent waits for something in the background stay here too, until a turn ends with nothing left to wait for.
4. **Snoozed**, the next to wake first, then **Settled**, the latest first. `v` shows these.
5. Projects without open threads.

Stopping or resuming an idle agent doesn't move its thread. The time on the right is since the thread last came back to you, or since your prompt while the agent works.

### Names

A thread starts out named after its first prompt. Claude then keeps the name in step with the work: it gives a new one 20 seconds into each turn and when the turn ends, and none while nothing happens. A spinner replaces the thread's time meanwhile.

A name you type with `E` stays until you press `R`, which also turns automatic naming back on for that thread.

Each naming is a separate `claude -p` call on Haiku that reads a copy of the conversation, without tools. Nothing is added to the session itself. It counts towards your usage, about $0.01 for a conversation of 50,000 tokens. `auto_name = false` leaves only `R`.

### Terminals

`t` opens your shell in the thread's folder, below its agent. Each thread can have one. It is shown whenever its thread is selected, and what you started in it keeps running while you look at other threads, stop the agent or quit `ao`. Threads with an open terminal have a highlighted `>_` in the list.

Leave the shell to close the terminal. Settling or archiving the thread closes it too, and ends what runs in it.

### Pull requests

A thread whose agent opened a pull request, or worked on one, has its number in the list, such as `#12`. `p` opens it in your browser. With several, it is the last one the agent worked on.

Its color says how it stands:

| Color | Meaning |
| --- | --- |
| green | Ready to merge |
| yellow | Checks are running |
| red | Checks failed, or it has conflicts |
| blue | Can't be merged yet, usually because it needs a review |
| white | Draft |
| magenta | Merged |
| gray, struck through | Closed |
| gray | Not known |

The colors need GitHub's `gh`, logged in. It is asked every 30 seconds, with one request for all threads.

The number comes from Claude's record of the session, so a pull request that only you touched isn't found.

### Following up

ao watches for work that turns up outside a thread's conversation, and has the thread's agent take care of it. For now, that is its pull request:

- **checks failed** on its latest commit
- **conflicts** with its base branch
- **review**: someone else reviewed it with comments or requested changes. Your own reviews, and those your agents write in your name, don't count.
- **approved**: it has the approvals it needs, or any where none are required. The agent is only told so.

ao gives the agent a prompt that says what to do, such as to fix the cause and push the fix, and the thread works on it, also when it was snoozed or settled. An agent that is done is restarted with it. One that is working, or waits for something in the background, keeps going: ao types the prompt into it, and Claude queues it. What you had typed there comes back after that. While the agent waits for your answer, ao holds the prompt until you gave it.

ao leaves it to you instead when you are looking at that thread, or after 3 follow-ups in a row that it started by itself, as each fix can fail again. Then the thread comes back to the top of the list and says what in place of its project, such as `conflicts, checks failed`. Press `f` to send the prompt. Pressing `f`, or a prompt of your own in the thread, lets ao start the next 3. With `auto_follow_up = false`, ao always leaves it to you.

Each thing is followed up once: the same failure on the same commit, or the same review, doesn't come back. An approval does only after someone requested changes or a review was dismissed. Whatever was there when ao first looked doesn't either. A prompt of your own in the thread, or settling it, ends a follow-up, as does the problem going away.

### Threads without a project

Each one gets an empty folder of its own, in `~/.local/share/agent_orchestrator/scratch/`. They say "No project" in the list. The folder isn't a git repository, so there are no worktrees unless the agent runs `git init` in it. Archiving the thread leaves the folder; deleting it for good deletes the folder too.

Claude doesn't ask whether you trust this folder: ao made it, so it marks it as trusted in Claude's `~/.claude.json`.

### Moving to another folder

`m` has a thread work in another folder, such as one of your own worktrees or another project. The conversation goes on there: an agent that runs is started again in the new folder, so it has to be done with its turn. The thread moves to the project the folder is in, and otherwise stays in its own. Claude asks whether you trust the folder when it doesn't know it yet.

Only the thread moves, no files. A worktree that ao made for it stays where it is, with its branch, and is yours to remove from then on. An open terminal stays in the old folder too, until you leave its shell.

### Cloning

`Y` starts a new thread with a copy of the selected one's conversation and prompts, in the same permission mode. From there each goes its own way, and the original isn't touched: its agent can even be busy. The clone is called after the original, with `(copy)` behind it.

Both work in the same folder, so they see each other's changes. A worktree stays the original's, and isn't removed while the clone works in it. `m` moves the clone to a folder of its own. Of a pull request that both have, only the original [follows up](#following-up) by itself.

Claude saves the copy with the clone's first prompt. Stop the clone before that, and it starts again from what the original's conversation is by then.

### Archiving

`d` stops the agent and archives the thread, after you confirm with `enter`. The sidebar no longer shows it, not even in a search with `/`.

To bring it back, press `A`, find it and press `enter`: the conversation resumes where it was. The search is fuzzy, so `fxlgn` finds "Fix the flaky login test". It looks at names, projects and branches, and for whole words or parts of them in your prompts. With several words, in any order, all of them have to match. You can also ask an agent for the thread, or run `ao thread restore`.

A worktree that ao made is removed meanwhile, unless another thread works in it. Its branch stays, and its uncommitted changes are saved in the repository. Bringing the thread back makes the worktree again, puts the changes back, unstaged, and runs `post_create`. Files that git ignores are not saved. If the branch was deleted, it is made again; if it got new commits while there are uncommitted changes to put back, the worktree starts detached at the old commit.

### Importing

`i` lists the Claude Code sessions started in the project's folder, below it, or in one of its git worktrees. The one you pick becomes a stopped thread with its earlier prompts; `enter` resumes it, in the permission mode it last had. Close the session elsewhere first, or two agents will write to the same conversation.

Sessions are left out when they are a thread already, never got a prompt, ran from a script (`claude -p`), or when their folder is gone.

## Command line

Run inside the same tmux server as the sidebar, from your own shell or by an agent. Each command's `--help` says more, such as `ao thread create --help`.

### Threads

```sh
ao thread create "Fix the flaky login test"             # start one in the background
ao thread create --worktree "Try the other parser"      # --branch and --base to choose those
ao thread create --project app "Update the API client"  # a name or a folder
ao thread create --chrome "Check the signup page"       # with Claude in Chrome
ao thread list                                          # the open ones: ID, status, project and name
ao thread list --all                                    # snoozed, settled and archived ones too
ao thread resume "Fix the flaky login test"             # a stopped one, by name or ID
ao thread move "Fix the flaky login test" ~/other       # have it work in another folder
ao thread chrome "Fix the flaky login test"             # turn on Claude in Chrome, or --off
ao thread archive "Fix the flaky login test"            # stop it and archive it
ao thread archive                                       # the thread you are in
ao thread restore "Fix the flaky login test"            # bring back an archived one
ao thread delete "Fix the flaky login test"             # an archived one, for good
```

Ask an agent for a new thread and it runs `ao thread create`; every agent is told about these commands, and its own thread's ID, when its session starts. The new thread works in the background, and the one you are looking at stays selected. It starts in the project of the thread that ran it, or else of the folder you are in, and in that thread's permission mode, or else the configured one. The new agent sees only its prompt, not the conversation it came from.

A thread with Claude in Chrome keeps it when it is resumed. `C` or `ao thread chrome` turns it on for a thread you already have: an agent that runs is started again and the conversation goes on, so it has to be done with its turn. Without it, Claude's own settings decide, also for threads started by one that has it.

Archiving from a shell doesn't ask first. When a worktree can't be saved, it says why and leaves the thread as it was. A restored thread starts in the background and is listed again, with its worktree back as described in [Archiving](#archiving). Deleting a thread takes its worktree and branch with it, or its scratch folder. If that would lose work that exists nowhere else, it says what and deletes nothing, unless you add `--force`.

### Projects

```sh
ao project create ~/Workspace/app  # or the repository you are in
ao project list                    # name and folder
ao project list --all              # archived ones too
ao project archive app             # a name or a folder, once all its threads are archived
ao project restore app             # bring back an archived one
```

Creating a project in the folder of an archived one restores it, and so does starting a thread in it.

## Status

| Icon | Meaning |
| --- | --- |
| `!` | Waiting for you: a permission, a question, or a dialog at startup |
| `✓` | Done; green until you have seen it |
| spinner | Working |
| `◷` | The turn is over, but a command, monitor, subagent or scheduled prompt will start another |
| `⊘` / `✕` | Interrupted / failed |
| `●` / `○` | Ready for a prompt / stopped |

After you approve a command, its thread shows `!` until that command finishes: Claude doesn't report the approval itself. Nor does it report that you stopped a background task by hand, so `◷` stays until the next turn.

## Config

Optional, in `~/.config/agent_orchestrator/config.toml`. Press `c` to edit it; changes count as soon as you save.

```toml
claude = "claude"           # program to start
mode = "bypassPermissions"  # or auto, acceptEdits, manual, plan
sidebar_width = 34
auto_name = true            # keep threads named after their work
auto_follow_up = true       # have agents follow up by themselves
post_create = ["git submodule update --init"]  # run in every new worktree
project_search = ["~"]      # folders that a searches for git repositories
project_search_depth = 3    # how many folders below them it looks

[project."~/Workspace/app"]
post_create = ["npm ci"]  # replaces the list above
```

**New threads never ask for permission by default.** Set `mode`, or pick another one when you start a thread.

## How it works

- Agents run in a detached tmux session, `ao-agents`. The selected one is swapped into the pane beside the sidebar, and its terminal is moved below it.
- Claude reports what it does through hooks passed at launch, so your own Claude settings stay as they are. Only the folders of threads without a project are added to the ones you trust.
- Threads are kept in `~/.local/share/agent_orchestrator/state.db`, with your prompts and Claude's last answers. Full conversations stay with Claude.
- What an archived worktree had is saved in its repository under `refs/ao/`, until the thread is brought back or deleted for good. Your branches, history and staging area stay as they are.
- Worktrees go in `<repo>__worktrees/`. If you have allowed the project's `.envrc` in direnv, an identical one in a new worktree is allowed too.
- `AO_HOME` puts config and data in one folder of your choice.

Closing the sidebar's whole tmux window also closes the agent and terminal shown in it. The thread can be resumed.

## Development

```sh
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt
cargo test  # starts tmux servers of its own, and needs direnv
```

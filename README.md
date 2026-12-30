# agent_orchestrator

`ao` runs many Claude Code threads side by side in tmux. The sidebar lists the threads of all your projects, those that need you first, and the selected one's real Claude Code session runs beside it. Threads outlast their agent: quit, reboot, and resume them later.

## Install

```sh
nix build            # result/bin/ao
nix profile install  # or add this flake as an input and use packages.${system}.default
```

It needs `tmux`, `git` and `claude` on your `PATH`. `lazygit`, `direnv` and `gh` are used when you have them.

Run `ao` inside tmux. Press `a` to add a project, then `n` to start a thread.

**New threads never ask for permission by default.** Set `mode` in the [config](#config), or pick another one when you start a thread.

## Keys

The most used ones; `?` shows them all.

| Key       | Action                                          |
| --------- | ----------------------------------------------- |
| `j` / `k` | Select a thread and show it                     |
| `enter`   | Go to the agent; resumes it when stopped        |
| `tab`     | Next thread that needs you                      |
| `n` / `N` | New thread, in a project / without one          |
| `t`       | Open the thread's terminal                      |
| `p`       | Open its pull request in the browser            |
| `f`       | Have the agent follow up on its pull request    |
| `s` / `z` | Settle / snooze; again to undo                  |
| `v`       | List snoozed and settled threads too            |
| `d` / `A` | Archive / find an archived thread to bring back |
| `c`       | Edit the config                                 |
| `q`       | Quit; agents and terminals keep running         |

To get back from the agent to the sidebar, use your tmux keys for moving between panes, or run `ao` in any other pane. The prompt of a new thread has basic Vim keys: `enter` starts the thread, `alt+enter` adds a line.

## Status

| Icon      | Meaning                                                              |
| --------- | -------------------------------------------------------------------- |
| `!`       | Waiting for you: a permission, a question, or a dialog at startup    |
| `✓`       | Done; green until you have seen it                                   |
| spinner   | Working                                                              |
| `◷`       | The turn is over, but something in the background will start another |
| `⊘` / `✕` | Interrupted / failed                                                 |
| `●` / `○` | Ready for a prompt / stopped                                         |
| `◇`       | Scheduled to start later                                             |

A thread's pull request is listed as `#12`: green is ready to merge, yellow has checks running, red failed or has conflicts, blue can't be merged yet, white is a draft, magenta is merged, and gray is closed (struck through) or not known. This needs `gh`, logged in.

## Starting later

Fill in Start for a new thread, or use `ao thread create --at`, to have its agent start at a time: `18:00`, `tomorrow 9:00`, `2026-12-31 09:00`, or `2h` from now. ISO 8601 works too, such as `2026-12-31T09:00:00+01:00`. `enter` starts it early and `d` calls it off. A new worktree is made when the agent starts, not before.

**The sidebar starts it, so ao has to be open then.** Otherwise it starts as soon as you open ao again.

## Following up

ao tells a thread's agent when its pull request has failed checks, conflicts or a new review from someone else, and has it take care of that. It also says when all checks passed and when it is approved. Each is followed up once.

It is left to you, with `f`, while you are looking at the thread, and after 3 follow-ups in a row without a prompt of yours. `auto_follow_up = false` always leaves it to you.

## Worktrees and archiving

Worktrees that ao makes go in `<repo>__worktrees/`. Archiving a thread removes its worktree, unless another thread works in it. The branch stays, and uncommitted changes are saved in the repository and put back when you restore the thread. **Files that git ignores are not saved.**

Deleting an archived thread for good takes its worktree and branch with it, or its own folder when it has no project. If that would lose work that exists nowhere else, it deletes nothing unless you add `--force`.

## Command line

For your own shell, inside the same tmux server, and for agents, which are told about it. `ao thread --help` and `ao project --help` list everything.

```sh
ao thread create "Fix the flaky login test"         # start one in the background
ao thread create --worktree "Try the other parser"  # in a new worktree
ao thread create --at "tomorrow 9:00" "Update the dependencies"  # start it later
ao thread list
ao thread archive "Fix the flaky login test"        # by name or ID; without one, the thread you are in
ao thread restore "Fix the flaky login test"
ao project create ~/Workspace/app
```

## Config

Optional, in `~/.config/agent_orchestrator/config.toml`. Changes count as soon as you save.

```toml
claude = "claude"           # program to start
mode = "bypassPermissions"  # or auto, acceptEdits, manual, plan
sidebar_width = 34
auto_name = true            # keep threads named after their work, with small claude -p calls on Haiku
auto_follow_up = true       # have agents follow up by themselves
post_create = ["git submodule update --init"]  # run in every new worktree
project_search = ["~"]      # folders that a searches for git repositories
project_search_depth = 3    # how many folders below them it looks

[project."~/Workspace/app"]
post_create = ["npm ci"]  # replaces the list above
```

Threads are kept in `~/.local/share/agent_orchestrator/`, with your prompts and Claude's last answers. `AO_HOME` puts config and data in one folder of your choice.

## Development

```sh
cargo build
cargo clippy --all-targets -- -D warnings
cargo fmt
cargo test  # starts tmux servers of its own, and needs direnv
```

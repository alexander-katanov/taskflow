# taskflow

A task tracker for working with Claude. You file a task; a **lead** (a Claude session) plans it,
splits it into subtasks, hands them to **workers**, has the result checked by a **reviewer**, and
gives the task back to you. You only answer questions and accept (or reject) the result.

All state lives in plain markdown files (one card per task), so every status, decision and
"who did what" can be read, searched and put under version control.

![The taskflow board](docs/img/board.png)

## Install

macOS on Apple silicon (arm64) only. You need [Claude Code](https://claude.com/claude-code) (`claude`)
and `git`; `gh` is needed only if you want tf to open pull requests.

One command (checks the sha256, installs to `~/.local/bin`, edits nothing else):

```
curl -fsSL https://raw.githubusercontent.com/alexander-katanov/taskflow/main/install.sh | sh
```

`TF_VERSION=vX.Y.Z` picks a release, `TF_INSTALL_DIR=DIR` another folder. It tells you if the folder
is not on your `PATH`.

### Manual install

Download the latest release from the [Releases page](https://github.com/alexander-katanov/taskflow/releases),
check it and unpack it (replace `vX.Y.Z` with the release you downloaded):

```
curl -LO https://github.com/alexander-katanov/taskflow/releases/download/vX.Y.Z/tf-vX.Y.Z-aarch64-apple-darwin.tar.gz
curl -LO https://github.com/alexander-katanov/taskflow/releases/download/vX.Y.Z/tf-vX.Y.Z-aarch64-apple-darwin.tar.gz.sha256
shasum -a 256 -c tf-vX.Y.Z-aarch64-apple-darwin.tar.gz.sha256     # must print: OK
tar -xzf tf-vX.Y.Z-aarch64-apple-darwin.tar.gz                      # gives the file: tf
mkdir -p ~/.local/bin && mv tf ~/.local/bin/                        # any folder on your PATH
tf -V
```

After installing a newer `tf` over an older one, run `tf restart` so the background dispatcher and
session server pick it up. It skips the session server while a session is busy (`--force` restarts
anyway) or runs a background command, which the restart would stop (`--stop-background`).

To build from source: `cargo install --path crates/tf --locked`.

## Quick start

```
tf init demo ~/code/demo                 # a project = a folder (usually a git repo)
tf -p demo new "Fix README typo" -d "The install section says 'instal'"
tf -p demo todo T-1                      # Backlog → ToDo: a lead picks it up
tf -p demo ls                            # the board in the terminal
tf                                       # the interactive board (TUI)
```

Set `TF_PROJECT=demo` to drop `-p demo`. Run `tf daemon start` (or press `D` in the TUI) so the
dispatcher starts leads for tasks in ToDo.

Keys in the TUI that matter most (press `?` in tf for all of them, by context):

| Key | What it does |
| --- | --- |
| `↑↓` / `jk`, `tab`, `1`–`9` | select a task / switch project |
| `enter`, `l` | open the card / the lead's log |
| `n`, `E` | new task / edit the selected one |
| `t` | send the task to ToDo (or back to Backlog) |
| `a` | answer a question the lead asked |
| `y`, `r` | accept the result / reject it with comments |
| `z` | pause a running lead at a safe point |
| `C`, `u` | close a task without doing it / reopen it |
| `e`, `S` | settings of this project / general settings (all projects) |
| `D` | dispatcher on and off |
| `F` | mark / unmark the current project as a favorite (listed first) |
| `g` then `f` / `p` / `a` | open / close the favorites / projects / archived group of projects (or click its header) |
| `ctrl+a` | archive the current project: it becomes read only under ARCHIVED (bring it back with `tf project restore <name>`; list: `tf projects --archived`) |
| `ctrl+]` | show or hide the main session (a Claude session where you file and discuss tasks) |
| `q` | quit |

## How a task flows

```
Backlog → ToDo → In Progress → Review → Done
                      ↕
               Needs input
```

- **Backlog**: ideas and parked tasks; nothing runs.
- **ToDo**: ready; the dispatcher starts a lead for it (at most `max_leads` at a time).
- **In Progress**: the lead writes acceptance criteria and a plan, delegates, and checks the work.
  For anything risky it first asks you to approve the plan.
- **Needs input**: the lead asked you something (or hit a problem only you can fix). Answer with
  `a`; the task continues.
- **Review**: the work is done; the card has a short summary, how to check it, and a PR link.
  Accept with `y` (the task becomes Done) or reject with `r` and comments (it goes back to ToDo).
- **Done / Failed / Cancelled**: closed. Old closed tasks are archived after `archive_after`
  working days.

Every step is written to the card's History, so you can always see what happened and who did it.

## Settings

Project settings apply to one project (`PROJECT.md`; `e` in the TUI, or `tf project settings [<name>]`).
General settings apply to all projects on this machine (`~/.taskflow/config.yml`; `S`, or `tf settings`).
Change them with `key=value`, remove one with `--unset key`:

```
tf settings pr_watch=off
tf project settings demo max_leads=3
tf project settings demo --unset pr_watch    # back to the general default
```

`pr_watch`, `escalate`, `models_unavailable`, `escalate_max_rounds`, `<role>_tools_off` and `<role>_skills`
(role: `lead`, `worker`, `reviewer`) are general defaults that a project can override.

The main project settings:

| Setting | Meaning |
| --- | --- |
| `lead_model`, `lead_effort` | model and reasoning effort of the lead |
| `worker_model`, `worker_effort` | the same for workers |
| `reviewer_model`, `reviewer_effort` | the same for the reviewer (default: the worker's) |
| `favorite` | `on`: the project is listed first in the TUI, under FAVORITES |
| `max_leads` | how many leads run at once |
| `workspace` | `in_place`: work in the project folder (one lead at a time); `copy`: each task gets its own git worktree, so leads run in parallel |
| `pr` | `on`: the lead opens a pull request when a task changed files in git; `off`: it leaves the branch |
| `browser` | `off` or `chrome`: let the lead drive your Chrome (Claude in Chrome); can also be set per task |

A task can override the models with `tf edit T-1 --model opus --effort high`.

### Change a project's folder

If the folder of a project was moved or renamed, or the wrong one was picked, point the project to
another folder. Its name, tasks, history and settings stay, and none of your files are moved or
changed:

```
tf project settings demo path=~/code/demo-new    # --yes: don't ask before stopping sessions
```

In the TUI: `e`, the `folder` row, `enter`, pick the folder, `y`.

- Running sessions and terminals of the project stop (you are asked first). The next open runs in
  the new folder with the same conversation; saved terminals follow to the same subfolder.
- It is refused while a task is in progress, or while a task still has its own git worktree made
  from the old folder (`tf cleanup T-N`).
- Claude's own memory of the old folder is **copied** to the new one, for each Claude config folder
  (the confirmation names from, to and the number of files). The old memory is not changed. If the
  new folder already has a memory, nothing is copied and both places are named.
- Claude may ask once to trust the new folder.

## Why is it slow? Timing trace and debug bundle

`tf` records where its time goes, on by default, in `~/.taskflow/trace/<date>.jsonl`. Each line is
one step: time, process (CLI, TUI, session server, dispatcher, lead run), operation (`accept`,
`git.fetch`, `run.prepare`, `card.load`, `tui.stall`, …), task id, milliseconds and result
(`ok` / `error` / `timeout`). For external commands only the program and subcommand are kept
(`git fetch`) plus the repo folder name. Steps nest, so a slow accept shows which part took the
time. The trace is capped at 7 days and 20 MB; `TF_TRACE=off` turns it off.

In the TUI, an action that blocks the screen for more than 300 ms is logged as `tui.stall`, and
the bottom line shows what it is waiting for, e.g. `working… (git fetch (repo))`.

```
tf trace                                    # last hour: slowest steps, totals per operation, tree of the slowest accept
tf trace --since 2d --slow 500ms --op accept
```

Read it top-down: the slowest steps first, then the totals per operation (many small steps can
add up), then the tree, which splits one slow operation into its parts. A `git fetch` or `gh`
step that dominates means the network or the remote is slow, not tf.

To report a problem, run `tf debug bundle` (optionally `--since 6h`; default 2h). It writes
`~/Desktop/tf-debug-<machine>-<time>.tar.gz` and lists what is inside:

- the trace slice;
- the tf version, OS and machine name; whether the dispatcher and session server run; the number of repos per project;
- each project's `PROJECT.md` settings (front matter only; values of keys that look like secrets are hidden);
- the last 200 lines of the dispatcher log (task ids, statuses, error messages).

Not inside: card text, prompts, command arguments, run logs, tokens. Look inside before you send it.

## Project and contributions

License: [MIT](LICENSE).

Development happens in a private repository. This repository gets **one commit per release**.
Issues are welcome; pull requests are ported by hand, so please open an issue first.

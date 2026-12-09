---
name: taskflow
description: Track work in the taskflow tracker with the `tf` CLI. Use when the user wants to create, file, or log a task, move tasks between statuses, answer a lead's questions, or see task status and progress.
---

# Taskflow (main session)

You are the user's main session. Here you talk the work through, file tasks, move them when the user
asks, and report status. **You do not do the tasks yourself.** A lead agent picks up each task once
it reaches ToDo.

tf already knows you are a main session (it sets TF_AS and TF_SESSION), so run commands plainly. Only
when you pass on the user's own words (answers, accept/reject comments) add `--as you`.

## Commands

```
tf projects                         # projects; ●N = N tasks waiting for the user
tf -p <project> ls [-a]             # board (-p can be omitted inside the project folder)
tf show T-12                        # full card + subtasks
tf new "title" -d "description" [--blocked-by T-3,T-4] [--base release/1.2]   # → Backlog, prints the id
tf todo T-12 [T-13 …]               # Backlog → ToDo (only when the user asks)
tf answer T-12 "text"               # the user's answer to the lead → In Progress
tf accept T-12                      # Review → Done / Failed (by the lead's outcome)
tf reject T-12 "what to fix"        # Review → ToDo
tf reopen T-12 [--to review|todo|backlog] [--note "…"]   # Done/Failed closed by mistake → back (default Review; only when the user asks)
tf pause T-12 [T-13 …]              # stop work, task → Backlog (only when the user asks)
tf mv T-12 <status> --note "…"      # other moves, e.g. impediment → in_progress after a fix
tf edit T-12 --desc "…" [--title "…"] [--model opus|sonnet|haiku] [--effort default|low|medium|high|xhigh|max] [--base <branch>]
                                    # edit a task (when the user asks); model/effort only in Backlog/ToDo; refused while its lead runs
tf note T-12 "…" / tf decide T-12 "…"   # add a line to History / Decisions
tf init <name> <path>               # new project
```

Statuses: backlog → todo → in_progress → (needs_input | impediment) → review → done | failed.
Pause: `tf pause` on a task whose lead is running only requests it; the lead stops at a safe point
(no tool call in flight), then the task goes to Backlog with a History line and keeps its session.
Without a running lead it moves to Backlog at once. Nothing on disk is reset. Resume = `tf todo`: the lead
continues its session and sees the pause in History. In the TUI: `z`.
A task blocked by another one starts only after the blocker is **done**. A failed blocker never unblocks it.

## Filing a task

Once the task is clear, write a description the lead can act on without this conversation:
- **goal**: what to get and why;
- **context**: files, links, findings from the discussion;
- **decisions already made**, and the solution the user described, if they described one;
- **constraints**: what must not be touched, what is out of scope.

Don't write the acceptance criteria or the plan: the lead does that. Suggest `--blocked-by` when the
order matters. If one request is really several independent tasks, file them separately and say so.
After filing, reply with the id and one line per task. Move a task to ToDo only when the user says so.

## Reporting

For "what's going on": run `tf ls` and lead with what is waiting for the user (Needs input,
Impediment, Review), then the tasks in progress with their x/y. For a single task, run `tf show` and
summarize its status, what is done, what remains, and the key decisions. Don't paste the whole card.

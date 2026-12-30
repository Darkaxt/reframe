# A thread waits for a GitHub run or a gate job

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

The owner, 30 December 2026:

> It was stuck waiting for a github work to finish and it missed the wake up event. If the command had been scheduled inside reframe with a quick
> command like reframe:monitor(github_work_id), this wouldn't have happened. And that would be lighter than setting up the watchdog

> you should also update the row icon in the tree view (the green tick), to represent that it is actively waiting for a work

Original: none. Issue: #1060. What happened: a worker guessed when its run would end (three scheduled looks). Reframe told its opener after the first turn that it
had stopped without a report, and nothing of its later turns. The opener told the owner that a run was still going 20 minutes after it had failed.

## The design

**A wait is a scheduled task of one more kind**, not a second mechanism: a task folder with `wait_for` in its `automation.toml`. So it survives a restart,
resumes an ended thread, is held while its thread is paused, is listed with the tasks and can be deleted there, by code that exists. The look at the
target is one more thing a watch can run. The sign and the text are those of the wake-up a thread sets itself (display status `scheduled`, a clock).

## Requirements

- **M1 The tool.** `monitor` with `for` and optionally `then` (what to do with the result) and `tell_after` (minutes, 60 if left out). It answers at once with what
  is waited for and that the turn can end. When the target has ended, the thread gets one message: what it was, how it ended, how long it took, the link, and for
  a failure the failed jobs with their failed step; then the text of `then`. After that message is delivered, the wait is gone. What has already ended when the
  tool is called is told in its answer, and nothing is set up.
- **M2 Targets.** `github-run:OWNER/REPO#RUN_ID`; `github-checks:OWNER/REPO#PR` and `github-checks:OWNER/REPO@SHA` (ended when every check has ended; without any check yet it
  waits); `gate:TICKET` for a job of the Coordinator's gates. A run's or pull request's web address is taken too. A gate job is only read, and nothing of its command line is passed on.
- **M3 Delivery.** As a task's run: a working thread gets it when it can take it, an ended one is resumed, a paused one gets it after Continue. After a restart of Reframe the target is looked at
  at once, and a result that had not reached its thread is given again, once.
- **M4 Never silent.** A target that does not exist, or that this login may not read, is refused by the tool with the reason. When the looks fail five times in a row, or the target runs longer
  than `tell_after`, the thread is told once each and the wait goes on. A target that is gone later (404) ends the wait with a message that says so.
- **M5 Light.** One look a minute per target, however many threads wait for it; no process between the looks, no model turn. A failed look backs off as a watch does.
- **M6 A waiting thread has not stopped.** While it has a wait, or a one-time task of its own that is due within two hours, its opener gets no "stopped without a report", and `expect_report` stays open; after the turn that follows
  the wait everything is as before. It counts as at work for the limit of three workers, as it goes on by itself. Reframe does not end it as idle.
- **M7 The owner sees it.** `Waiting for the GitHub run "CI" of owner/repo, since 14:05` in the sidebar row's line, the tile, the chat view, the tooltip of the sign and the thread's properties. `Stop waiting` in the
  row's menu and in the tasks list ends a wait. `threads.json` and `list_threads` get `waitsFor` (text and since, or null); `read_thread` and the texts that name a thread's status say it as they say a pause.
- **M8 Every client.** Claude, ChatGPT and Gemini threads have the tool. Its description, and those of `schedule_task` and the server's instructions, name it as the way to wait for such work,
  in place of a loop in the background or a guessed time. The guide for threads, the skill `reframe-tasks` (one copy for Claude Code and ChatGPT, an identical one for Gemini), has a section on it and
  names 0.11.0.268 as the first version with the tool.
- **M9 Checked in the installed program** with a run that passes, one that fails, and a restart of Reframe in between.
- **M10 The sign.** The clock takes the place of the green tick, by shape and not by colour alone, in the sidebar, tile, strip of collapsed threads, a collapsed group and the chat view, for a wait, a one-time task of its own due
  within two hours, and a wake-up it set. Before it go a question, an error, work in progress and a pause. The tick is back only when nothing is waited for.
  A thread that has ended keeps the square of an ended one; the clock at the right of its row and the line under it say that it waits. Sidebar, tile and strip take the sign from one function.

**Ruling:** two hours for a one-time task. A look later today or tomorrow is a plan, and the thread is free meanwhile; the looks that went wrong were 8 to 22 minutes ahead. If it is wrong, a thread shows a tick although it looks again in three hours.

**Ruling:** background work of its own beside a wait shows the clock, as it always did beside a wake-up; the line and the tooltip name both. The turn is over then, so it is not the work in progress that goes before the clock.
If it is wrong, a thread that also runs something shows a clock in place of the sign of background work.

**Ruling:** what is queued, kept or saved for a wait belongs to the wait as it was set up (its task and `updated_at`). Setting it up again, ending it or an answer at once makes the older result or note void.

**Ruling:** a check is its check suite and its name. Only a repeat in the same suite counts as a retry; a run that was started anew is a check of its own, and one that was cancelled before is told as such.

**Ruling:** `tell_after` is 60 minutes. It only tells, and the thread can set it.

## Where it applies

| Place | |
|---|---|
| Tool server for Claude, ChatGPT and Gemini threads; its instructions and the text of `schedule_task` | M1, M8 |
| Sidebar row, search result, collapsed group, tile, strip of collapsed threads, chat view and its strip of threads at work, every window | M7, M10 |
| Tasks dialog, the row's menu, the chat view's list of scheduled things | M7: listed as a wait, can be ended |
| Properties, `threads.json`, `list_threads`, `read_thread`, the notices about another thread, the list of threads that share a name, the workers in a refused delivery | M7 |
| Reports to the opener, `expect_report`, the limit of three workers, ending idle threads | M6 |
| Move to a new client, a restart, Pause and Continue, deleting or archiving the thread | as for a task; checked |
| `schedule_task` with a watch | Stays: for what changes again and again. A wait ends once |
| A command of the thread's own in the background | Not a target: the client itself wakes the thread at its end; one that stands still is #916 |
| Notifications | Not applicable: the thread is told, and its next stop notifies as every stop does |
| Coordinator's own window | Not applicable: another program; it already lists its jobs |

## Checked by

- The function: the forms of `for`, each end of a run, checks and a gate job, the texts; names from GitHub on one line and cut.
- The shell, with a look that is given its answers: ended before the first look, one target for two threads, five failures, `tell_after`, gone, a restart before and after the result, paused, ended, deleted.
- Reports: no notice while it waits, the report after it; the same for the one-time task; the worker limit.
- The sign in each place in CI's pictures, looked at before the audit.
- In the installed version: M9.

**Review focus:** a result that is lost or told twice around a restart; a wait whose thread is deleted; a wait nobody ends; a thread that never shows as finished again; text from GitHub that looks like an instruction.

# Stage tracking: plan

Requirements are in [the specification](stage-tracking-spec.md). Status is in the milestone "Stage tracking".

| Stage | Requirements | Outcome |
|---|---|---|
| S1 Tool and recall | R1, R2, R3, R4, R5, R7, R8, R10 | A thread keeps its stage with one tool and has it back after a compaction or handover |
| S2 Reminder | R6 | A thread that committed without updating is asked once |
| S3 Panel | R9 | The owner sees where every project stands |

## S1 Tool and recall

- `rust/reframe-host/src/stage.rs`: the tool. `stage/body.rs`: reading and replacing the section and checkboxes.
  `stage/record.rs`: the stage record and its outbox. `stage/guard.rs`: the public repository check.
- `threads.rs` lists and calls the tool. It is 77 bytes under the size limit, so move the inbox tool (`inbox_tool`,
  `read_message`) to a module first, as a commit of its own.
- GitHub through `gh`, with the bounded runner in `audit.rs` (`open_issues`, `drain`) moved to a shared module.
- Claude and GPT threads: `spawn_plan.rs` adds a `SessionStart` hook with matcher `compact`. Claude Code runs only
  `command` and `mcp_tool` hooks on that event and skips an `http` one, so it is a command: the host's executable posts
  the event to the hook server and prints the answer, `additionalContext`. The event must not reach the shell as agy's `SessionStart` does.
- Gemini threads: `agyhook.rs` passes the host's answer to `PreInvocation` on as an `injectSteps` message. agy reports no
  compaction in its hooks, but its transcript (`transcriptPath`) gets a line with `type` `CHECKPOINT` and `source`
  `SYSTEM` at each one: in a real conversation all 39 cut the context from about 510,000 tokens to 21,000-43,000. At a
  `PreInvocation`, look for one with a newer `step_index` than the last handled, in the end of the file only (it can be
  over 50 MB). Give the note also at the first model call after a start, which covers a line that is written late.
- An edit made during a write: GitHub has no conditional update for issues, but GraphQL `userContentEdits` lists each
  revision with its time, and `diff` holds its whole body. After writing, the revision before ours must be the body that
  was read. If it is not, apply our change to that revision and write again (at most 3 times, then say so).
- The outbox is sent at the next `update_stage` of any thread and when the host handles a `Stop`, off the hook's answer.

Produces for S2: the stage record with branch, commit and time of the last update, and `reminded`. For S3: the list of
tracked repositories and each stage's owner thread.

Evidence: Rust tests for the section, checkbox, guard and outbox rules; a fake `gh` for refusals, offline and public
repositories; hook fixtures for `compact`. Live, on a private test repository: one compaction each in a Claude, a GPT
and a Gemini thread, one handover, one update with the network off.

## S2 Reminder

- `hooks.rs` answers `Stop` with `additionalContext` (Claude, GPT); `agyhook.rs` with `decision: continue` (Gemini).
- `stop_hook_active` and the record's `reminded` each prevent a second one. The `Stop` that is answered is not passed on
  as the end of a turn, so no "done" notice and no subthread report comes from it.

Evidence: fixtures for each client; live, one reminder and then none; a reported subthread turn stays one report.

## S3 Panel

- A tab beside Overview in the WPF shell, fed by one `gh` query per tracked repository.
- Before it starts: read the notes given at real compactions in the pilot (the Agent Client's stages) and correct what
  the threads still had to look up.

Evidence: view model tests, visual tests, and a check against the issues of two repositories.

## Review focus

1. Someone edits the issue on GitHub while a thread updates it: their text stays.
2. A stage whose issue was closed, moved or deleted outside Reframe: the thread is told, and the note stops.
3. Two threads in one checkout, or a rebased branch: no false reminder, no wrong commit in the state.
4. A body with Windows line endings, no `## Current state`, or a code block that contains such a heading.
5. The app restarts with updates waiting: each is sent once.

## Rollout

Hooks and tools are set when a thread's client starts, so a running thread gets this at its next start. With S1's release
the `spec-gated-implementation` and `reframe-threads` skills name `update_stage`, with `gh` as the way without Reframe.
The Agent Client's stages are the pilot. S1 and S2 ship as soon as each is authorized; neither waits for other releases.

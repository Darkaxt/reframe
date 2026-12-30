# Stage tracking: specification

GitHub Issues hold the status of every plan. Reframe makes them easy for a thread to keep current and hard to forget:
it writes what it already knows, gives a thread its stage back after a compaction, and shows the owner where each
project stands. Status and progress live in the milestone "Stage tracking", not in this file.

## Terms

- **Stage issue:** a GitHub issue labelled `stage`, in the milestone of its plan. Its body holds the objective and one
  checkbox per acceptance criterion.
- **Criterion:** every checkbox of the body, under any heading. Its id is the one it starts with (`R4.2`, `AC-3`); one
  without gets its position (`#2`).
- **Current state:** the `## Current state` section of that body.
- **Owner thread:** the one thread that updates a stage issue.
- **Stage record:** Reframe's local copy, one file per thread in the profile.

## Requirements

**R1. The issue is the only record.**
- R1.1 Everything needed to continue a stage from another machine or client is in the issue. The stage record is a
  cache and an outbox, and can be rebuilt from the issue.
- R1.2 The format is plain Markdown that a person or an agent outside Reframe can read and edit with `gh`. An edit made
  outside Reframe is kept: Reframe replaces only the `## Current state` section and the checkboxes it is told to tick.
  An edit that lands while Reframe writes may be overwritten for a moment, but is found and put back by the same call.

**R2. One tool, `update_stage`, for every thread that has Reframe's thread tools (Claude, GPT, Gemini).**
- R2.1 It takes a stage issue (`owner/repo#number`, or a number with the repository's folder) once; later calls use the
  thread's current stage.
- R2.2 The thread gives only what Reframe cannot know, all optional: `next`, `remaining`, `done`, `waiting_for`,
  `decision` (with its reason), `met` (criterion ids, each with its evidence), `status` (`active`, `blocked`, `done`).
- R2.3 Given fields replace their old value; fields not given stay. Decisions and evidence are added as comments.
- R2.4 With no fields it returns the stage as R4 describes, read from GitHub.
- R2.5 `status` keeps the labels: `active` sets `stage:active`, `blocked` sets `stage:blocked` and needs
  `waiting_for`, `done` closes the issue. `done` is refused while a criterion is unticked, and names it.
- R2.6 A second `stage:active` issue in the same milestone is refused, naming the active one.
- R2.7 The answer says what was written, or why nothing was, in a form the thread can act on.

**R3. Reframe adds the facts it has.** At each update: branch, short commit and the time; the CI result of that commit
when GitHub has one; the last audit verdict of the originating checkout, with the commit it was given for, when that
commit is the queued one or an ancestor of it; the thread's scheduled task that names the issue. Branch and commit are
observed together from the checkout when the update is made, and a queued update keeps its originating checkout locally
so replay never substitutes another checkout's facts. A fact that cannot be read or tied to the queued commit is left
out, never guessed. Reading them never fails the update.

**R4. A compaction gives the stage back.**
- R4.1 Before its first model call after a compaction, a thread with an open stage gets a note with the issue's link and
  title, the current state, the unticked criteria and the last three decisions. In a Gemini thread the note
  comes with the second call: agy runs its hook before it compacts, and none between that and the first call.
- R4.2 The note is at most 2,000 characters. What is cut is said to be cut, with the link. The next action, the unticked
  criteria and the decisions each keep their room: a long field never pushes out the others.
- R4.3 It says that commits newer than the update exist, when they do.
- R4.4 It is made from local data only, so a slow or missing network never delays a thread. Hook time under 300 ms.
- R4.5 A thread without a stage gets nothing.

**R5. Handover.** A thread that names a stage another thread owns gets the stage (R2.4) and is told who owns it. It
becomes the owner with `take_over: true`, or without it when the owner thread no longer exists. The former owner's next
update is refused and says who has the stage.

**R6. One reminder.** When a thread ends its turn and its stage's branch has commits newer than its last update, it is
asked once to update the stage. It is not asked again until it has updated and committed again. Its turn is not
reported as finished until it stops for good. Nothing else blocks a thread. Only a commit the thread made with a command
of its own counts, and a commit two threads may have made counts for neither; a turn that was cancelled or failed gets
none.

**R7. Offline.** When GitHub cannot be reached the update is kept in the stage record and the tool says so. It is sent
at the next chance, in order and once, without the thread. A later update of the same field replaces the waiting one.
Every criterion an update ticks is recorded with its text when queued (named or positional); on replay, a criterion
whose text changed or was not recorded is refused rather than ticked, and `done` is refused while any open criterion
remains. Reordering, whitespace changes, and the tick itself are allowed.

**R8. Public repositories.** Before writing to a public repository the text is checked for local paths, e-mail
addresses, credentials and names of other threads. A name the issue or the repository already shows is not private. A
hit refuses the update and names the field, not the value; a fact Reframe adds is left out instead. In a public
repository the owner thread's name is never written. Decisions are read back only from people who can write to the
repository, as the note goes into a thread's context.

**R9. Panel.** Per project: the active stage with its next action and owner thread, what is blocked and on what, open
bugs, and active stages without an update for 3 days. A row opens the issue or the thread. It reads GitHub only while it
is shown, at most every 5 minutes, and says how old its data is.

**R10. Cost.** No model turn is started, except the continuation in R6. The tool's description is at most 1,200
characters, as every thread carries it. No new process or service stays running, and a thread that tracks nothing
costs nothing beyond one short hook call at a compaction.

## Not included

A tracker of our own, a local-only mode, other forges, editing plans or criteria, and changes made on behalf of a thread
that did not ask for them.

# Who did the work

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

The owner, 28 December 2026:

> Not good enough, the manager thread still keeps taking on work without aparent justification. And it should only happen as a last fallback level

A manager plans, checks, merges and releases; workers and service threads write the code. The rule is in the manager skill.
This feature adds what only Reframe can see: which thread committed what. Original: none. Stage: issue #867 (M1 to M7).

## What can be known

Reframe sees every shell command of a Claude, ChatGPT or Gemini thread before it runs, and git writes each move of a
checkout's HEAD to `logs/HEAD` with the old commit, the new one, the time and the operation. Joined, they tell **which thread
committed**. They do not tell who typed a line: a thread may commit what another left uncommitted. Every text says "committed
by". The edit tools' hooks are no basis: in the day this was measured, the manager made 518 shell calls and no edit call.

## Requirements

**The record**

- **W1** Each new commit made while a thread's command ran in that checkout is added once to `<profile>/commits.jsonl`: time,
  repository, checkout, commit, parents, operation (commit, merge, amend, cherry-pick, rebase, squash), the commit it
  replaces, patch id, thread, its name, role, opener, provider and conversation, whether an inner agent ran the command,
  and added and deleted lines per class. Thread, role and opener are copied in at that moment, so the record outlives the thread.
- **W2** A commit counts for a thread only when its command named the checkout, or ran in it, and was running at that time.
  With two threads that fit, the one whose command names a git operation that commits there (commit, merge, pull, cherry-pick,
  rebase, revert, am; in the checkout it runs in, not in every one the command names) made it, when no other's does: a command that only waits or reads in the checkout must not hide who committed. Otherwise all are
  stored as candidates and the commit is "not known". It is also not known when made outside Reframe. Nothing is ever taken from commit names, authors or messages.
- **W3** Own lines: for a commit its diff; for a merge only what differs from the automatic merge (`--remerge-diff`); for an
  amend the difference from the commit it replaces; none for a fast-forward. A cherry-pick or rebase is a copy and
  keeps the thread of its source: a commit with the same change that this repository has. Several by different threads are not
  known, unless git names the one (`cherry-pick -x`, the branch a rebase left). A squash merge is marked as such and counts for nobody as own work.
- **W4** Classes, the first that fits: excluded as in the size report; tests as there; text (`.md`, `.txt`, `.rst`, `.adoc`,
  licence, notice, changelog); version (every changed line differs only in a version number); else product, scripts and build
  files included. A repository can say otherwise with the git attribute `reframe-class`.
- **W5** Nothing waits for it: no hook is held for git, no new process or timer runs. Git is asked once per new commit in the
  background. The record holds no message text, prompt or path of a changed file. Entries older than 180 days are not used, and
  leave the file within a week of the next commit. Two hosts
  of one profile may append at the same time.

**The note to a manager** (M1 to M4)

- **W6** When a manager's own commit has own lines of class product or tests, it gets one short note at its next hook that can
  carry one; ready only after it stopped, it is kept, also when the host ends, and comes with the thread's next prompt. No turn
  is started for it. It tells the commit, the files and lines, the rule in the words of the manager
  skill's section "Check yourself", and what to do: hand the rest over, or give the owner the `Own work:` line if one of the
  two reasons holds. It says that nothing is to be done when that line was already given.
- **W7** Once per piece of work: one note per manager, repository and branch until a day has passed without such a commit.
- **W8** No note for clean merges, resolved conflicts of up to 20 own lines, text, version numbers, copies, commits that are not known,
  or for any other role. The note does not mention the 20 lines, so it is not read as an allowance.
- **W9** The note never blocks, delays or changes a command.

**Who sees it** (M5, M6)

- **W10** `request_audit` with a repository folder adds to the brief, after the size report: per commit of the range the thread and
  role that committed it, every one by name, its operation and own lines per class; totals per role; the number of commits not known. A copy names
  its source. A deferred or pending audit gets it when it runs.
- **W11** `thread_facts` gives a manager its own share: product and test lines it committed itself and those its workers and service
  threads committed, over the last 7 days.
- **W12** The manager's row in the sidebar says the same in its tooltip and to a screen reader: "Committed itself in 7 days: 74
  lines of code, 32 of tests; its workers: 8,077 and 3,415". Nothing is shown when neither has any. It is words, no colour.

## Where it applies

| Place | |
|---|---|
| Claude and ChatGPT threads (Bash, PowerShell, Monitor) | W1, W6 |
| Gemini threads (`run_command`) | W1; W6 through the note before its next model call |
| Inner agents of a thread | count for the thread, marked |
| Several worktrees of one repository | one repository, each checkout its own log |
| Threads in WSL | not applicable: their hooks and git folders are not read by the Windows host, as with stage tracking |
| A merge on GitHub (`gh pr merge`) | leaves no local entry; its merge commit is "not known" and has no own lines |
| Audit brief: launch, wake, deferred, pending | W10 |
| `thread_facts` tool and the facts after a compaction | W11: the tool; the note after a compaction stays as it is |
| Sidebar row, in every window | W12 |

## Parts

1. **Host, record and note** (`rust/reframe-host`, new module `commits/`): W1 to W9.
2. **Host, readers:** W10, W11, and `commits.share { }` for the window: per manager `{ id, own: { product, tests }, others: {
   product, tests } }`, lines added plus deleted, last 7 days. Uses part 1's reader `commits::read(profile)`.
3. **Window:** W12, asked when the overview of threads is refreshed after a commit event or once an hour while a window shows.

Parts 1 and 2 go to one worker, as they share the record; part 3 to another against the interface above.

## Review focus

- Two threads commit in the same checkout in the same second.
- A long command that commits, builds and commits again; a command still running when the thread stops.
- A worktree removed right after its commit.
- A commit of 5,000 files, or of one file of 100 MB.
- A thread deleted before the audit.

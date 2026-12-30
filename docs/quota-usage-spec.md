# Quota use per hour, model and thread (Overview)

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

The owner's request: "Could we expand the overview tab to keep track of quota usage per model/thread per hour?" It
followed the question what had used most of a weekly quota in one day, which the Overview could not answer.

Status is in the GitHub issue, not here.

## Why not the existing index

`overview.rs` reads once a day, waits while any session is busy, keeps no tokens, skips helper agents, and counts a
transcript anew when it got shorter, which a compaction's move to `history/history.jsonl` does. It stays as it is; token
use gets a ledger of its own.

## Requirements

**The ledger (host)**

- **U1** Per UTC hour, thread and model: requests, new input, cached input, cache writes (5 minutes and 1 hour apart) and
  output tokens. A request counts once, however many lines it takes (the last line of a message id has its figures).
- **U2** Claude and ChatGPT threads: from the transcript, its moved `history/history.jsonl` and every transcript under
  `<session id>/subagents/` (counted for the thread they belong to). `<synthetic>` models are left out. A conversation counts once wherever its files are: a thread
  moved to another folder keeps one set of figures, and what a fork copied from its original is not counted again. The mark on a copied
  line (`forkedFrom`) tells it; forks Reframe made before .264 have none, so their copied requests of the last 8 days count twice in the first reading.
- **U3** Gemini threads: from agy's conversation database `<agy home>/conversations/<conversation id>.db`, opened read only.
  `steps.metadata` is a protobuf: field 1.1 is the time (unix seconds); field 9 the request's use: 9.1 the model's number, 9.2
  new input, 9.3 output, 9.5 cached input. The model's name is field 1.19 of `gen_metadata.data` (its number: 1.4.1). A step without
  field 9 is no request. Windows' own `winsqlite3.dll` reads it; no new dependency.
- **U4** Nothing is counted twice or lost when a transcript is moved to the history, rewritten or read again. A file is
  read backwards from its end, only as far as the start of the last hour read before, and those hours are replaced. A compaction leaves some
  old lines in the transcript, so one old line does not end the reading; what was moved is looked for in the history too. A file that changed
  in another way than by growing is read again over the first reading's range.
  A file put in place of the old one is another file and is read again whole; a figure edited in place in the middle of a file that
  also grows is not seen, as nothing writes a transcript that way.
- **U5** A thread's use is read when it stops working and when its process ends, so a thread deleted afterwards keeps
  its figures and its name: ending a thread counts as stopping, and a deletion first has its last use read (`overview.capture`, at most 10 seconds;
  the deletion then goes on). Everything else is brought up to date when the page asks. No polling, no watcher.
  A deletion of several reads four at a time and at most 60 seconds in all; once one is not answered in 10 seconds, no more are
  asked for and the deletion goes on.
- **U6** The first time, the last 8 days are read in the background at background priority; the answer says so meanwhile. 35 days
  are kept, in one file in the profile, written whole through a temporary file. Two hosts at once never lose each
  other's figures: no clock decides between two readings. A host writes a file's figures only when the record still holds the reading its own
  scan began from; otherwise it reads that file again from what the record holds now, and only then says it is saved. When the file is gone by
  then, the reading that saw its later state (the file's own time, then its size) counts. A host writes only what it read itself since its last
  good write, never old figures it still holds in memory. A failed write is tried again after a minute, whoever asked for it, and nothing read is
  dropped meanwhile. A damaged file is started again, not an error; one that cannot be
  read just now is not taken for damaged.
  A thread's name is as new as the thread list it was read from (the time in the list itself). The record belongs to the host's own profile
  for as long as the host runs: other homes keep what is not written yet, and another cache path does not move it.
- **U7** The quota's own readings are kept: each change of a window's used share, with its time and reset, for 35 days, in the
  store the readings are already in (`usage.rs`). A reset is a reset time more than an
  hour later, or a use that fell by 2 points or more to less than half: idle threads repeat old readings, so a small fall is no reset. Within
  a window the highest reading counts, and a reading of an earlier window (its reset more than an hour before the known one) is passed over.
- **U8** No prompt text, no account identity, no paths: the file's keys are the conversation's and the helper's ids.

**The estimate**

- **U9** A provider reports only the total used of a window. Each request gets a cost in units (tokens weighted by the
  provider's published price ratios, per model); a window's used share divided by all units in that window gives the share per unit. The
  figure is called an estimate wherever it is shown. A model without a known price counts as its provider's regular
  top model, and the answer names it.
- **U10** Without a reading for a window there is no percentage, only tokens. Never a zero or a guess. Use after a window's end and before the
  next one's start has none either. A figure that covers only a part of its hours says so ("at least 12%"), rounded down, and
  "more than 0%" below one percent.

**The page (WPF)**

- **U11** A card "Quota use" at the top of the Overview, above the activity calendar: provider (ChatGPT, Claude, Gemini),
  range (24 hours, 7 days, this week's window from its exact start) and rows by thread or by model.
- **U12** One row per thread or model, largest first, the first ten and then "Other"; one column per hour (7 days and the
  window: per hour still, scrolled sideways, opened at the newest). A first row "All". A cell is darker the more was used; it is one
  accent scale for the whole card, "All" included (the same use has the same shade), so it reads without colour vision. At the right of each row its share of the weekly quota ("16%") and its share of the total.
- **U13** A cell's tooltip and screen reader text: the row, the hour in local time, the estimated share of the quota, requests, new,
  cached and written tokens. A thread's row names its model or models; a model's row how many threads used it.
- **U14** A row of a thread that is open shows it when clicked, as the thread cards do; a deleted one says so.
- **U15** Resets inside the range are marked on the hours by a line and a word, not by colour alone.
- **U16** Empty, still reading, no reading of the quota, and a host without the method each say so in words.

## Where it applies

| Place | |
| --- | --- |
| Overview page | U11 to U16 |
| Claude, ChatGPT, Gemini threads; helper agents; scheduled runs, workers, auditors | U2, U3, U5 (all are threads or their agents) |
| Observers (a second window) | the method answers them too |
| Threads in WSL | their transcripts are in the distribution's home and the existing Overview does not read them; left out where the host cannot reach the file, and the card then says that WSL threads are missing |
| Quota panel in the sidebar | unchanged: it shows what is left, not who used it |
| Use outside Reframe (Codex app, claude.ai) | not in any transcript here. It raises the reading, so the estimate spreads it over the threads; the card's note says so |

## Interface

`overview` becomes version 2 with one more method; the others do not change.

`overview.usage { hours }` (1 to 840; default 24), observers too:

```json
{ "from": 1798416000, "to": 1798502400, "filling": false, "updatedAt": 1798494029, "missing": ["wsl"],
  "providers": [ { "id": "openai",
    "window": { "start": 1798417165, "reset": 1799021965, "used": 61.0, "at": 1798494029 },
    "resets": [1798417165],
    "unknownModels": [],
    "threads": { "<thread key>": { "name": "…", "sessionId": "…", "gone": false } },
    "cells": [ { "hour": 1798416000, "thread": "<thread key>", "model": "gpt-6.3-astra", "requests": 12, "input": 1, "cached": 1,
                 "written": 1, "output": 1, "units": 1.0, "percent": 0.4, "since": 1798417165 } ] } ] }
```

Times are unix seconds; `hour` is the hour's start in UTC. `from` is the start of an hour. `id` is `openai`, `claude` or `gemini`.
`window` is the weekly one, null without a reading. `percent` is the share of the weekly quota of the window the hour is in, null when unknown.
An hour with a reset in it gives the cells after and before the reset apart (two cells of one hour, thread and model may occur; the page adds them, except in "this week", which leaves out what is before the
window's start). `since` is where the cell's part of the hour starts, left out when that is the hour itself. A window's end divides an hour in the same
way, but only a start is listed in `resets`.

`overview.capture { sessionId }` (not for observers) reads that conversation's use now and answers `{ "saved": true }` once it is written; the host goes on
meanwhile.

`sessionId` is what the page's "show this thread" uses today (the client's own conversation id).

## Plan

One stage. Two parts that share only the interface above:

1. **Host:** `reframe-transcripts` (the ledger, its reading and the estimate), `reframe-host` (the method, U5's triggers, the
   name of a thread), `reframe-services/src/usage.rs` (U7), `docs/ptyhost-protocol.md`.
2. **Shell:** parsing and layout in `Reframe.Shell.Core`, the card in `Reframe.Shell`, the capture fixture and pictures.

Evidence: tests for U1 to U10 on synthetic files (among them: a move to the history between two reads, a message over several lines, an agent's
transcript, a reset inside an hour, two writers); shell tests for U11 to U16; the CI pictures; after the installation, the page's figures against an
independent count of the same day.

## Review focus

- A thread compacts while its transcript is read: nothing twice, nothing missing.
- 1 GB of history and 200 transcripts: the page opens at once and fills in; the host's own work does not wait.
- A thread deleted a minute after it finished: still listed, by name.
- The first hours after a reset, with a used share of 0 or 1%: no absurd percentages.
- 40 threads over 7 days: the card stays readable and quick.

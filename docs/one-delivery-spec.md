# One delivery at a time

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

The owner, 30 December 2026:

> Why are you implementing several versions at the same time, this is not how you normally work

> make sure this doesn't happen again, Claude is prioritizing burning tokens over the actual work

The written rule (one stage in progress, a free worker place is no reason to start the next) did not stop it. So Reframe checks it where
work is handed over. Original: none. Issue: #1028.

A **delivery** is what gets released as one: a stage, a bug fix or a release. Its **owner** is the thread that hands the work out, a
manager or a service thread. Parts, tests and audit fixes belong to the delivery they are for, whatever issue number they have.
Two apps that get the same change but are released separately are two deliveries.

## Requirements

- **D1** `request_worker` needs `delivers`: `owner/repo#number`, `#number` with the repository of `folder` (else of the thread's folder),
  or a short release name of one line where there is no GitHub repository. The same delivery written in two of these ways is one.
- **D2** The first worker for a delivery opens it for that owner. While it is open, a request for another one is refused, before the quota
  is read and before anything is opened. The refusal names the open delivery, since when it is open, its workers with their state, what
  is left (the unticked criteria of its issue, when they can be read in a few seconds, else nothing is said of them), and the ways
  on: name the open delivery when this is a part of it; end it; or an exception of D5.
- **D3** It stays open when its workers stop, end or are deleted, and over a restart of Reframe or of the host. A request that Reframe refuses
  before the thread is made, or whose message reaches no thread, neither opens nor ends one; a start that is not confirmed does. Nothing is
  recorded before the request is accepted. The next request of the same thread waits a few seconds for that; if it is still open then, the
  answer is to ask again in a moment. After a minute it holds nothing up: Reframe was stopped, and nothing has changed.
  Nor does one that Reframe was done with and could not record (D11).
- **D4** It ends when its issue is closed, which is looked up only when another one is asked for; or by the owner's word in that same
  request: `previous: "released: <version or commit>"` or `"parked: <reason>"`. One without a text after the colon is refused. With more than one
  delivery open (D5), `previous` takes one line for each, starting with its name: `"owner/repo#12 released: <version or commit>"`; a refusal
  lists all that are still open and the lines to send, which name theirs whenever more than one was in the way. The lines with a name count
  first, then the issues that are closed, then a line without a name if one delivery remains. A refusal records no closed issue either. When GitHub
  does not answer, the issue counts as open and the refusal says that it could not be read. No timer and no polling.
- **D5** Two exceptions, `beside`:
  - `"owner: <his words>"`: both deliveries are open then.
  - `"repair: <the released version and what is broken in it>"`: the repair goes first. Until it has ended, new work for the older
    delivery is refused as in D2; the workers that it has go on.
- **D6** The user is shown every line of `previous` and `beside`, once, as a notification that names the thread and both deliveries, and the
  thread's click target is that thread. A line that turned out not to be needed is shown as not used, with the delivery it named. All of it is
  shown once the thread is made or the message is accepted. The worker's row says what it delivers, beside why its provider was chosen.
- **D7** `open_thread` with reason `service` needs `delivers` and is checked the same way. With reason `owner` it is optional, and checked when given.
  A reviewer hands over no implementation: no check, `delivers` is not taken.
- **D8** `message_thread` to a worker of the sender: a worker belongs to the delivery it was opened for. Once that has ended, or while a repair goes
  first, a message to it is refused, unless `expect_report` is false (a closing word), or `delivers` names a delivery that D2 lets pass; the
  worker belongs to that one from then on. While its delivery is open, a `delivers` that names another one is checked by D2 like a new worker. Messages to
  anyone else, and all answers, pass as today.
- **D9** Service threads are owners like managers, each for itself: a manager's open delivery does not limit its service threads, nor theirs it.
- **D10** Workers opened before this version have no delivery. They work on, and messages to them pass, without the wait of D3. They open none.
- **D11** A record that cannot be read or written refuses nothing: the request goes on and its answer says that the delivery was not recorded.
  Whether it can be written is looked at before a request is refused by it. If writing it fails after that, the thread that asked is told, and
  the host too, by a named event of Windows that needs no disk: the host makes it before it sends the request and keeps it until that is
  settled, the shell signals it. The next request is then judged by the record as it is, with a warning.
  One damaged line does not lose the others.
- **D12** The text above every worker's brief also says: "Fix only what the task names. Report any other fault you find with file, line and how
  it fails, and leave it alone." The owner, 30 December 2026: "workers shouldn't have the power to misslead the manager, all potential issues
  should be handled to the auditor and it will decide between blockers or deferrals".

## Where it applies

| Place | |
|---|---|
| `request_worker`, `open_thread`, `message_thread` of Claude, ChatGPT and Gemini threads | D1 to D8; one tool server for all of them (`threads.rs`) |
| `wake_thread` | D8: it is `message_thread` with `wake: true`, carries a message and takes the same parameters |
| Broadcasts, the message box and the terminal, New session | Not applicable: the user himself |
| Scheduled tasks, `new_chat` runs included | Not applicable: a plan that the user or the thread set up; the run is no worker and can open none |
| The clients' own inner agents | Not applicable: they do short lookups by the delegation standard, and Reframe does not open them |
| `request_audit` | Not applicable: an audit is part of the delivery it checks |

## Built from

- `rust/reframe-host/src/delivery.rs`: one pure function that decides from the record, the owner, the request and the state of the open issue.
  `worker.rs` and `threads.rs` call it. Issue names, the repository of a folder and `gh` calls come from `stage/`. It sends what changes
  (opened, ended, exception, worker given to another delivery) with the request, under an id of its own, and writes nothing.
- The record `<profile>/deliveries.jsonl`: append only, one line per request with all its events, read whole, last word wins. Only the shell writes
  it: the events once the thread is made or the message accepted, or the id without events when it refused the request. By the id the host
  sees that its last request is settled. A worker that is opened needs no event: its thread carries its delivery.
- The shell gets the worker's delivery with the request that opens it (as `why`), and D6's line by the same post.

## Checked by

- The function: each of D2 to D5 and D8 to D11, with two owners and a restart (the record read anew).
- The tools through their JSON-RPC calls: refused, a part accepted, `previous`, both exceptions, a reviewer, a worker's message.
- The shell: the row's text and the notification's.
- In the installed version: a second delivery is refused, a part of the open one is accepted, and the second is accepted after the first has ended.

**Review focus:** a manager that is locked out for good (GitHub down, no repository, a damaged record); a refusal of an audit fix that has an issue
of its own; the same delivery written in two ways; a closing word to a finished worker.

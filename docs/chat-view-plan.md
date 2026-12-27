# Chat view: plan

Requirements are in [the specification](chat-view-spec.md), the original's features in [the parity list](chat-view-parity.md).
Status is in the issues of the milestones "Chat view". The Agent Client's rows are in its own milestones.

| Part | Issues | Outcome |
|---|---|---|
| 1 Reading | #500 to #506 | Code, prose, the running turn, drafts, tasks and failures read like a finished product |
| 2 Search | #507 to #509, #516 | Find anything said, before compactions too, move to it, and quote it with a way back |
| 3 Change review | #510, #511 | See what changed in the repository and send comments back |
| 4 Writing and sending | #704, #512 | The message box: menus, stash, links, paste, send choices |
| 5 Media, preferences, focus and speech | #713 | Previews, diagrams, reading settings, keyboard areas, speech |

Part 1 is one release. Its stages are built in this order, in one branch, and validated together: they share the same rows.

| Stage | Requirements | Files |
|---|---|---|
| S0 Baseline and moves | R4.7 (before), R8, R9 | `ChatTimingTests`; `ChatView.Paging.cs`, `MainWindow.Layout.Resize.cs`, `ShellController.Tasks.Batch.cs`; `reframe-services` |
| S1 Core | R1.1, R1.4, R2, R3.8, R4.2, R5, R6.1, R6.5, R7.2 | `Reframe.Shell.Core`: `MarkdownLite`, `CodeColors`, `TranscriptReader`, `TranscriptModel`, `ChatDrafts`, `Checklist`, `ChatError`, `LocalFile` |
| S2 Rows | R3.1, R3.2, R3.6, R3.7, R3.8, R4, R6.4 | `ChatView.Turns.cs`, `ShellController.Fork.cs` |
| S3 Rendering | R1, R2, R3.3 | `ChatView.Markdown.cs`, `ChatView.Code.cs`, `ChatView.Links.cs` |
| S4 Box and cards | R5, R6, R7, R3.4 | `ChatView.Composer.cs`, `ChatView.Cards.cs`, `ShellController.Chat.cs`, `spawn_plan`, settings |
| S5 Pictures and time | R3.4, R3.5, R4.7 (after) | capture fixture "chat", `ChatTimingTests` |

## Design

- **Identity.** The model gives every item a key: the line's id and the block's place in it, or for a line without an id its place
  in what was read; a key met twice gets a suffix. A line that comes again under its id replaces its items in place, results
  kept. Gemini's step numbers are ids of the same kind. The reader keeps a fingerprint of the bytes before its offset, and when
  they changed it reads again from the start.
- **Rows.** A turn keeps a list of rows (key, content signature, element). A redraw compares keys: same key and signature keeps the
  element, a changed signature replaces that one, new and gone keys are inserted and removed. A group is a row whose calls are
  rows again, compared the same way while it is open: only its label changes when a call is added or ends.
- **The end of a turn.** Your next message moves the steps' elements, as they are, under "Worked for …". The fold starts closed,
  and open when something in it is selected or has the focus. Without a final answer the failed steps stay outside it. A
  closed fold lets go of its elements and builds them when opened.
- **Parser.** Lines to blocks to spans, blocks holding blocks. It stays a parser of our own: it must keep the text of
  anything it does not know. Nesting is limited to 32 levels, deeper text stays plain.
- **Code** sits in the answer's document as an embedded block: only so can it scroll sideways and hold buttons. The document's Copy
  command and "Add to chat" build their text from the blocks, so the code is not lost.
- **Colours** come from TextMateSharp 3.0.2 with its grammars: managed code only, no native library, VS Code's own grammars.
  A lexer of our own would be smaller, but wrong in strings, templates and embedded languages, and one more thing to maintain per language. The
  grammars load on first use, so a session without code pays nothing.
- **Drafts** have one owner, the controller, keyed by thread. A tile shows the draft and reports each edit; it holds nothing of its
  own, so closing one in any order loses nothing. An edit raises the draft's revision and marks it dirty: it is written
  half a second after the last key, and at most one second after the first unwritten one. One worker writes, in order, each file
  whole and then moved; a write for an older revision or a retired thread is dropped. Files of unknown threads go only after the
  state was loaded with success. The idle end and the deletion of finished runs ask this owner, not the tiles.
- **What a draft holds:** text, caret, the message set aside while you walk the sent ones, the files you added (by the button, a
  paste or a drop; forgotten when their path leaves the text), and the messages that wait for confirmation, each with its state.
- **Sending** returns *not written* (refused, or the connection was closed before the paste), *uncertain* (anything after the paste
  began) or *written*, on both routes. Confirmed is a separate event with one kind of proof: a user record in the transcript of the
  conversation it was sent to, with the same text (line ends and outer spaces aside) and a time not before the send. Records are matched
  oldest first to waiting messages oldest first, and a record that confirmed one is remembered by its id and confirms no other. A message
  taken while the session works has a record of its own kind (`queued_command`), read the same way. A session that turns busy only makes
  the view look at once: another prompt may have started it. Commands (`/`, `!`) are matched to the record the client writes for them;
  one without a record stays uncertain, which the card says. A message without its record after two minutes is uncertain. Nothing is
  sent twice by itself.
- **Failures of a send** are kept with the draft, so they outlive a dismissed card and a restart.
- **Checklist** is read from the whole joined transcript off the UI thread, then from what is added. Lines pass a byte filter for the
  tools' names or for the id of a call that still waits for its result; a change counts when its result came without an error.
  A read belongs to one conversation: another conversation, or a rewrite, starts a new one and an old read publishes nothing.
- **Files.** `LocalFile` sorts a path by its text alone (local, relative, network, device, WSL, web) before anything touches the
  disk. Existence, size and decoding run off the UI thread; pictures are decoded at the shown size, at most 40 MB of file.
- **Working time** is one text element that changes; the one-second timer runs only while the session works.

## Options not taken

- A virtualizing list for the rows: turns differ in height, and paging by turns exists. R4.7 measures whether it is needed.
- Drawing the chat in a web view: ruled out for this product.
- Colouring in the Rust host: a process hop for each block, for a result only the view needs.

## What was unproven

| Assumption | Outcome or probe |
|---|---|
| Pasting `! command` into Claude Code switches it to its shell mode | **Proven** on the installed client: the prompt shows "! for shell mode" and the command without its mark |
| The client writes a checklist as expected | **Partly wrong.** Current clients offer no list unless started with `CLAUDE_CODE_ENABLE_TODO_TOOLS`: hence R7.5. With it, `TaskCreate` and `TaskUpdate` and their results were recorded and are the fixtures. No saved thread holds a list, and Gemini's client has none |
| TextMateSharp is fast enough and small enough | S1, in CI: 2,000 lines of C# and TypeScript, one line of 20,000 characters, the first use, a chat without code (nothing loads), the package size |
| A selection keeps its text across an embedded block | S3, a WPF test before the rest of S3: by mouse and keyboard, both directions, after the colours came and after wrap changed; Copy and "Add to chat" share one function. If it fails, code becomes a paragraph of the document with its header above it |
| Thousands of unfinished marks | S1: time and text kept, for each mark |

## Tests of the risky parts

- **Drafts** (fake clock, held writes): typing without a pause, then a crash; two tiles closed in both orders; a send confirmed after
  a newer edit in the other window; Up with a hidden draft; fork; a run that exits with its chat never opened; archive and delete
  while a write waits. Each asserts the exact text that survives.
- **Sending:** refused before writing; closed after the paste; written but never taken; an equal message confirmed late; a newer draft;
  A loses its Enter and an unrelated B starts the session: A still waits; two equal messages wait and one record comes: one still waits;
  another conversation in the same thread; the same record read twice.
- **Rows**, from the file to the screen: the same id with new text; the end replaced at equal length; two lines without ids; a call
  added to and finished in a group of 400 while a sibling is selected; then an interruption and the next message.
- **Checklist:** a refused completion, a deletion, a new list, a subagent's list, a result in a later read, history moved between two
  reads; read in parts and at once give the same.
- **Files** (a recording adapter, no real network or launch): the paths of review focus 3, a relative path in a WSL thread, a missing
  added file, the same path only typed, a huge picture.

## Review focus

1. A turn of hundreds of steps while you select text in an earlier row of it.
2. Two tiles on the same thread in two windows, both with a draft; and a thread forked while a draft is in the box.
3. A file link to a script, a shortcut, a network path or a device name: nothing runs and nothing hangs.
4. Half-written Markdown: an open fence, a table without its separator, thousands of `*` or `[`.
5. The message was written but the connection closed before Enter: no "Try again", the text stays.

# Chat view: plan

Requirements are in [the specification](chat-view-spec.md), the original's features in [the parity list](chat-view-parity.md).
Status is in the issues of the milestones "Chat view".

| Part | Issues | Outcome |
|---|---|---|
| 1 Reading | #500 to #506 | Code, prose, the running turn, drafts, tasks and failures read like a finished product |
| 2 Search | #507 to #509 | Find anything said, before compactions too, and quote it with a way back |
| 3 Change review | #510, #511 | See what changed in the repository and send comments back |
| 4 The rest of t3code's chat | #704 | The parity list's remaining rows |

Part 1 is one release. Its stages are built in this order, in one branch, and validated together: they share the same rows.

| Stage | Requirements | Files |
|---|---|---|
| S0 Baseline and moves | R4.7 (before), R8, R9 | `ChatTimingTests`; `ChatView.Paging.cs`, `MainWindow.Layout.Resize.cs`, `ShellController.Tasks.Batch.cs`; `reframe-services` |
| S1 Core | R1.1, R1.4, R2, R4.2, R5, R6.1, R7.2 | `Reframe.Shell.Core`: `MarkdownLite`, `CodeColors`, `TranscriptModel`, `ChatDrafts`, `Checklist`, `ChatError`, `LocalLink` |
| S2 Rows | R3.1, R3.2, R4, R6.4 | `ChatView.Turns.cs` |
| S3 Rendering | R1, R2, R3.3 | `ChatView.Markdown.cs`, `ChatView.Code.cs`, `ChatView.Links.cs` |
| S4 Box and cards | R5, R6, R7, R3.4 | `ChatView.Composer.cs`, `ChatView.Cards.cs`, settings |
| S5 Pictures and time | R3.4, R3.5, R4.7 (after) | capture fixture "chat", `ChatTimingTests` |

## Design

- **Rows.** A turn keeps a list of rows (key, content signature, element). A redraw compares keys: same key and signature keeps the
  element, a changed signature replaces that one, new and gone keys are inserted and removed. A key is the item's id and its place
  in that line of the transcript, so a group that gains a call is still the same row. When the next message comes, the turn's steps
  move under "Worked for …" and are built again only when opened. This is what replaces drawing the whole last turn.
- **Parser.** Lines to blocks to spans, blocks holding blocks. It stays a parser of our own: it must keep the text of
  anything it does not know. Nesting is limited to 32 levels, deeper text stays plain.
- **Code** sits in the answer's document as an embedded block: only so can it scroll sideways and hold buttons. The document's Copy
  command and "Add to chat" build their text from the blocks, so the code is not lost.
- **Colours** come from TextMateSharp 3.0.2 with its grammars: managed code only, no native library, VS Code's own grammars.
  A lexer of our own would be smaller, but wrong in strings, templates and embedded languages, and one more thing to maintain per language. The
  grammars load on first use, so a session without code pays nothing.
- **Drafts** are one small file per thread under the profile, written whole and then moved, half a second after the last key and at
  once when the tile or Reframe closes. Files of threads that no longer exist go at the start.
- **Checklist** is read from the whole transcript off the UI thread, once, with a byte filter for its tools, then from what is added.
- **Working time** is one text element that changes; the one-second timer runs only while the session works.

## Options not taken

- A virtualizing list for the rows: turns differ in height, and paging by turns exists. R4.7 measures whether it is needed.
- Drawing the chat in a web view: ruled out for this product.
- Colouring in the Rust host: a process hop for each block, for a result only the view needs.

## Unproven, and what proves each

| Assumption | Probe |
|---|---|
| Pasting `! command` into Claude Code switches it to its shell mode | A throwaway thread before S4; if not, the button writes a request instead |
| TextMateSharp's managed engine is fast enough and small enough in the published app | A test that colours 2,000 lines of C# and TypeScript, and the package size in CI, in S1 |
| A selection keeps its text across an embedded block | A WPF test of the Copy text in S3 |
| The client writes "TaskCreate", "TaskUpdate" and "TodoWrite" as expected | Fixtures from the client's documented input; a throwaway thread's transcript before S1 closes |

## Review focus

1. A turn of hundreds of steps while you select text in an earlier row of it.
2. Two tiles on the same thread in two windows, both with a draft; and a thread forked while a draft is in the box.
3. A file link to a script, a shortcut, a network path or a device name: nothing runs and nothing hangs.
4. Half-written Markdown: an open fence, a table without its separator, thousands of `*` or `[`.
5. The message was written but the connection closed before Enter: no "Try again", the text stays.

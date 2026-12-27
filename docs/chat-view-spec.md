# Chat view, part 1 (Reading): specification

## Request

The owner's words:

- About our chat view beside t3code's: "ours feels very PoC".
- "we will start with the improvements tomorrow".
- On work inspired by another program: "when I say this, every feature that is left out should be justify as to why. And
  it should only do it if there is already a better feature in place".
- Standing: "Just work on making this program as lightweight as possible while keeping the features in place."

What t3code offers is listed in [the parity list](chat-view-parity.md). Part 1 is a **partial release**: it covers
reading a thread and keeping what you write. The list's "Missing" rows stay open in later parts.

## Constraints

- Native WPF and C#, no web view. The transcript the client writes is only read.
- Every client's thread keeps working: Claude, ChatGPT and Gemini transcripts.
- State is never told by colour alone: a word or an icon says it too.
- What works today stays: paging of long conversations, following the end, the timeline, "Add to chat", forks, images,
  the side column, recall with Up and Down.

## R1 Code blocks (#500)

- R1.1 A fenced block (backticks or tildes, any length, also inside lists and quotes, also unfinished) has a frame of its
  own with a header that names the file from the fence, else the language, else "text".
- R1.2 Copy gives the exact code without its final line break and says "Copied" for 1.2 seconds, or that it failed.
- R1.3 Each block has a wrap toggle. It starts as the setting "Wrap long code lines" says (on by default).
- R1.4 Code is coloured for the languages of the bundled grammars. Colouring runs off the UI thread; the plain code is
  shown at once. Colours are kept for at most 200 blocks or 10 MB. An unknown language, or code that cannot be coloured, stays plain.
  Grammars load when the first block needs them.
- R1.5 No button runs code. A finished shell block without control or invisible characters can be put in the message box
  as a `!` command, or as a request for clients without `!`. An unsent message in the box is kept.
- R1.6 A selection across a block copies, and is quoted, with that block's code in it.

## R2 Markdown (#501)

- R2.1 Bold, italic, both together and strikethrough, nested in each other and in links.
- R2.2 Quotes, nested, holding any block. GitHub's five alerts with their label.
- R2.3 Rules.
- R2.4 Nested bullet, numbered and task lists. Numbers are the author's start, then count up. Items hold paragraphs, code and quotes.
- R2.5 Six heading levels, also underlined ones.
- R2.6 Escapes, hard breaks, `<br>`, common entities, `<address>` links. A web link's menu opens it or copies its address.
- R2.7 Tables with alignment. A wide table scrolls sideways. A table copies as Markdown, CSV or HTML.
- R2.8 An image file on this computer is shown and enlarged on click. A web image is a link: nothing is fetched by itself.
- R2.9 `<details>` folds under its summary.
- R2.10 A link to a file or folder, and a path in inline code that exists, opens it. Relative paths start at the thread's
  folder. Its menu: open, show in folder, copy full path, copy relative path. Only documents, text, code and media open
  directly; anything Windows would run is shown in its folder instead. A missing one says so.
- R2.11 Anything else keeps its text.

## R3 Hierarchy (#502)

- R3.1 Thinking is one muted row, "Thinking" while it goes on and "Thought" after, with a short preview; it opens to its muted text.
- R3.2 Under your messages and final answers: time (with the day when not today, the full date in the tooltip), Copy with
  "Copied", and Fork. They show on hover and on keyboard focus, in space that is always there.
- R3.3 Your messages, code and the message box have surfaces of their own, each different from the conversation's.
- R3.4 The column is tried at 736 and 860 in one, two and four tiles, from captures, before the default changes. A setting
  offers Comfortable, Wide (1152) and Full.
- R3.5 Buttons, folds and cards are reached by Tab, work with Enter and Space, and have names for a screen reader.

## R4 The running turn (#503)

- R4.1 A new row or a result changes only its own row. Others keep their elements, so a selection in them survives.
- R4.2 Text that changes under the same id is shown.
- R4.3 Rows keep the transcript's order. Prose is the final answer only when no step follows it.
- R4.4 While the session works: "Working", the time since your message (`12s`, `3m 05s`, `1h 04m`) and the current step, updated
  once a second in place. It does not show while the session waits for you.
- R4.5 While the session is idle no per-second timer runs and nothing is drawn. New text still appears within five seconds, and
  at once when the session's state changes. Following the end and paging behave as before.
- R4.6 An interrupted turn says "Interrupted". A turn without any answer says so.
- R4.7 UI time is measured before and after on one turn of 400 steps. A new row then costs under 16 ms (median, CI runner) and less than before.

## R5 Unsent messages (#504)

- R5.1 The text, with the file paths in it, and the caret come back after closing the tile, ending the thread, a restart
  and a crash. A crash loses at most the last second.
- R5.2 A draft belongs to its thread, whatever window shows it, and never shows in another. Deleting a thread deletes its draft;
  archiving too.
- R5.3 When added files in a restored draft no longer exist, a line above the box says which.
- R5.4 The draft is cleared only once the message was accepted. A failed or uncertain send keeps it.
- R5.5 A thread with an unsent message has a mark in the list, with a tooltip.
- R5.6 Drafts stay on this computer, apart from the guard that keeps Reframe from typing over a prompt in the terminal.
  An unreadable draft file is left alone and does not stop the chat view.

## R6 Failures (#506)

- R6.1 A failed or uncertain send and a client's error (request, connection, sign-in, limit) show a card above the message box:
  what failed, what it affected, and the raw text on demand. Dismiss hides it until Reframe closes; the record stays in the conversation.
- R6.2 A usage limit is a warning, with the time it ends when the client gives it. Links in the message work.
- R6.3 The card offers only safe steps. "Try again" appears only when nothing was written. When the message may have
  arrived, it offers the terminal, not a second send.
- R6.4 A failed step shows an icon, the word "failed", its exit code when known and the first line of its error. A group with
  failed steps says how many. A turn that ends without a final answer still shows its failed steps, outside the fold.

## R7 Tasks and effort (#505)

- R7.1 A line above the message box shows done, total and the current step of the agent's checklist. It opens to every step
  with its state as icon and word, and the time it took when the transcript shows it. "All done" shows until your next message.
- R7.2 The list is each task's latest state by id, from the whole conversation, not from the loaded part. A new list replaces
  the old one. Deleted tasks are gone. Subagents' own lists do not count.
- R7.3 Model and effort are shown as text. A change the session has not applied yet shows both, marked "pending".
- R7.4 The model menu also sets the effort, from the levels the model has.

## R8 One rule for model variants (#329)

- R8.1 One Rust function and one list decide a variant's base model, for the spawn plan and the thread tools. `ModelCatalog` uses
  `ModelNames.Variant`. A test holds the C# words to the Rust list.

## R9 Structure (#596, #597, #598)

- R9.1 Paging, split-resize and batch delivery move to files of their own, unchanged, each in a commit of its own.
- R9.2 `ChatView.cs`, `MainWindow.Layout.cs` and `ShellController.Tasks.cs` end smaller than they were. No new file passes the size limits.

## Verified by

Unit tests for the parser, transcript, drafts, checklist, errors and variant rules; WPF tests that build the chat view on a
synthetic transcript; captures in CI of the chat in one, two and four tiles; the measurement of R4.7 in CI before and
after; and the installed app beside t3code's own pictures after the deployment.

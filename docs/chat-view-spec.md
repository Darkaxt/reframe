# Chat view, part 1 (Reading): specification

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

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
- R1.5 No button runs code. A shell block can be put in the message box as a `!` command, or as a request for clients without
  `!`: once the turn has ended, a closed block of one line that is not empty, without a continuation at its end and without
  control or invisible characters. A message already in the box is set aside whole, never joined with it, and Down gives it back.
- R1.6 A selection across a block, made with the mouse or the keyboard in either direction, copies and is quoted ("Add to chat")
  with that block's code in it, the same text both ways.

## R2 Markdown (#501)

- R2.1 Bold, italic, both together and strikethrough, nested in each other and in links.
- R2.2 Quotes, nested, holding any block. GitHub's five alerts with their label.
- R2.3 Rules.
- R2.4 Nested bullet, numbered and task lists. Numbers are the author's start, then count up. Items hold paragraphs, code and quotes.
- R2.5 Six heading levels, also underlined ones.
- R2.6 Escapes, hard breaks, `<br>`, common entities, `<address>` links. A web link's menu opens it or copies its address.
- R2.7 Tables with alignment. A wide table scrolls sideways. A table copies as Markdown, CSV or HTML.
- R2.8 An image file on this computer is shown, at a bounded size and read off the UI thread, and enlarged on click. A web image is a link: nothing is fetched by itself.
- R2.9 `<details>` folds under its summary.
- R2.10 A link to a file or folder, and a path in inline code that exists, opens it. Relative paths start at the thread's
  folder. Its menu: open, show in folder, copy full path, copy relative path. Only documents, text, code and media open
  directly; anything Windows would run is shown in its folder instead. A missing one says so.
- R2.11 Anything else keeps its text.
- R2.12 Your sent messages are drawn as Markdown too, with their line breaks and without HTML.
- R2.13 One policy decides for links, inline paths, images and added files before the disk is touched: network, device and
  WSL paths are never read or opened by themselves; they stay text with "Copy path".

## R3 Hierarchy (#502)

- R3.1 Thinking is one muted row, "Thinking" while it goes on and "Thought" after, with a short preview; it opens to its muted text.
- R3.2 Under your messages and final answers: time (with the day when not today, the full date in the tooltip), Copy with
  "Copied", and Fork. They show on hover and on keyboard focus, in space that is always there.
- R3.3 Your messages, code and the message box have surfaces of their own, each different from the conversation's.
- R3.4 The column is tried at 736 and 860 in one, two and four tiles, from captures, before the default changes. A setting
  offers Comfortable, Wide (1152) and Full.
- R3.5 Buttons, folds and cards are reached by Tab, work with Enter and Space, and have names for a screen reader. Each
  message says whose it is.
- R3.6 Fork is offered on answers and on your messages, where it works: moved history included, not for Gemini threads. A fork
  from before your message, the first one too, puts that message in the new thread's box.
- R3.7 Every image on a message is shown, not only six. File paths in it are links (R2.10).
- R3.8 A message you wrote while the session worked shows in the conversation where the session took it.

## R4 The running turn (#503)

- R4.1 A new row or a result changes only its own row, inside an open group too. Others keep their elements, so a selection in
  them survives, also when your next message ends the turn.
- R4.2 A line written again under the same id replaces the earlier one. Lines without an id never collide. A transcript rewritten
  at the same or a greater length is read again.
- R4.3 Rows keep the transcript's order. Prose is the final answer only when no step follows it.
- R4.4 While the session works: "Working", the time since your message (`12s`, `3m 05s`, `1h 04m`) and the current step, updated
  once a second in place. It does not show while the session waits for you.
- R4.5 While the session is idle no per-second timer runs and nothing is drawn. New text still appears within five seconds, and
  at once when the session's state changes. Following the end and paging behave as before.
- R4.6 An interrupted turn says "Interrupted". A turn without any answer says so.
- R4.7 UI time is measured before and after on one turn of 400 steps. A new row then costs under 16 ms (median, CI runner) and less than before.
  Layout is included, and a turn of 400 calls in one open group is measured too.
- R4.8 "Jump to latest" shows whenever you are not at the end, also inside the loaded part.

## R5 Unsent messages (#504)

- R5.1 The text, with the file paths in it, and the caret come back after closing the tile, ending the thread, a restart
  and a crash. A crash loses at most the last second, also while you type without a pause.
- R5.2 A draft belongs to its thread, whatever window shows it, and never shows in another. Deleting a thread deletes its draft;
  archiving too. No late write brings a sent, replaced or deleted draft back.
- R5.3 When files you added to a restored draft no longer exist, a line above the box says which. A path you typed is not an
  added file.
- R5.4 A send ends as **not written**, **uncertain** or **confirmed**. Not written leaves the box as it was. Otherwise the text
  leaves the box but is kept, over a restart too, as a waiting message until the session is seen to have taken it. What you
  wrote meanwhile, in any window, stays.
- R5.5 A thread with an unsent message has a mark in the list, with a tooltip.
- R5.6 Drafts stay on this computer, apart from the guard that keeps Reframe from typing over a prompt in the terminal.
  An unreadable draft file is left alone and does not stop the chat view.
- R5.7 Up and Down never lose text: what you were writing, and changes to a recalled message, are there again when you walk back.
- R5.8 A thread with an unsent message is not ended for being idle and not deleted as a finished run, its chat open or not.
- R5.9 Confirmed needs the session's own record of that message: the same text, in the same conversation, recorded no earlier than
  the send. One record confirms one message, the oldest that waits for it. That the session turned busy is no proof.

## R6 Failures (#506)

- R6.1 A failed or uncertain send and a client's error (request, connection, sign-in, limit) show a card above the message box:
  what failed, what it affected, and the raw text on demand. Dismiss hides it until Reframe closes; the record stays in the conversation.
- R6.2 A usage limit is a warning, with the time it ends when the client gives it. Links in the message work.
- R6.3 The card offers only safe steps. "Try again" appears only when nothing was written. A message that may have arrived is
  never sent again by itself: it offers the terminal, and "Put back in the box". A failure the client did not record stays as a
  row in the chat until you remove it, over a restart too; Reframe never writes the client's transcript.
- R6.4 A failed step shows an icon, the word "failed", its exit code when known and the first line of its error. A group with
  failed steps says how many. A turn that ends without a final answer still shows its failed steps, outside the fold, also after
  your next message.
- R6.5 An opened step shows its command or input: the first 20,000 characters, then how many are left out and a button that shows them.

## R7 Tasks and effort (#505)

- R7.1 A line above the message box shows done, total and the current step of the agent's checklist. It opens to every step
  with its state as icon and word, and the time it took when the transcript shows it. "All done" shows until your next message.
- R7.2 The list is each task's latest state by id, from the whole conversation, not from the loaded part. A new list replaces
  the old one. Deleted tasks are gone. Subagents' own lists do not count. A change counts only once its result says it was made.
  Nothing is shown for a client that keeps no list.
- R7.3 Model and effort are shown as text. A change the session has not applied yet shows both, marked "pending".
- R7.4 The model menu also sets the effort, from the levels the model has.
- R7.5 The client offers its list only when asked to, so a setting "Agents keep a task list" (on) starts Claude and ChatGPT threads
  with it.

## R8 One rule for model variants (#329)

- R8.1 One Rust list decides a variant's base model, for the spawn plan and the thread tools. `ModelCatalog` uses
  `ModelNames.Variant`. A test holds the C# words to the Rust list.
- R8.2 Whether a variant is offered stays a question of its own: any listed model runs as `-fast`, the others only where listed.

## R9 Structure (#596, #597, #598)

- R9.1 Paging, split-resize and batch delivery move to files of their own, unchanged, each in a commit of its own.
- R9.2 `ChatView.cs`, `MainWindow.Layout.cs` and `ShellController.Tasks.cs` end smaller than they were. No new file passes the size limits.

## Verified by

Unit tests for the parser, transcript, drafts, checklist, errors and variant rules; WPF tests that build the chat view on a
synthetic transcript; captures in CI of the chat in one, two and four tiles; the measurement of R4.7 in CI before and
after; and the installed app beside t3code's own pictures after the deployment.

# Chat view: the threads at work, and pasted text

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

The owner, 29 December 2026:

> could we show in the chat window over the input field the threads running and and allow jumping towards them? maybe even
> the current action.

> The pasted clips could probably use a different popup style and remove the the paste id labels

> Not a single reference to the shells and monitors running

(with a picture of a thread that waits for its background commands: the chat view shows none of them, and the tile's header says
"Background: WATCHDOG_ID=42907bac sh -c")

> Another thing I detected is that when I use the terminal, the image is pasted as an image and renders as such in the chat view, but
> in the chat input it is pasted as a path instead

Original: none for these requests. They touch rows C8, D9, E2, H13 and I6 of [the parity list](chat-view-parity.md), which stay with their parts.

## T: the threads at work, above the message box

- T1 While threads listed under this one (at any depth) are at work, the chat view shows them above the message box, below the cards
  that wait for an answer. At work: starting, working, needs you, background work running. Ready, ended and paused threads
  are not listed. With none there is nothing, not an empty box.
- T2 One line per thread: its state as mark and word, its provider's mark, its name, what it does now and for how long. A thread that needs you comes
  first, then the order of the sidebar. A thread below another one names that one ("Auditor › Search").
- T3 What it does now is the same text as the chat view's own "Working" line: the pending step ("Ran npm test"), "Thinking", or only the
  state when nothing is known. One function gives both.
- T4 A click or Enter shows that thread as a click in the sidebar does: in this window, or the window that already has it. The draft
  in the message box stays.
- T5 At most four lines, then "3 more", which shows all of them. The list folds to one line ("5 threads at work, 1 needs you"); the choice
  is kept for all threads and across restarts, like the Chat / Terminal choice.
- T6 In a narrow tile the time goes first, then the action is cut; the name and the state stay. Nothing is told by colour alone.
  Every line has a name for a screen reader and the keyboard reaches it.
- T7 Light: states come from what the sidebar already gets. The action is read from the end of the transcript, off the window's thread, only for
  the lines that are shown, only in a visible chat view, only when the file changed, at most every 2 seconds. No new hook, no
  request to the host per tool call. A transcript that cannot be read leaves the action out.
- T8 Claude, ChatGPT and Gemini threads; single window, tiles and further windows. The terminal view has no message box of ours: not
  there; the sidebar shows the threads.

## B: the thread's own shells and monitors

- B1 The same list above the message box also shows what this thread itself keeps running: commands in the background, monitors, and any
  other background work the client reports (helper agents, tool calls). They stand under the threads, one line each: its kind in a
  word and a mark ("Shell", "Monitor", "Agent"), its name, how long it runs, and for a monitor when it ends by itself. They show while the thread
  works and while it waits.
- B2 The name is the description the thread gave. Without one it is the command, without what only launches it (a `WATCHDOG_ID=` or other
  variable in front, `cd … &&`, `sh -c`, a gate's own arguments when it names the task).
- B3 A click opens the line in place: the whole command and the last lines of its output, read when it is opened and again while it is
  open and the file grows. "Show where it started" goes to the step in the conversation when that part is there.
- B4 The folded line counts them too: "2 threads at work, 1 shell, 1 monitor". The limit of four lines holds for threads and own work
  together; what needs you comes first.
- B5 The column at the right has a section "Running" with the same lines, between the progress and the scheduled tasks; it is not there when nothing runs.
- B6 The list is right: a shell or monitor appears when it starts, goes when it ends, is stopped or runs out, and none stays after the
  thread's process is gone. It is also right after the window or the host was restarted, after a compaction, and when the start lies in a part
  of the conversation that is not loaded. The source is what the client itself says (tool results, its list at the end of a turn, its notices),
  not the process table.
- B7 The tile's header, the sidebar's row and a thread's line in another chat (T3) take the name from the same source, so "Background:
  WATCHDOG_ID=… sh -c" is gone; the process table stays only for a client that says nothing.
- B8 Claude and ChatGPT threads; Gemini threads as far as their client tells it, with what was found out written down. As light as T7: no
  polling while nothing runs or nothing shows it.
- B9 A scheduled job's card is named after its task, not "a scheduled job of the thread <id>".

## P: pasted text and Reframe's messages

Claude Code now puts long pasted text between `<pasted_content id="…">` and `</pasted_content id="…">`. Reframe's own messages arrive as
pastes, so it no longer knows them.

- P1 A prompt that is one such block and holds a message of Reframe's (another thread's message, a scheduled task, a note) shows as
  that message does without the tags: a folded card with who sent it.
- P2 In what you sent, your own words stay in the bubble and each pasted block is a card of its own in it: "Pasted text · 24
  lines" with its first words, folded; a click opens it in place. No tag and no id is shown anywhere, also not in copied text, a recalled
  message, a title or a search result.
- P3 Only the client's own form counts: an opening tag with an id and the closing tag with the same id. Anything else stays text as
  you wrote it. Blocks inside a block are text.
- P4 The sender is the thread's name alone, for both forms of the header ("…; it needs no answer]" and "…; answer it with message_thread
  to …]"), also for a name with quotes in it, and for messages already in the transcripts.
- P5 Everywhere such text is recognized, in the window and in the host: the chat view's turns, waiting cards and steps, the clean-up of the
  prompt history, whether you wrote in a thread, what started a turn, reports to the opener, titles and first prompts, forks, exports
  and indexes. One function per language. Each place is listed as changed or with why it needs nothing.
- P6 The stored transcript is not changed.

## A: images in the message box

Claude Code makes an image of a pasted path only when the paste holds nothing else. The message box puts the path into the text and sends
all of it as one paste, so the agent gets a path to read instead of the image.

- A1 An image added to the message box by paste, drop or the button shows as a small picture above the text, with its name, a remove button and
  the larger picture on click. Its path is not in the text. Several stay in the order they were added; the keyboard reaches each.
- A2 Sent, it reaches the agent as an image, as from the terminal: Claude Code shows "[Image #1]", the message in the chat view shows the
  picture. The images go first, each as a paste of its own, then the text, then Enter once.
- A3 Enter comes only when every image was taken over. One that was not (missing, too large, not an image after all) is said by name,
  and nothing is sent; the message stays in the box with its images, and the thread's prompt is left empty.
- A4 A message may be only images. Other files stay paths in the text, as now; so do images in the client or place that takes none (Gemini and WSL as far as
  theirs do, with what was found out written down), and then the picture above the text says "sent as a path".
- A5 The images belong to the draft: kept through a change of thread, another window, a restart and a failed send, and back with the message when
  it is recalled with Up. One whose file is gone says so, as R5.3. Drafts from before, with paths in the text, stay readable.
- A6 A message that was sent is recognized in the transcript as before and is never sent twice.
- A7 Every way a message of yours leaves the chat view: sending, a send that waits, recall and send again, edit and fork; and the new
  session box and the message to all threads, if they take images.

## Parts

| Part | Files | Interface |
|---|---|---|
| T | new `ChatView.Threads.cs`, new core file for order, text and limits, `ChatThread.cs`, `MainWindow.Chat.cs`, one line each in `ChatView.cs` | `ChatThread` gets one function that gives the threads at work and one action that shows a thread |
| B, data | the host (it already follows background tasks for the commit record), a new core file, `ShellController.Background.cs`, `BackgroundWork.cs` | `RunningWork(Id, Kind, Name, Command, Since, Until, OutputPath)`; the shell gives a thread's list and says when it changed |
| B, view | `ChatView.Threads.cs`, `ChatView.Side.cs`, `ChatThread.cs` (one function that gives the list) | uses `RunningWork` |
| A | `ChatView.Composer.cs`, a new file for the pictures, `ChatDraft*.cs`, `ShellController.Chat.cs` | the draft holds text and a list of images |
| P, and B9 | `InjectedMessage.cs`, `PromptHistory.cs`, a new core file for the pasted block, `ChatView.Turns.cs`, `ChatView.Cards.cs`, the host's readers | `PastedText.Split(text)` gives the pieces: your words, or a pasted block |

## Review focus

- A thread that ends, is renamed or moved while its line is shown or clicked.
- A manager with 20 threads below it, and a transcript of several hundred MB.
- A message of Reframe's that itself quotes a `<pasted_content>` block.
- Two large images and a long text sent at once to a slow client; a key of the user's in the terminal between the image and the Enter.
- A pasted block typed together with words before and after it, and two blocks in one message.
- Threads deleted or kept because "you wrote in it" was decided from wrapped text.

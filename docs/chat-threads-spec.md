# Chat view: the threads at work, and pasted text

The owner, 29 December 2026:

> could we show in the chat window over the input field the threads running and and allow jumping towards them? maybe even
> the current action.

> The pasted clips could probably use a different popup style and remove the the paste id labels

Original: none for either request. They touch rows D9 and H13 of [the parity list](chat-view-parity.md), which stay with their parts.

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

## Parts

| Part | Files | Interface |
|---|---|---|
| T | new `ChatView.Threads.cs`, new core file for order, text and limits, `ChatThread.cs`, `MainWindow.Chat.cs`, one line each in `ChatView.cs` | `ChatThread` gets one function that gives the threads at work and one action that shows a thread |
| P | `InjectedMessage.cs`, `PromptHistory.cs`, a new core file for the pasted block, `ChatView.Turns.cs`, `ChatView.Cards.cs`, the host's readers | `PastedText.Split(text)` gives the pieces: your words, or a pasted block |

## Review focus

- A thread that ends, is renamed or moved while its line is shown or clicked.
- A manager with 20 threads below it, and a transcript of several hundred MB.
- A message of Reframe's that itself quotes a `<pasted_content>` block.
- A pasted block typed together with words before and after it, and two blocks in one message.
- Threads deleted or kept because "you wrote in it" was decided from wrapped text.

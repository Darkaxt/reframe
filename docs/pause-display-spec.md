# Which threads are paused

What the owner asks of Reframe as a whole: [standing requests](standing-requests.md).

The owner, 30 December 2026:

> There is no visual queue in Reframe for paused nor resumed threads using the broadcast button

Reframe records each pause (`SessionRecord.PausedAt`) and whether Continue still waits (`ContinueWaits`), but shows neither: a paused thread looks
like an idle one, and what the buttons did goes to the log. Original: none. Issue: #1050.

## What is shown

One pure function in the core gives a thread's pause display from what is recorded; every place below uses it, so they never differ.

| State | When | Text |
|---|---|---|
| Pausing | paused, and it still works (busy, starting or background) | `Pausing, asked at 04:13` |
| Paused | paused, and it does not work | `Paused since 04:13` (with the day when it was not today) |
| Continuing | paused, and its Continue waits to be typed in | `Continuing, waits for its turn` |
| Resumed | its Continue was typed in less than 2 minutes ago | `Resumed at 10:16` |

- **P1 Sidebar row.** The row's third line (`BackgroundText`) shows the text with a sign before it, ahead of background work and wake-ups; an error of its last turn stays visible beside
  it. The status icon of a paused or continuing thread is pause bars in a circle, unlike the plain bars of background work, in the text colour; a thread that
  asks something keeps its question mark, one that still works its play sign, one in error its exclamation mark. Tooltip and screen reader name say the text.
- **P2 Tile and chat view.** The tile's header shows the same icon and text, in terminal and chat view, in the grid, in tabs and full size, and the icon in
  the strip of collapsed threads. In a narrow header the buttons keep their places first; the text is cut, then only its sign is left. The chat view has a card above the message box while the thread is pausing, paused or continuing: the text, "Messages and
  task runs for it wait until it continues. What you send yourself continues it.", and a button "Continue" that does for this thread what the top bar's
  button does. The strip of threads at work says how many of the threads below are paused (`· 3 paused`), as they drop out of it.
- **P3 Top bar.** Beside the Pause and Continue buttons, only while there is something to say: `31 paused`, `31 paused · 4 still at work` while some are pausing,
  `12 of 31 continued` while Continue is being typed in, `31 continued` for 2 minutes after the last. The tooltip lists the names by state. Where the whole text
  has no room it is a sign and the number; where that has none either, a dot on the Pause or Continue button, which takes no room, with counts and names in its
  tooltip. It never lies over another button. It counts all threads, whatever
  "All" or "This" says, and in every window. It is worked out from the threads' states, so it is right after a restart too; only the counts of a Continue in progress are lost by one.
- **P4 Every end of a pause** changes all places at once: Continue, the user's own prompt (no "Resumed" then, as he sees his own prompt), a new Pause while Continue waits (back to
  Paused), an ended thread (it stays paused until Continue, and shows it), a restart of Reframe.
- **P5** Claude, ChatGPT and Gemini threads alike; "All" and "This"; every window. `threads.json` and `list_threads` get `paused`: when it was paused (ISO time), or null; the tool's
  description says it in a few words.
- **P6** No timer runs while nothing is paused, continuing or resumed; the times are clock times, so nothing counts up. The change of a state redraws only what shows that thread.
- **P7** Signs and words carry the meaning, never colour alone. The texts fit the narrow sidebar and tile (trimmed with the whole text in the tooltip).

## Where it applies

| Place | |
|---|---|
| Sidebar rows, search results and threads listed under another | P1 |
| Tile header in grid, tabs and full size; strip of collapsed threads; every window | P2 |
| Chat view: card, strip of threads at work | P2 |
| Top bar of every window | P3 |
| `list_threads`, `threads.json` | P5 |
| What another thread is told of a thread's status: `read_thread`, the notice that it stopped, the list of threads that share a name (message, close, goal, move, rename, model), the workers in a refused delivery, the answer of `message_thread` | the pause stands beside the status |
| Notices why a turn ended in an error, or that a thread at work was not moved | Not applicable: they tell a cause, not how the thread stands |
| Properties of a thread | its state names the pause too |
| Overview and Stages pages, tray menu, thread pickers | Not applicable: they show names or counts, no thread's status |
| Notifications | Not applicable: he pressed the button himself, and every thread at once would flood him |
| Message and Clean up buttons | Not applicable: they change no state |

## Checked by

- The function: each state, the day in the text, the 2 minutes, and which one wins; the counts of the top bar.
- The shell: each end of a pause in P4 changes what is shown; the real header at every width from its buttons and the sign up to 460, and at 640, and the real toolbar at 1280, 1240 and 640 keep every button free;
  the timer stops with the last paused thread, also when it is archived.
- CI's pictures of a row, tile, chat card and top bar in every state, looked at before the audit (Reframe has one theme, the dark one).
- In the installed version: one Pause and one Continue of a disposable thread with the scope "This".

**Review focus:** a state that stays shown after the pause has ended; a paused thread that asks something; Continue that waits for a long time; the row's height and the sidebar's
scroll position when 30 threads change at once.

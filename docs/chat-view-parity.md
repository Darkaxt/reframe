# Chat view: what t3code offers, row by row

Original: [t3code](https://github.com/pingdotgg/t3code/tree/16a92d61799aa93eb036cb6cee981ba4dd13add2), commit `16a92d6`,
its web and desktop client (`apps/web/src/components/chat/`, `ChatMarkdown.tsx`, `composerDraftStore.ts`) and its user
guide (`docs/user/`). This list covers what a user sees and does while **reading a thread and writing a message**.
Requirements are in [the specification](chat-view-spec.md), stages in [the plan](chat-view-plan.md).

Last column: **Rn.n** is built in part 1. **In place** means Reframe does the same job already, in the way named; what the
original does beyond that is listed after it as missing. **Missing** is not built yet and names what builds it:

| Owner | Issues |
|---|---|
| part 2, search, navigation and quoting | #507, #508, #509, #516 |
| part 3, change review | #510, #511 |
| part 4, writing and sending | #704, #512 |
| part 5, media, reading preferences, focus and speech | #713 |
| Agent Client (its own branch, the same chat view) | #407, #411, #412, #421, #422, #423 |

So part 1 is a partial release, and a later part ends only when its rows here do. **A row is a criterion of its owner's issues**, with
every action, value and exception of the source it names, also what the row only sums up: section J says which source binds which row.
Before a part's pages are written its rows become criteria in its issues, one by one, and its approach audit checks that.

## A. Code blocks (`MarkdownCodeBlock.tsx`, `MarkdownCodeBlock.logic.ts`)

| # | t3code | Reframe |
|---|---|---|
| A1 | Frame with a header, radius 8, separate from the prose | R1.1 |
| A2 | File name from the fence (`title=`, `file=`, `filename=`, or a token that looks like a file name), else the language, else "text" | R1.1 |
| A3 | File icon beside the name | R1.1: the kind is written as text (file name or language); no icon set. **Missing** (icons), part 5 |
| A4 | Copy: exact code without the final line break; "Copied" for 1.2 s; a failed copy is reported | R1.2 |
| A5 | Wrap toggle per block; its default is the setting "word wrap" | R1.3 |
| A6 | Syntax colours for the languages Shiki bundles (over 200, loaded when used) | R1.4: the 60 or so TextMate grammars VS Code ships. **Missing** (the other languages, shown plain), part 5 |
| A7 | Colour cache of 500 blocks and 50 MB; a failing or unknown language falls back to plain | R1.4, smaller cache |
| A8 | Run in terminal for `sh`, `bash`, `zsh`, `fish`, `shell`, `powershell`, `pwsh`: only once the answer has ended, a closed block that is not empty, no unfinished continuation (`\`) at its end, no control or invisible characters | **Missing** (running it in a terminal of its own), part 4. R1.5 is something else: the block goes in the message box as a `!` command under the same conditions, one line only, which you see, can edit, and send yourself |
| A9 | Mermaid diagram with a code toggle, enlarge and Copy | **Missing**, part 5 (shown as code, R1.1) |
| A10 | Rendered preview of a `markdown` block with a source toggle | **Missing**, part 5 (shown as code) |
| A11 | HTML blocks and files rendered in a sandbox | **Missing**, part 5 (shown as code) |

## B. Markdown (`ChatMarkdown.tsx`)

| # | t3code | Reframe |
|---|---|---|
| B1 | Headings 1 to 6 | R2.5 |
| B2 | Bold, italic, both, strikethrough, inline code, escapes, hard line breaks | R2.1, R2.6 |
| B3 | Quotes, nested, with any block inside | R2.2 |
| B4 | Alerts: Note, Tip, Important, Warning, Caution, with icon and label | R2.2: label and icon |
| B5 | Rules | R2.3 |
| B6 | Nested bullet and numbered lists that keep their numbers, with paragraphs and code inside | R2.4 |
| B7 | Task lists, shown read-only in replies | R2.4 |
| B8 | Tables with alignment, scrolled sideways when wide | R2.7 |
| B9 | Copy a table as Markdown, CSV, HTML, for chat apps, as PNG | R2.7: Markdown, CSV and HTML (HTML also as rich clipboard data). **Missing** (chat apps, PNG), part 5 |
| B10 | Collapsible `<details>` with its summary | R2.9 |
| B11 | Images: file on this computer or web address, title, enlarge | R2.8 for files. **Missing** (web images: a link opens them), part 5 |
| B12 | Audio and video | **Missing**, part 5 (the link opens the file, R2.10) |
| B13 | Web links, bare addresses, `<address>`; site icon before the text | R2.6. **Missing** (site icons), part 5 |
| B14 | Web link menu: open, copy address | R2.6 |
| B15 | File links and file paths in inline code: open; menu with open, show in folder, copy relative or full path; an error when it fails | R2.10 |
| B16 | File opens at its line in the chosen editor, in the integrated browser, in the file panel or in the diff; download; drag out | R2.10 opens the file in its own program. **Missing**: at its line, in a chosen editor, dragged out, part 4; previewed and edited beside the chat with autosave and conflicts, save a copy, part 5; in the diff, part 3; in an integrated browser, part 5 |
| B17 | Math | **Missing**, part 5 (shown as text) |
| B18 | Thread, skill and context references as chips | **Missing**, part 2 with quoting (shown as text) |
| B19 | Footnotes and other HTML | R2.11: shown as text. **Missing** (rendered), part 5 |
| B20 | Copying a selection keeps its Markdown | R1.6: a selection copies as text with its code blocks whole. **Missing** (Markdown markers), part 5 |

## C. Messages (`TimelineAssistantRows.tsx`, `TimelineUserMessageRow.tsx`, `TimelineRowParts.tsx`)

| # | t3code | Reframe |
|---|---|---|
| C1 | Time and actions appear on hover and on keyboard focus, in a space that is always reserved | R3.2 |
| C2 | Time with the day when it is not today; full date and time in the tooltip | R3.2 |
| C3 | Copy with "Copied" on messages and answers | R3.2 |
| C4 | Fork from this response | R3.6: on answers and on your messages, moved history included, only where a fork works. **Missing** for Gemini threads (their client has no transcript that can be cut), Agent Client #411 |
| C5 | Reply to a response; cite a selection with a comment and jump back to it | **In place** for quoting: "Add to chat" puts the selection in the message box (R1.6). **Missing**, part 2: reply to a whole response or plan, to a subagent's answer, a comment beside the selection (8,000 characters each), the link back |
| C6 | Read aloud | **Missing**, part 5 |
| C7 | Long messages of yours fold | **In place**: "Show more" |
| C8 | Images and files on your message, enlarged on click | R3.7: every image, enlarged on click, and files as links. **Missing** (file cards with preview and download), part 5 |
| C9 | Edit from here: rewind the conversation, or files too | R3.6 for the conversation: forking before your message keeps the original and puts that message in the new thread's box, also for the first one. **Missing** (files put back too), part 3 |
| C10 | Distinct surfaces for your messages, code and the message box | R3.3 |
| C11 | Column 736 px; width setting Comfortable, Wide (1152 px), Full | R3.4 |
| C12 | "(empty response)" and an "interrupted" mark | R4.6 |
| C13 | Screen reader headings per author; announcements of progress | R3.5 for names and author headings. **Missing** (announcements), part 5 |
| C14 | Minimap on the right edge | **In place**: the timeline lists your messages, filters them and reaches unloaded parts. **Missing**, part 2: previous and next message from where you are, and the mark of the current position |

## D. The running turn and its steps (`TimelineWorkGroupRows.tsx`, `TimelineWorkEntryRow.tsx`, `AgentElapsed.tsx`, `ThreadNow.tsx`)

| # | t3code | Reframe |
|---|---|---|
| D1 | Rows appear and change in place, in order; a selection elsewhere stays | R4.1, R4.2, R4.3 |
| D2 | "Working..." with the step; time as `12s`, `3m 05s`, `1h 04m`, updated without drawing the row again | R4.4 |
| D3 | "Thinking" while it thinks, then "Thought" with a one-line preview; opens to the text | R3.1 |
| D4 | Steps fold into groups with a label | **In place** |
| D5 | A step opens to command, input, status, exit code and output; the output panel can be resized | R6.5 for the command or input: the first 20,000 characters at once, the rest on demand; R6.4 for status and exit code; output **in place** (what is left out is counted). **Missing** (resizable panel), part 5 |
| D6 | Live output of a running command | **Missing** for terminal clients: their transcript gets the output when the command ends; the tile's terminal shows only what the client chooses to. Agent Client #421 |
| D7 | Tool calls: show all, hide successful, hide all, Zen | **Missing**, part 5 |
| D8 | Compacting, new session, fork and interruption lines | **In place** for compaction; R4.6 for interruption. **Missing** (new session and fork lines), part 2 |
| D9 | Active agents and background work with their time | **In place**: the side column lists subagents with their state, the tile's header names background work with its time. **Missing** (time per subagent), part 5 |
| D10 | Goal line with Resume and Clear | **Missing**, part 4 |
| D11 | Usage limit: resume at reset, cancel that, resume now once it has passed, snooze until the reset, wake now | R6.2 states it. **Missing** (each of the five actions, from the card), part 4 |
| D12 | Follows the end while you are there, stays where you read otherwise, "jump to latest" | R4.8: "Jump to latest" whenever you are not at the end, also inside the loaded part. The rest **in place** |
| D13 | Reader position kept when a thread is opened again | **Missing**, part 2 (its navigation needs the same position) |
| D14 | Plan card: folds over 900 characters or 20 lines, copy, download, save | **Missing**, part 5 (the plan is read and approved in the terminal) |
| D15 | Permission prompts and questions answered in the chat | **Missing** for terminal clients: a bar opens the terminal. The Agent Client answers them natively |

## E. Unsent messages (`composerDraftStore.ts`, `promptStashStore.ts`, `docs/user/composer.md`)

| # | t3code | Reframe |
|---|---|---|
| E1 | Draft text per thread, kept over switching, reload and restart | R5.1, R5.2 |
| E2 | Attachments kept with the draft; one that is gone asks to be attached again | R5.3 (files are paths) |
| E3 | Cleared when the send is accepted; restored when it fails | R5.4 |
| E4 | Deleting a thread removes its draft | R5.2 |
| E5 | Mark in the sidebar for a thread with an unsent draft | R5.5 |
| E6 | Model, effort, permission and mode kept with the draft | **In place**: model, effort and permission mode belong to the thread and are kept with it. **Missing** (plan or default as a choice of its own), Agent Client #422 |
| E7 | Terminal excerpts, annotations and review comments in the draft | **Missing**, parts 2 and 3 with those features |
| E8 | Prompt stash: Ctrl+S, up to 100, restore menu | **Missing**, part 4 |
| E9 | Recall sent prompts with Up and Down without losing the draft | R5.7 for walking without losing what you wrote. **Missing** (prompts of unloaded parts), part 2; (a recalled prompt's thread and machine mentions as mentions again), part 4 with I8 |
| E10 | Live Markdown styling, `/`, `$`, `@`, `#` menus, large paste as a file, queue and steer, voice, suggested prompt | **Missing**: part 4 (menus, styling, paste, suggestion; see I4, I5, I8, I15), part 5 (voice, I16), Agent Client #423 (queue and steer, I13) |

## F. Tasks and effort (`ThreadDetailsTasks.tsx`, `EffortGlyph.tsx`, `TraitsPicker.tsx`)

| # | t3code | Reframe |
|---|---|---|
| F1 | Task list with done and total; folded, only the current step; "All done" | R7.1 |
| F2 | Every step with its state (pending, running, completed) as icon and spoken text | R7.1 |
| F3 | Time a step took | R7.1 |
| F4 | Effort shown beside the model | R7.3 as text |
| F5 | Effort picked in the message box, from the levels the model has | R7.4 |
| F6 | Bars that rise with the effort | **Missing** (the choice between text and bars), part 5 |

## G. Failures (`ThreadErrorBanner.tsx`, `TimelineWorkEntryRow.tsx`)

| # | t3code | Reframe |
|---|---|---|
| G1 | Banner with the error's own message taken out of its JSON, the raw text on demand | R6.1 |
| G2 | Dismiss for this session; the record stays | R6.1 |
| G3 | A usage limit is a warning with the time it ends | R6.2 |
| G4 | A failed step is marked by icon and "tool call failed", also on its folded group | R6.4 |
| G5 | Retry where a retry is safe | R6.3 |
| G6 | ChatGPT workspace limit: copy a request for the administrator, open the usage page; Google account check link | R6.2 for links in the message. **Missing** (request text): a workspace administrator does not exist for a personal plan, so it is offered only if the error names a workspace, part 4 |

## H. Finding, navigating and reading preferences

| # | t3code | Reframe |
|---|---|---|
| H1 | Find in the thread: messages and plans, unloaded parts too; count, next and previous with wrap, Esc gives the focus back, loading and error (`threadFind.ts`) | **Missing**, part 2 #507 |
| H2 | Your sent messages drawn as Markdown: line breaks kept, no raw HTML (`TimelineUserMessageRow.tsx`) | R2.12 |
| H3 | Open a thread at your last prompt | **Missing**, part 5 |
| H4 | Time by locale, 12 or 24 hours | R3.2 follows Windows. **Missing** (own choice), part 5 |
| H5 | Font size of messages 12 to 20 and code 10 to 18; fonts of the box and of code | **Missing**, part 5 |
| H6 | HTML preview width: chat, wide, full | **Missing**, part 5 with A11 |
| H7 | Math on or off, copy its source | **Missing**, part 5 with B17 |
| H8 | F6 and Shift+F6 move between areas, focus is remembered, hidden areas are skipped | **Missing**, part 5 |
| H9 | Announcements: status, messages or everything; window title | **Missing**, part 5 |
| H10 | Thread details, 16 items to show, hide, order and reset: environment, local checkout or worktree, open in editor, project scripts, branch and pull request, Git actions, repositories, changes, servers, automations, lineage, side chats, agent tasks, usage limits, context window, machine load (`threadDetailsItems.ts`) | **In place**: usage limits (Usage), context window (list and header), automations, changes and subagents (side column), folder (header). R7.1 for tasks. **Missing**, part 3: branch and pull request, Git actions, repositories. **Missing**, part 5: environment, open in editor, scripts, servers, lineage, side chats, machine load; choosing, ordering and resetting them |
| H11 | Header: origin, rename, panel and terminal toggles (`ChatHeader.tsx`) | **In place**: the sidebar shows the parent, the tile's menu renames, its header switches chat and terminal, a button opens the side column |
| H12 | Side question from a selection, `/side` or `/btw`: the draft stays, a link to the source, results added back | **Missing**, part 2 #516 |
| H13 | Subagent timeline, stop, approvals, read-only or interactive children, panel or main target | **In place** for reading: an Agent step opens to its items. **Missing**, part 5: a timeline of its own, in the panel or as the main view; read-only for a child of a terminal client. **Missing**, Agent Client: approvals and stop of a child #422, writing to it #407 |
| H14 | File read and search results, viewed media; loading, skipped, empty, failed with retry (`FileReadResult.tsx`) | **In place** as text. **Missing** (drawn as files, matches and media, each with its five states), part 5 |
| H15 | A tool's diff: next and previous change | **Missing**, part 3 |
| H16 | Diffs of a turn, uncommitted work, a branch, the last 100 commits; repository choice; split or stacked; whitespace and test filters; folds; search; comments on lines (`DiffPanel.tsx`) | **Missing**, part 3: comments #511, all the others #510, listed there as criteria |
| H17 | Interactive results of apps: full screen and back, read-only once ended, confirmed actions | **Missing**, part 5 |
| H18 | Gallery: previous, next, zoom, reset, save, copy location | **In place** for one image with zoom. **Missing** (gallery, save, copy), part 5 |

## I. Writing and sending

| # | t3code | Reframe |
|---|---|---|
| I1 | Copy a prompt link from a message or draft: 8,000 characters, repository and model, opened for review, asks before replacing (`prompt-links.md`) | **Missing**, part 4 |
| I2 | Send with Enter, with a modifier only for several lines, or always with one; Shift+Enter adds a line | **In place** for Enter and Shift+Enter. **Missing** (the choice), part 4 |
| I3 | Start in the background; send and go to the next thread (Ctrl+Enter in an idle thread, with Shift when sending needs Ctrl+Enter) | **Missing**, part 4 |
| I4 | Markdown styled as you type, its marks shown where the caret is, the exact Markdown sent. Triggers for lists, tasks, quotes, headings, rules and code. In lists and quotes Shift+Enter goes on, or leaves on an empty line; Tab and Shift+Tab indent. In code Enter keeps the indent, Tab and Shift+Tab indent lines, a closing fence or two empty lines leave it. Rich text off | **Missing**, part 4 |
| I5 | At most 120,000 characters; a paste of 32 KiB or more, or a smaller one that would pass that limit, becomes a file; Ctrl+Shift+V keeps it in the text | **Missing**, part 4 |
| I6 | Files by drag, paste or picker, 100 a message: images 10 MiB each and 80 MiB in all, HEIC converted, large ones resized; other files 50 MiB, or 2 GiB on this computer or directly connected; sent once uploads are done; retry, attach again, remove. A folder by drag or its own picker, as its path | **In place**: images by drag, paste or picker stand above the text, to enlarge and remove, and reach the client as images ([A1-A7](chat-threads-spec.md)); it makes large ones smaller itself. Of other files the path is put in the text, which has no size limit as nothing is uploaded. R5.3 for files that are gone. **Missing**, part 4: files and links pasted on the box, a folder picker, chips for other files, 100 files, HEIC made fit for the client |
| I7 | Draw on an image: arrow, freehand, text, erase, undo | **Missing**, part 5 |
| I8 | References as chips: skills (`$`), threads, projects, models and machines (`@`), pull requests (`#`, by number or text), threads dragged from the list, pasted thread links. A chip opens its source and survives copy, paste, stash and recall | **Missing**, part 4 with #512 |
| I9 | Protected paste of secrets: request, decline, name clash, plain text by choice, before a draft is saved (`secrets.md`) | **Missing**, part 4. Until then R5.6 says where a draft is kept |
| I10 | Model search, favourites, defaults; speed and traits | **In place** for defaults, and for Fast, Ultrafast and Daybreak in the thread's settings. **Missing** (search, favourites, speed in the box), part 4 |
| I11 | One prompt to several models | **Missing**, part 4 |
| I12 | New session or compaction offered before sending | **Missing**, part 4 |
| I13 | Queue or steer, default and per message (Ctrl+Enter for the other one); send the oldest now (Ctrl+Enter with an empty box, Ctrl+Shift+Enter always); edit the latest (Alt+Up) without losing the draft; remove, pause, resume; delivery states; force stop | R6.3 for what became of a message. **In place** for Interrupt. The rest **Missing**, Agent Client #423 |
| I14 | Attachments and drafts in answers to questions | **Missing**, Agent Client #422 |
| I15 | Suggested prompt in an empty box: Tab or Right accepts, Esc dismisses, off | **Missing**, part 4 |
| I16 | Dictation: cancel, retry | **Missing**, part 5 |
| I17 | Read aloud: a selection, words followed, speed, pause, stop, code skipped, back to the place | **Missing**, part 5 |
| I18 | `:skill-name` puts a skill's instructions, without their metadata, in the draft as text to edit; a file that cannot be read whole leaves the draft as it was; remote skills keep `$` | **Missing**, part 4 with #512 |
| I19 | Stash (E8): Ctrl+S keeps the draft with its files, and restores it in an empty box, or opens the menu when there are several. Up to 100, never deleted by themselves. Uploaded files end after 24 hours, belong to their machine, and are attached again or removed | **Missing**, part 4. Files here are paths: nothing is uploaded and nothing ends; one that is gone is R5.3 |
| I20 | Commands: `/` first in the message, `/model` and `$` on any line; `/fork`, `/compact`, `/clear`, `/goal` with pause, resume and clear; skills in the `/` menu or not; restart the session for new skills | **In place** by typing: the client runs its own commands, and the tile's menu ends and resumes. **Missing** (the menu, `/fork` as Reframe's own, skills in it by choice), part 4 with #512 |
| I21 | A message written while the agent works shows in the conversation | R3.8 |

## J. Sources that bind whole rows

All at the pinned commit. What a source says beyond the row's own words belongs to that row.

| Source | Rows |
|---|---|
| [`docs/user/composer.md`](https://github.com/pingdotgg/t3code/blob/16a92d61799aa93eb036cb6cee981ba4dd13add2/docs/user/composer.md) "Limits and large pastes", "Formatting", "Attach files" | I4, I5, I6 |
| the same, "Send while the agent is working", "Queued messages" | I3, I13 |
| the same, "Quote an assistant response", "Recall a sent prompt", "Suggested next prompt", "Edit an earlier prompt", "Prompt stash" | C5, E9, I15, C9, E8 and I19 |
| the same, "Read replies aloud", "Voice input" | C6 and I17, I16 |
| the same, "Commands and skills", "Goals", "Context in your message" | I8, I18, I20, D10 |
| the same, "Attached files", "Images and videos in messages", "Files outside the workspace", "HTML and PDF files in the file viewer" | C8, B11, B12, B16, A11 |
| [`docs/user/keybindings.md`](https://github.com/pingdotgg/t3code/blob/16a92d61799aa93eb036cb6cee981ba4dd13add2/docs/user/keybindings.md), the Windows column | every row with an action |
| `prompt-links.md`, `secrets.md` | I1, I9 |
| `threadDetailsItems.ts`, `UsageLimitRecoveryBanner.tsx`, `FileReadResult.tsx`, `threadFind.ts` | H10, D11, H14, H1 |

Exceptions: what only the mobile app has, custom model names and team names of models (server settings), and speech
providers' own accounts are not part of reading and writing in the chat here.

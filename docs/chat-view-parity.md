# Chat view: what t3code offers, row by row

Original: [t3code](https://github.com/pingdotgg/t3code/tree/16a92d61799aa93eb036cb6cee981ba4dd13add2), commit `16a92d6`,
its web and desktop client (`apps/web/src/components/chat/`, `ChatMarkdown.tsx`, `composerDraftStore.ts`) and its user
guide (`docs/user/`). This list covers what a user sees and does while **reading a thread and writing a message**.
Requirements are in [the specification](chat-view-spec.md), stages in [the plan](chat-view-plan.md).

Last column: **Rn.n** is built in part 1. **In place** names the better feature Reframe already has for the same job.
**Missing** is not built yet and names the part that builds it; part 1 is therefore a partial release.

## A. Code blocks (`MarkdownCodeBlock.tsx`, `MarkdownCodeBlock.logic.ts`)

| # | t3code | Reframe |
|---|---|---|
| A1 | Frame with a header, radius 8, separate from the prose | R1.1 |
| A2 | File name from the fence (`title=`, `file=`, `filename=`, or a token that looks like a file name), else the language, else "text" | R1.1 |
| A3 | File icon beside the name | R1.1: the kind is written as text (file name or language); no icon set. **Missing** (icons), part 4 |
| A4 | Copy: exact code without the final line break; "Copied" for 1.2 s; a failed copy is reported | R1.2 |
| A5 | Wrap toggle per block; its default is the setting "word wrap" | R1.3 |
| A6 | Syntax colours for the languages Shiki bundles (over 200, loaded when used) | R1.4: the 60 or so TextMate grammars VS Code ships. **Missing** (the other languages, shown plain), part 4 |
| A7 | Colour cache of 500 blocks and 50 MB; a failing or unknown language falls back to plain | R1.4, smaller cache |
| A8 | Run in terminal for `sh`, `bash`, `zsh`, `fish`, `shell`, `powershell`, `pwsh`: only a finished block without control or invisible characters | R1.5: the same blocks offer "Put in the message box" as a `!` command. The session runs it where the agent sees the output, and you see and can edit it first |
| A9 | Mermaid diagram with a code toggle, enlarge and Copy | **Missing**, part 4 (shown as code, R1.1) |
| A10 | Rendered preview of a `markdown` block with a source toggle | **Missing**, part 4 (shown as code) |
| A11 | HTML blocks and files rendered in a sandbox | **Missing**, part 4 (shown as code) |

## B. Markdown (`ChatMarkdown.tsx`)

| # | t3code | Reframe |
|---|---|---|
| B1 | Headings 1 to 6 | R2.5 |
| B2 | Bold, italic, both, strikethrough, inline code, escapes, hard line breaks | R2.1, R2.6 |
| B3 | Quotes, nested, with any block inside | R2.2 |
| B4 | Alerts: Note, Tip, Important, Warning, Caution, with icon and label | R2.2 |
| B5 | Rules | R2.3 |
| B6 | Nested bullet and numbered lists that keep their numbers, with paragraphs and code inside | R2.4 |
| B7 | Task lists, shown read-only in replies | R2.4 |
| B8 | Tables with alignment, scrolled sideways when wide | R2.7 |
| B9 | Copy a table as Markdown, CSV, HTML, for chat apps, as PNG | R2.7 for Markdown, CSV and HTML (HTML also as rich text). **Missing** (chat apps, PNG), part 4 |
| B10 | Collapsible `<details>` with its summary | R2.9 |
| B11 | Images: file on this computer or web address, title, enlarge | R2.8 for files. **Missing** (web images: a link opens them), part 4 |
| B12 | Audio and video | **Missing**, part 4 (the link opens the file, R2.10) |
| B13 | Web links, bare addresses, `<address>`; site icon before the text | R2.6. **Missing** (site icons), part 4 |
| B14 | Web link menu: open, copy address | R2.6 |
| B15 | File links and file paths in inline code: open; menu with open, show in folder, copy relative or full path; an error when it fails | R2.10 |
| B16 | File opens at its line in the chosen editor, in the integrated browser, in the file panel or in the diff; download; drag out | **Missing**, part 4 for the line, editor and drag; part 3 for the diff. The browser, panel and download serve remote work: **In place**, the file itself opens in its own program |
| B17 | Math | **Missing**, part 4 (shown as text) |
| B18 | Thread, skill and context references as chips | **Missing**, part 2 with quoting (shown as text) |
| B19 | Footnotes and other HTML | R2.11: shown as text. **Missing** (rendered), part 4 |
| B20 | Copying a selection keeps its Markdown | R1.6: a selection copies as text with its code blocks whole. **Missing** (Markdown markers), part 4 |

## C. Messages (`TimelineAssistantRows.tsx`, `TimelineUserMessageRow.tsx`, `TimelineRowParts.tsx`)

| # | t3code | Reframe |
|---|---|---|
| C1 | Time and actions appear on hover and on keyboard focus, in a space that is always reserved | R3.2 |
| C2 | Time with the day when it is not today; full date and time in the tooltip | R3.2 |
| C3 | Copy with "Copied" on messages and answers | R3.2 |
| C4 | Fork from this response | R3.2 (the right-click menu stays) |
| C5 | Reply to a response; cite a selection with a comment and jump back to it | **In place** for a selection: "Add to chat" quotes it. **Missing** (comment, link back), part 2 |
| C6 | Read aloud | **Missing**, part 4 |
| C7 | Long messages of yours fold | **In place**: "Show more" |
| C8 | Images and files on your message, enlarged on click | **In place** for images. Files arrive as paths; R2.10 makes them links |
| C9 | Edit from here: rewind the conversation, or files too | **In place** for the conversation: "Fork from before this message" keeps the original. **Missing** (files), part 3 decides it with the change review |
| C10 | Distinct surfaces for your messages, code and the message box | R3.3 |
| C11 | Column 736 px; width setting Comfortable, Wide (1152 px), Full | R3.4 |
| C12 | "(empty response)" and an "interrupted" mark | R4.6 |
| C13 | Screen reader headings per author; announcements of progress | R3.5 for names. **Missing** (announcements), part 4 |
| C14 | Minimap on the right edge | **In place**: the timeline card lists your messages, filters them and reaches unloaded parts |

## D. The running turn and its steps (`TimelineWorkGroupRows.tsx`, `TimelineWorkEntryRow.tsx`, `AgentElapsed.tsx`, `ThreadNow.tsx`)

| # | t3code | Reframe |
|---|---|---|
| D1 | Rows appear and change in place, in order; a selection elsewhere stays | R4.1, R4.2, R4.3 |
| D2 | "Working..." with the step; time as `12s`, `3m 05s`, `1h 04m`, updated without drawing the row again | R4.4 |
| D3 | "Thinking" while it thinks, then "Thought" with a one-line preview; opens to the text | R3.1 |
| D4 | Steps fold into groups with a label | **In place** |
| D5 | A step opens to command, input, status, exit code and output; the output panel can be resized | R6.4 for status and exit code; the rest **in place** (capped output says how much is left out). **Missing** (resize), part 4 |
| D6 | Live output of a running command | **Missing** in Claude Code's transcript, which gets the output at the end. **In place**: the terminal of the same tile shows it live |
| D7 | Tool calls: show all, hide successful, hide all, Zen | **Missing**, part 4 |
| D8 | Compacting, new session, fork and interruption lines | **In place** for compaction; R4.6 for interruption |
| D9 | Active agents and background work with their time | **In place**: the side column's subagents and the tile header's background work |
| D10 | Goal line with Resume and Clear | **Missing**, part 4 |
| D11 | Usage limit: resume at reset, snooze | R6.2 states it. **Missing** (resume at reset from the card), part 4 |
| D12 | Follows the end while you are there, stays where you read otherwise, "jump to latest" | **In place**, kept by R4.5 |
| D13 | Reader position kept when a thread is opened again | **Missing**, part 2 (its navigation needs the same position) |
| D14 | Plan card: folds over 900 characters or 20 lines, copy, download, save | **Missing**, part 4 (the plan is read and approved in the terminal) |
| D15 | Permission prompts and questions answered in the chat | **Missing** for terminal clients: a bar opens the terminal. The Agent Client answers them natively |

## E. Unsent messages (`composerDraftStore.ts`, `promptStashStore.ts`, `docs/user/composer.md`)

| # | t3code | Reframe |
|---|---|---|
| E1 | Draft text per thread, kept over switching, reload and restart | R5.1, R5.2 |
| E2 | Attachments kept with the draft; one that is gone asks to be attached again | R5.3 (files are paths) |
| E3 | Cleared when the send is accepted; restored when it fails | R5.4 |
| E4 | Deleting a thread removes its draft | R5.2 |
| E5 | Mark in the sidebar for a thread with an unsent draft | R5.5 |
| E6 | Model, effort, permission and mode kept with the draft | **In place**: they belong to the thread and are kept with it |
| E7 | Terminal excerpts, annotations and review comments in the draft | **Missing**, parts 2 and 3 with those features |
| E8 | Prompt stash: Ctrl+S, up to 100, restore menu | **Missing**, part 4 |
| E9 | Recall sent prompts with Up and Down without losing the draft | **In place** |
| E10 | Live Markdown styling, `/`, `$`, `@`, `#` menus, large paste as a file, queue and steer, voice, suggested prompt | **Missing**, part 4 for menus, styling, paste, voice and suggestion; queue and steer with the Agent Client |

## F. Tasks and effort (`ThreadDetailsTasks.tsx`, `EffortGlyph.tsx`, `TraitsPicker.tsx`)

| # | t3code | Reframe |
|---|---|---|
| F1 | Task list with done and total; folded, only the current step; "All done" | R7.1 |
| F2 | Every step with its state (pending, running, completed) as icon and spoken text | R7.1 |
| F3 | Time a step took | R7.1 |
| F4 | Effort shown beside the model | R7.3 as text |
| F5 | Effort picked in the message box, from the levels the model has | R7.4 |
| F6 | Bars that rise with the effort | **In place** by R7.3's text, which also tells a pending change from an applied one |

## G. Failures (`ThreadErrorBanner.tsx`, `TimelineWorkEntryRow.tsx`)

| # | t3code | Reframe |
|---|---|---|
| G1 | Banner with the error's own message taken out of its JSON, the raw text on demand | R6.1 |
| G2 | Dismiss for this session; the record stays | R6.1 |
| G3 | A usage limit is a warning with the time it ends | R6.2 |
| G4 | A failed step is marked by icon and "tool call failed", also on its folded group | R6.4 |
| G5 | Retry where a retry is safe | R6.3 |
| G6 | ChatGPT workspace limit: copy a request for the administrator, open the usage page; Google account check link | R6.2 for links in the message. **Missing** (request text): a workspace administrator does not exist for a personal plan, so it is offered only if the error names a workspace, part 4 |

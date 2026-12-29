# The owner's standing requests about Reframe

Wishes that hold for every later feature, taken from the owner's own messages of 10 November to 29 December 2026. Quotes keep his spelling. The right column is a reading of the quote in its context, not his words. "Also" gives other dates on which he asked for the same.

Every specification is checked against this list, and every audit brief carries it. A new general wish gets a row here with its date.

## 1. Requests

### Light on the computer

| ID | Date | His words | What it asks of every new feature |
|---|---|---|---|
| G1 | 2026-11-22; 2026-11-11 | “Just work on making this program as lightweight as possible while keeping the features in place.”; “the important part is to have a the smallest footprint perfomance wise. I don't care if the initial analysis phase takes hours” | It loads the computer as little as it can without dropping a feature; heavy calculation may take long or run later instead. |
| G2 | 2026-11-23 (also 11-21, 12-01); 2026-12-18 | “count the number of elements but only populate them when the "folder" is expanded. Start by default with everything collapsed”; “As a rule of thumb, why is the quota read not using a cache of a few minutes?” | It loads and reads only what is needed: long content when it is opened, slow values from a copy a few minutes old. |
| G3 | 2026-11-11 (also 11-23, 12-02, 12-04, 12-05) | “we should be mindful and always delete obsolete files including old releases and everything that can be recovered from the github repo” | It removes the files it no longer needs and leaves no litter on the drive. |

### Technology

| ID | Date | His words | What it asks of every new feature |
|---|---|---|---|
| G4 | 2026-11-11 | “I am not fond of using web browsers to render desktop apps. Its like taking the worst of both worlds.” | Its interface is native to Windows, with no web view. |
| G5 | 2026-12-16 (also 11-11) | “anything directly wired must be rust and python should be used for skill that won't run very often” | Its working part is written in Rust; Python is only for skill helpers that run now and then. |
| G6 | 2026-11-10 | “focus on builds for this OS only” | It is built and tested for Windows, unless he says otherwise. |
| G7 | 2026-11-11 (also 11-18) | “No need for the old design cogs to survice” | When it replaces something, the old version and its leftovers go. |

### Providers and models

| ID | Date | His words | What it asks of every new feature |
|---|---|---|---|
| G8 | 2026-12-05 (also 11-15, 12-04, 12-08) | “Would that detection work with Gemini models?” | It works for Claude, ChatGPT and Gemini threads, not only for the first one it was made for. |
| G9 | 2026-11-22 (also 11-19, 12-04) | “should provide a list of valid candidates, not a string that can have typos or become invalid” | Models and similar choices are picked from a current list of what is available, never typed. |
| G10 | 2026-12-10 | “we just need to enforce reframe alternatives, and if we are missing something just add it” | Where a client has its own version of a function that Reframe cannot see, threads use Reframe's, which must cover the same. |
| G35 | 2026-12-29 | “each new source must be integrated in parity with what is already in place” | A new provider, client or source gets everything those in place have, through the same workflow, with no separate menu or page. |

### What happens by itself, and how threads work

| ID | Date | His words | What it asks of every new feature |
|---|---|---|---|
| G11 | 2026-12-09 (also 11-11, 11-18) | “what I want is the same level of seamless transitions that reframe already handles on its updates” | Updates of Reframe and its parts take effect without stopping running threads or needing steps from him. |
| G12 | 2026-12-07 (also 12-05) | “I was thinking that this could be an automatic maintenance task” | Upkeep runs on its own instead of waiting behind a button. |
| G13 | 2026-12-22 (also 11-16, 11-17, 12-13, 12-14) | “you shouldn't implement features that you yourself cannot manage directly” | Threads can also do, undo and inspect through their tools what he can do in the window. |
| G14 | 2026-12-01 (also 11-17) | “also allow a more generic approach that can be recycled with other threads” | It is built for all threads, not for the one that needed it first. |
| G15 | 2026-12-04 | “I just want a proper skil or a few explaining how to use every single reframe should be used.” | It comes with updated instructions, so that threads use it correctly without his help. |
| G16 | 2026-12-05 (also 12-03, 12-20) | “could reframe detect and report when the child thread has finished working?” | Reframe itself notices when work ends and tells the waiting thread; it does not rely on the worker reporting. |
| G17 | 2026-12-01 (also 12-03, 12-07) | “for tiny changes waking the thread is a bit of a waste” | Small changes can be made in the window, and no thread is woken or model used without need. |
| G18 | 2026-11-18 | “you cannot design something so restricted that debugging issues becomes a burocratic nightmare” | Safety rules stay, but they must not stop Reframe's own manager from finding and repairing faults. |
| G19 | 2026-12-28 (also 12-07) | “My obejctive is to avoid the thread from ignoring governance rules due to the lossy compaction process.” | Rules and work in progress still reach the thread after its conversation is compacted. |

### Interface

| ID | Date | His words | What it asks of every new feature |
|---|---|---|---|
| G20 | 2026-11-17 (also 11-14, 11-22, 12-07) | “Every time you are performing an action the focus on this thread is been lost, that is not how it is supposed to work” | Nothing done in the background takes the focus, changes the thread he is viewing or mixes with what he is typing. |
| G21 | 2026-12-29 (also 11-18, 12-04) | “We should intercept and cancel that type of events” | Background work opens no windows, popups or browser tabs. |
| G22 | 2026-11-17 | “I just want to be able to see a clean output like Codex provides but with the ability to expand the information on demand” | It shows the essentials first and opens the details on request. |
| G23 | 2026-11-19 (also 12-29) | “This literal injection should probably translated to something more natural” | Internal text, tags and identifiers are shown in plain, natural form. |
| G24 | 2026-11-19 (also 11-15, 12-09, 12-21) | “We need color coded text based on the type of events” | Different kinds of entries and states can be told apart at a glance; he also asked for icons for this. |
| G25 | 2026-11-14 (also 11-17, 11-23, 12-29) | “Right now everything stays in the background and I have no feedback of what is going on” | Running work is visible, with what it is doing and how far it is. |
| G26 | 2026-12-17 | “Why can you not wire the same logic as new thread” | The same choice looks and works the same wherever it appears. |
| G27 | 2026-11-21 | “any thread started using default settings should autoupdate when new default settings are set in place. Manual changes should persist.” | Changed defaults reach everything that follows them; what he set by hand, layout included, is kept. |
| G28 | 2026-11-22 (also 12-16, 12-28) | “Why implement and feature to not be used?” | It is switched on, connected and working when delivered; no button is only decoration. |
| G36 | standing instruction | (from his shared instructions, not a message) | Nothing is told by colour alone: a shape, mark or word says it too, also where G24 asks for colours. |

### How the work is done

| ID | Date | His words | What it asks of every new feature |
|---|---|---|---|
| G29 | 2026-12-26 | “every feature that is left out should be justify as to why. And it should only do it if there is already a better feature in place” | When it follows another product, it matches it in full, also when he only says "inspired by". |
| G30 | 2026-11-17 (also 11-12, 11-18) | “I want the whole pipeline tested, no more going back to that thread for it to complain that something is still broken.” | It is tried from start to end, as it will be used, before it is called finished. |
| G31 | 2026-11-21 | “push the release only when everything you have planeed is in place” | It ships with the rest of the planned batch, so that he does not restart for each part. |
| G32 | 2026-12-22 (also 12-14) | “this is not the way we work here” | Said of fixes left on a branch: finished work is merged and deployed, and known faults are fixed rather than listed. |
| G33 | 2026-12-26 | “the auditor should be Astra first or Fable second and the helper in place already chooses one. But the workers should mainly rotate between Claude and Gemini” | Deployments are checked by the auditor, and the work itself is shared between Claude and Gemini workers. |
| G34 | 2026-12-29 | “I don't need any extra word in the version. I want to reflect upstream version and append a single id for our updates layered on top” | Versions, tags and file names show the upstream version plus one number of ours. |

## 2. Later messages that changed earlier ones

Only the later one counts.

- **What starts opened.** On 2026-11-15 he wanted folders with a running thread to start expanded: “Only the ones with a running thread should start expanded”. On 2026-11-23 he asked for everything to start collapsed (G2).
- **Who audits.** On 2026-12-09 he suggested Gemini and GPT Sol threads to audit the code. Since 2026-12-26 the auditor is Astra, or else Fable (G33).
- **Quota limit for audits.** The 25% floor was loosened twice. On 2026-12-17: “stoping at 25% is not a good idea when I have extra resets”. On 2026-12-26, for auditor and workers: “no limit exist the day 32 hours before the quota is set to reset”.
- **Notices from child threads.** On 2026-11-21 he asked to silence them. On 2026-12-03 he refined it: “for every child thread start it muted but shows a crossed bell and allow clicking on it to mute/unmute it”.

## 3. Sources

His 821 messages in the project's main conversation, 10 November to 29 December 2026; 93 of them were read only up to their first 700 characters, and pictures he refers to were not looked at. G34 to G36 were added from later messages and his shared instructions.

# The PTY host protocol

reframe keeps its terminals in a PTY host: a process of its own that owns every claude process (each in a ConPTY)
and a terminal mirror per session, and outlives reframe so that the next reframe takes the sessions over (hot swap,
since 0.10.1-claudegpt.16). There are two implementations of the same contract:

| Host | Source | Executable | Selected by |
| --- | --- | --- | --- |
| Node | `src/ptyhost/index.ts` | `reframe-ptyhost.exe` (reframe's Electron run as Node) | default |
| Rust | `rust/reframe-host` | `reframe-host.exe` | Settings > Terminal host, or `REFRAME_PTYHOST=rust` (overrides it) |

The contract below is what both implement; `src/ptyhost/host.conformance.ts` (`npm run test:conformance`) runs the same tests against both.

## Files of a profile

The profile's host folder (`<userData>/ptyhost`, `REFRAME_PTYHOST_DIR`) holds:

- `token`: 64 hex digits made by reframe on first use (`ensureToken`), readable by the current user only
  (`icacls /inheritance:r /grant:r <user>:F`, then every other entry removed). The host reads it at start.
- `hosts/<pid>.json`: the descriptor of each running host, written whole (temporary file, then rename):
  `{ pid, pipe, protocol, version, startedAt, sessionPids, kind, observer? }`. `sessionPids` lists the running sessions'
  processes; `kind` is `"node"` or `"rust"` (absent from hosts before 0.10.1-claudegpt.18: those are Node hosts);
  `observer` (since 0.10.1-claudegpt.25) is the version of the host's observer mode (see Observers), so that a client
  knows before its hello that it can attach without replacing the attached reframe.
  A host removes its descriptor when it exits; reframe removes those of hosts that are gone.
- `host.log`: one JSON object per line, `{ at, pid, message, ...details }`.

## Start

reframe starts a host detached (no window, no inherited handles, out of reframe's job where allowed) with
`REFRAME_PTYHOST_DIR` and `REFRAME_PTYHOST_VERSION` (reframe's version) and waits up to 20 s for its descriptor. A
host listens on `\\.\pipe\reframe-ptyhost-<first 16 hex digits of sha256(lower-cased host folder)>-<pid>`, and on
`127.0.0.1:<free port>` for Claude Code's HTTP hooks.

An installed reframe never runs a host from its release folder (an update removes that folder while the host runs):
it copies the host first to a versioned folder, `REFRAME_PTYHOST_ROOT` (the managed launcher sets
`D:\Tools\Reframe\ptyhost`) or `<userData>/ptyhost/runtimes`:

- Node: `<version>-<hash12>` with reframe's executable as `reframe-ptyhost.exe`, its libraries and `app.asar`.
- Rust: `<version>-rust-<hash12>` with `reframe-host.exe`, `conpty.dll`, `OpenConsole.exe` and `page-gate\rundll32.exe`. The WPF
  shell names it `shell-rust-<hash12>`, the hash of the first three: the page gate is optional, and a copy gets the one
  shipped now whenever it is used, also while its host runs.

Copies whose host executable can be deleted (no host runs from them) are removed when a host is started.

## Messages

One JSON object per line (UTF-8, `\n`), both ways. A line that is not JSON is dropped.

**Handshake.** The first line of a connection must be `{ type: "hello", token, protocol, role? }` (`role`:
`"observer"` for a read-only client, see Observers; anything else, or none, is the primary). The host answers:

- `{ type: "welcome", protocol, version, pid, hooks: { port, token }, sessions: [{ sessionId, instance, pid,
  exitCode, meta?, claudeSessionId? }], kind, services?, role?, primary? }` when the token is the profile's and `protocol`
  equals the host's (1). `exitCode` is null while the session runs. `claudeSessionId` (since 0.10.1-claudegpt.25) is
  Claude Code's session id where the host knows it: the session's registry entry as `sessions` last read it, else the
  `session_id` of its latest hook, else `meta.launched` or `meta.wsl`; so a session started directly (without
  `meta.launched`) has it once its entry was read or a hook came. `role` (`"primary"` or `"observer"`) and `primary`
  (whether a primary client is attached, after this hello) come from hosts with observers. `hooks` is where the sessions' hook settings point, whichever reframe is attached.
  Hook messages held while no reframe was attached follow the welcome. `services` (since 0.10.1-claudegpt.20) names
  the services the host offers with each one's version, `{ transcripts: 1 }`; a host without it offers none.
- `{ type: "refused", reason: "token" | "protocol", protocol }`, and the connection is closed. A first line that
  is not a hello, or has another token, is `token`; the right token with another version is `protocol`.

One reframe per profile: a newly welcomed primary connection takes over. The previous one gets `{ type: "replaced" }`
and is closed, and its views are closed (observers' views stay). Messages of a primary connection that is not the
attached one are ignored.

**Observers** (`services.observer: 1`, and `observer: 1` in the descriptor, since 0.10.1-claudegpt.25). A connection
whose hello says `role: "observer"` is welcomed beside the attached reframe and never replaces it, nor is it replaced;
any number may be attached. Without a primary attached the host still exits when idle: observers do not keep it.
A client must check the descriptor before such a hello: an older host ignores `role` and takes it as a primary.

- It is told `spawned`, `spawn-failed`, `exit` and `sessions.status` events, and `svc-event { service: "observer",
  event: "primary", data: { primary } }` when a primary attaches or goes. Not hooks (they stay held for the next
  reframe), transcript changes or errors.
- It may open and close views of its own (its view ids are its own: the same id as the primary's is another view).
  They get the snapshot, live output, `exit` and `view-closed` as the primary's do. **They are read-only**: its
  `view-message`s (input and resizes) are ignored, so it never types into a session or changes its size under the
  primary's terminal. Input would have been simple, but two writers into one prompt are not safe; an observer that
  needs to type takes over as the primary instead.
- Its other requests (`spawn`, `write`, `dispose`, `shutdown`) are ignored. Of the services it may ask only reads:
  `sessions.list`, `observer.primary`, `transcripts.list`, `info`, `times` and `title`; anything else is answered
  with `forbidden`. Its `sessions.list` leaves the announcements held for the primary where they are.
- `observer.primary {}` → `{ primary }`: whether a primary client is attached (any client may ask).

**Requests** (reframe → host):

| Request | Effect |
| --- | --- |
| `spawn { sessionId, instance, file, args, cwd, env, cols, rows, meta? }` | Ends and forgets a session of that id, then starts `file` in a new ConPTY of `cols`×`rows`. `args` is a list (quoted as node-pty quotes it) or a string (the rest of the command line as it is, for cmd.exe). A relative `file` is looked up in the host's `Path`. `env` is the whole environment, in its order. Answers `spawned { sessionId, instance, pid }` or `spawn-failed { sessionId, instance, message }`. Views already open for the id attach. |
| `write { sessionId, data }` | Input to the session, if it runs. |
| `dispose { sessionId, instance }` | If the session is still that instance: kills its process if it runs, sends `view-closed { viewId }` for its views and forgets it. |
| `view-open { viewId, sessionId }` | Opens a view. If the session exists, the view gets `snapshot`, then live output (and `exit` if it ended); else it waits for the session's spawn. |
| `view-message { viewId, message }` | `{ type: "input", data }`, or `{ type: "resize", cols, rows }` (only if both > 1): resizes the ConPTY and the mirror. Only while the session runs. |
| `view-close { viewId }` | Closes the view. |
| `shutdown` | "End sessions and quit": ends every session, removes the descriptor and exits. |
| `svc { id, service, method, params }` | A request of a service (see Services), answered by `svc-result` with its `id`. |

Unknown requests are ignored.

**Events** (host → reframe): `spawned`, `spawn-failed`, `exit { sessionId, instance, pid, exitCode }` (after the
session's last output), `error { message }` (something failed in the host; it goes on), `hook { message: {
sessionId, event, payload } }`, and for views `view { viewId, message }` where `message` is
`{ type: "snapshot", data, cols, rows }`, `{ type: "data", data }` or `{ type: "exit", exitCode }`, and
`view-closed { viewId }`; for services `svc-result` and `svc-event` (see Services).

**Snapshots.** `data` is a terminal escape-sequence stream that repaints the mirror into a terminal that was reset
and resized to `cols`×`rows` (the renderer does exactly that): scrollback and screen line by line (a line that wrapped
is left to wrap again), then the cursor position, the current attributes and the input modes (cursor keys, keypad,
bracketed paste, mouse) and a hidden cursor. The Node host's mirror is xterm.js (headless, 5000 lines of scrollback,
Unicode 11 widths) with the serialize addon; the Rust host's is vt100 (5000 lines, Unicode widths) with its own
serializer. Known differences of the Rust mirror: no strikethrough, blink, invisible or overline attributes, and in
the alternate screen only that screen is restored (not the normal one behind it).

## Services

Added without a protocol change (a protocol bump would leave running sessions behind in a hot swap): a reframe asks a
service only of a host whose welcome advertises it, and reads for itself otherwise (an older host taken over).

- `svc { id, service, method, params }` → `svc-result { id, ok: true, result }` or
  `svc-result { id, ok: false, error: { code, message } }`, where `code` is `unknown-method` (also for an unknown
  service), `bad-params`, `io` or `busy` (8 requests being worked on and 64 more waiting their turn; before 0.10.1-claudegpt.23, more than 8 at once),
  `conflict` (`state` only), `forbidden` (an observer's request it may not make). Answers go only to the
  connection that asked, if it is still the attached one (or still attached, for an observer); they can come in any order.
- `svc-event { service, event, data }`: told to the attached reframe (and the `sessions` and `observer` events to observers). Events while no reframe is attached are not
  held: the next reframe lists afresh when it attaches.

**`transcripts` (version 1).** The past sessions of a Claude Code folder `home` (as Windows reaches it): its
transcripts `<home>/projects/<project>/<session id>.jsonl`, read as `src/main/claude/discovery.ts` and `titles.ts`
read them (the Rust host: `rust/reframe-transcripts`). The host keeps an index per `home` for as long as it runs:
each transcript's start (64 KiB) and end (256 KiB) are read once per modification time, and a project folder is
listed again only once watching (or `invalidate`) says it changed.

| Method | Result |
| --- | --- |
| `list { home, query?, limit, exclude: [sessionId], folder? }` | `{ items: [{ sessionId, modifiedAt, cwd?, title? }], hasMore, folders }`, what `TranscriptIndex.list` returns: newest first, without `exclude`d ids and transcripts with no prompt; `folder` keeps a project's (same last folder name) sessions; `query` (trimmed, lower-cased as JavaScript does) must be in the title or folder; at most `limit` items, `hasMore` if there are more. `folders` groups every listed session with a folder by project; the Rust host sorts them case-insensitively, reframe sorts them again with `localeCompare`. |
| `info { home, sessionId }` | That session as `list` gives it, or null. |
| `times { home }` | `{ [sessionId]: modifiedAt }` of every transcript (without reading them). |
| `title { home, sessionId }` | Claude Code's title of the session: the latest custom-title or ai-title line of the last 512 KiB of its transcript (after that, only what was added), or null. |
| `invalidate { home, projects: [project] \| "all" }` | null; those project folders are listed again. |
| `watch { home }` | null, once the host watches `<home>/projects` (and `<home>`, for `projects` appearing); again: nothing more. `io` if `home` is not there. |

Event `transcripts.changed { home, projects: [project] | "all" }`: transcripts of a watched `home` changed (told a
second after the first change, however many follow). The host has listed them as changed already. The Rust host is
told by the system (ReadDirectoryChangesW) and never polls; the Node host uses `fs.watch` as reframe did.

**`quota`, `clients` (version 1 each) and `launch` (version 5 from the Rust host's thread tools, 4 from its message tag, 3 from its status line relay; 2 before it, 1 before `launch.spawnPlan`).** Reads reframe asks for when it needs them, made in the host as
`src/main/quota.ts`, `client-adoption.ts` and `launch-config.ts` make them (the Rust host: `rust/reframe-services`).
The host keeps no timers for them: reframe asks for the quota at start and every five minutes. Each request runs off the host's task, at most 8 at once and 64 more waiting
in turn (more: `busy`; from 0.10.1-claudegpt.23, before which more than 8 were refused). Without the service in the welcome, or when a request fails, reframe reads for itself
(`src/main/host-reads.ts`).

| Method | Result |
| --- | --- |
| `quota.codex {}` | `{ usage, error }`: the host's own quota readings (`rust/reframe-services/src/usage.rs`, from 0.11.0-claudegpt.236; a port of LLM Coordinator's usage monitor) in the shape of `coordinator-client usage quota` (`{ schema: 1, capturedAt, providers: [{ id: codex \| claude \| antigravity, state: available \| stale \| unavailable, observedAt, plan, credits, resetCredits, limiting, windows: [{ id, label, bucket, windowMinutes, observedAt, status: current \| not_reported, usedPercent, remainingPercent, resetsAt, resetsInMinutes }] }] }`, times in unix seconds). Kept in the profile's `quota.json`, which the thread tools' request_audit reads too: Codex from the installed official Codex CLI's `app-server` (`account/rateLimits/read`, read only), read again when its reading is over 4 minutes old (a failed read not before a minute; its reason is `error`); Claude from the status lines of reframe's Anthropic sessions (the host writes them in) and LLM Coordinator's status line inbox; Antigravity from that inbox. Before .236: `{ coordinator, usage, error? }` from `coordinator-client usage quota` (`localAppData`, `timeoutMs`; now passed over). |
| `quota.statusLine { claudeHome }` | Whether `<claudeHome>/settings.json` sets a `statusLine` (truthy); true also when it is there but cannot be read or parsed. |
| `clients.adopted { record, provider }` | `adoptedClient(record, provider)`: `{ ok: true, path, version }` or `{ ok: false, reason }`. The record is a `reframe.client-adoption.v1` JSON file (a leading byte order mark is skipped); the binary is used only while its sha256 matches. The host keeps the hashes by path, size and modification time. |
| `launch.evaluate { file }` | `evaluateLaunchConfig(file)`: `{ file, userData, runtime, claudeHome, env, refused, problems }` (the variables a direct start sets, the providers it refuses and why), or null when the file cannot be read (a byte order mark is not skipped) or lacks an absolute `userData`, `runtime` or `claudeHome`. Nothing is applied or created. Reframe applies its launch config before it reaches any host (the profile it sets decides which host that is), so it reads it itself; the method is there for what runs once a host does. |
| `launch.spawnPlan { session, mode, freshClaudeSessionId?, env, claudeHome, settingsDir, hooks: { port, token }, captureStatusLine?, claudeBin?, nodeRunner?, refused?, adopted?, adoption?, wsl? }` (version 2) | What reframe's `SessionManager.start` spawns for a session, worked out as `spawnPlan` (`src/main/claude/spawn-plan.ts`; the Rust host: `rust/reframe-services/src/spawn_plan.rs`) without starting, writing or asking anything. `session` is the state record's (`id`, `claudeSessionId`, `cwd`, `name`, `claudeName`, `used`, `launch`); `mode` is `new`, `resume` or `fresh` (a new conversation under `freshClaudeSessionId`, unused: restart's "start fresh"); `env` is what claude inherits (reframe's own). claude is the adopted client (`adopted`, the answer of `clients.adopted`, or `adoption`, a record the host reads for the session's provider), else `REFRAME_ANTHROPIC_CLAUDE_BIN` (Anthropic sessions), `claudeBin` (Settings), `REFRAME_CLAUDE_BIN`, else the PATH's (with npm/pnpm/yarn batch files seen through as `resolve.ts` does); a `.js` one runs by `nodeRunner` or `REFRAME_NODE`; `refused` (the launch config refused the provider) finds none. `wsl { share, command: { file, prefixArgs, env }, info: { claude, path, claudeHome } \| null, homeDir }` runs folders under the share in their distribution (the caller asks the distribution for `info`). Result: `{ ok: true, mode, file, args, cwd, env, settings?: { file, content }, meta, patch?, warnings }`: `mode` is `new` also for a resume of an unused session without a transcript; `args` is a string (cmd.exe's whole command line) for a batch file reframe cannot see through; `env` is the whole environment (parent Claude session markers removed, `REFRAME_SESSION` added; for Anthropic sessions the routing variables removed and `ANTHROPIC_BASE_URL` set); `settings` is the hook (and, with `captureStatusLine` for Anthropic, status line) settings file the caller writes before spawning (it holds the hook token). The status line posts Claude Code's status line input to the hook server as the `StatusLine` event: curl when the user's settings have no status line; with one (version 3, not for WSL sessions), the host executable (`statusLineRelay`, filled in by the host) as `--status-line-relay <url> <token> <hex of the user's command>`, which posts it, then runs the user's command through cmd.exe with the same input and prints what it prints (the user's `statusLine` settings, such as `padding`, are kept); reframe reads the Claude quota from its `rate_limits`. With the host executable (version 4, not for WSL sessions) the settings also have a `PreToolUse` hook for `SendMessage`, the host executable as `--tag-message <anthropic|openai>`: it answers `updatedInput` with the message to the other thread after a tag, `[from a Reframe thread on OpenAI, model gpt-…]` or `[from a Reframe thread on Claude (Anthropic), model claude-…]` (the model of the transcript's newest assistant entry), and no permission decision. With the host executable (version 5, not for WSL sessions nor a claude run through cmd.exe) claude also gets `--mcp-config` with the host's thread tools, an MCP server (the host executable as `--thread-tools <url> <token>`) whose `open_thread { name, prompt, provider: openai \| claude, folder?, model? }` (the provider is required: the asking thread chooses it, nothing is assumed) posts the request as the session's `OpenThread` hook (see Hooks); `meta` is the `spawn`'s; `patch` is what a fresh start changes in the record. Else `{ ok: false, error: folderMissing \| transcriptMissing \| claudeNotFound, warnings }`. `bad-params` for an input without the session's ids and folder, a known mode, `env`, `claudeHome`, `settingsDir` or `hooks`. Reframe itself still builds its spawns in-process with the same functions; test/spawn-plan-fixtures holds both hosts' implementations to the same plans. Never read: Claude Code's credentials. |

**`sessions` (version 2; 1 before 0.10.1-claudegpt.28).** Each session's status, worked out in the host from its hooks and its Claude Code
session registry entry as `SessionManager` (`src/main/sessions.ts`) works it out in-process (the Rust host:
`rust/reframe-sessions`; the Node host: `src/ptyhost/sessions.ts`). The host follows a session only if its spawn's
`meta` says where its entry is: `claudeHome` (Windows: `<claudeHome>/sessions/<pid>.json`; with `launched`, claude's
own entry found by its session id once and then by its process id, while that process runs and has the entry's
`procStart`), or `wsl.share` (WSL: the entry in `wsl.home` found by `wsl.claudeSessionId`, whose Linux process
`<share>/<distro>/proc/<pid>/cmdline` is a claude's, then by that process id). Reframe gives that from
0.10.1-claudegpt.22 on; sessions started by an older one are not followed here (reframe follows them itself).

- The status starts as `starting`. Hooks: `UserPromptSubmit` → `busy`; `Stop` → `idle`, announcing `done`;
  `Notification` other than `idle_prompt` → `waiting`, announcing `waiting`.
- A `Stop` the host answers with a stage reminder (once, when the thread committed after its stage's last update) goes on
  as `StageReminder` instead: the turn is not over, so the status stays `busy` and nothing is announced. When the answer
  is not ready in 1.5 seconds or the client is gone, it is an ordinary `Stop`. The time of the reminder is `ms`
  in `stages/reminded/<thread id>.json`, which only the host writes; reframe judges by it whether a report sent before
  was the thread's report.
- **Background work** (version 2): at a `Stop`, work in the client's list (`running` below) counts, and else the host looks at claude's own Windows process (the spawn's process
  for `claudeHome`, the registry entry's with `launched`; never in WSL, nor before a launched claude's entry was
  found) for *tool shells*: direct children named `bash.exe`, `sh.exe`, `pwsh.exe`, `powershell.exe` or `cmd.exe`
  (any case), at least 5 s old (status line and hook commands are younger) and not older than claude. With any, the
  session is `idle` with `background: true`, and nothing is announced: Claude Code starts a turn of its own when that
  work ends. It is looked at again when its list changes and every 20 s (`REFRAME_PTYHOST_BACKGROUND_MS`, for tests): an
  agent or tool call counts while listed, a shell or monitor while its process is there; once none is left (still idle),
  `background` goes and `done` is announced. A registry `shell` is `idle` with `background`. Any other status
  (`UserPromptSubmit`, a registry `busy` or `waiting`, a `Notification`, the exit) ends the wait; a registry `idle`
  does not. Each look is one toolhelp snapshot of the system's processes and the creation time of
  claude's children: a few milliseconds. The registry is read once a second (one
  read per session at a time, off the host's task): an entry under the process id older than the process (its
  `procStart` differs, or without one, its `startedAt` is more than 2 s before the spawn) is ignored; a registry
  `status` whose `statusUpdatedAt` is later than the last hook that told the status is taken, also when it reads the same
  as before (an older client gives no time: there only a change is taken): it alone tells that the client went on with a
  message queued during the turn, or stopped without a hook (in WSL, which has no hooks, `waiting` announces `waiting`, and `idle` after
  `busy` announces `done`); otherwise a `starting` session becomes the entry's status or `idle`. The exit makes it
  `ended`, and nothing changes it after that. How an exit counts (ended, or failed to start), who ended a session,
  and whether an announcement is shown are reframe's.
- **A turn that ends in an API error**: `StopFailure` (Claude Code) and agy's `Stop` with an `error` make the session `idle`
  with `turnError { text, signIn, at }` until its next turn; `signIn` when the provider's sign-in is lost. While the
  client tries again by itself no hook comes. A `StopFailure` with an `agent_id` is an inner agent's and changes nothing.
  Claude Code does not wait for this hook: a registry `busy` up to a second before it is a queued message's turn.
- Event `sessions.status { sessionId, instance, status, registry?, notify?, claudeSessionId?, background?, turnError?, revision }`, told when
  the status, the entry, Claude Code's session id, `background` or an announcement changed: `status` is `starting`, `idle`, `busy`, `waiting` or `ended` (never a new value: a reframe before .28 shows a session with background work as plain `idle`, without the `done`, which it gets when the work ends);
  `background: true` (version 2) only while idle with background work; `registry` the entry as
  last read, as `parseRegistryEntry` gives it (`{ pid, sessionId, cwd?, name?, nameSource?, status?, startedAt?,
  procStart? }`; `sessionId` changes on `/clear`, `name` on a rename, `cwd` is the distribution's path in WSL);
  `notify` is `done` or `waiting`, an intent (reframe words it, and decides whether to show it).
  `claudeSessionId` is as in the welcome (the entry's `sessionId`, else the latest hook's `session_id`, else the
  spawn's). `revision` (since 0.10.1-claudegpt.25) is the host's status revision: one counter for every session,
  bumped by each change (told or not), so it only grows while the host runs.
- `list {}` → `{ sessions: [ same as the event ], revision }` for every session followed, for a reframe that attaches
  (events are not held); each item has the revision of its last change, and `revision` is the newest of all (every
  change up to it is in the list). An announcement made while no reframe was attached comes with it, once (the latest
  per session). **Ordering:** a list's answer and status events can arrive in either order (the answer is sent when
  the request is done). A client keeps the revision of what it applied per session and applies an event only when its
  revision is newer than the list's `revision` and than that session's; a list item only when newer than that
  session's. Without `revision` (hosts before .25) it applies everything as it comes.

Reframe takes the status of a session the host follows from these alone (it does not follow its hooks or registry
for it then); identity (`claudeSessionId`, folder, pids, first use) it takes from the forwarded hooks and the
`registry` here, as before. Without the service, or if `list` fails, it follows the sessions itself.

**`state` (version 1, since 0.10.1-claudegpt.23).** Reframe's `state.json`, written by the host as
`src/main/state/store.ts` writes it in-process (the Rust host: `rust/reframe-services/src/state.rs`; the Node host:
`src/main/state/files.ts`), so the file, its format and its path stay the same whichever writes it, and any release
reads it. The content is opaque to the host: the schema, its checks and migrations stay reframe's. Requests are
taken one at a time, in order (a queue of their own, so a slow quota read never holds a save up).

| Method | Result |
| --- | --- |
| `state.read { file }` | `{ revision, content }`: the file's text (UTF-8), or null when it is not there. The revision is the host's for the file as read: unchanged (same size and modification time) since it was last read or written here, the same number; else a new one, higher than any before. |
| `state.write { file, content, revision, backup }` | `{ revision }`, the new one. Refused with `conflict` (nothing written) unless `revision` is the file's current one here and the file has not changed on disk since: a file never read here, a stale writer, or one written meanwhile by someone else (reframe itself included). The content goes to `<file>.<host pid>.tmp`, is flushed to disk (fsync) and renamed over the file (retried a few times while something holds it); with `backup` and a file there, that file is first copied to `<file>.bak`. A failed write removes the temporary file and leaves the file; it must be read again before the next write. |

Revisions live as long as the host: a new host (after an update) knows no file, so a writer reads it first.
Reframe 0.10.1-claudegpt.23 does not use the service yet: it loads `state.json` itself (before a host is started:
the state says which host) and saves it in-process and synchronously, because its callers expect the file written
when a save returns. `StateStore.useHost` (one write at a time, always the newest state, the backup asked for when
the file there is the one last written or read again and found good, one retry after reading again on `conflict`,
in-process when the host fails) is there for when the saves can be awaited.

**`cleanup`, `wsl` and `history` (version 1 each; `wsl` version 2 adds `keep` and `release`).** What Electron's main process does
for these, served by the host so that a shell without it (the WPF shell) gets the same: the Node host runs reframe's
own `src/main/cleanup.ts`, `src/main/wsl/distros.ts` (with `src/shared/wsl.ts`) and `src/main/history-helper.ts`;
the Rust host ports them (`rust/reframe-services/src/cleanup.rs`, `wsl.rs`, `history.rs`; the orphan check in
`rust/reframe-host/src/jobs.rs`). Primary only (an observer is refused, `forbidden`); each request runs off the
host's task with the other reads (at most 8 at once, 64 waiting). Electron reframe itself still runs the
TypeScript in-process; the services are there for the shell. Paths are Windows paths; `bad-params` for a missing or
relative one where an absolute one is asked for.

| Method | Result |
| --- | --- |
| `cleanup.files { drops, keepMs?, hooks?, sessionIds?, now? }` (version 2) | `{ drops, hooks }`: how many were removed. In `drops` (reframe's `<temp>/reframe-drops`) each entry directly in it whose modification time is more than `keepMs` (default 7 days, all that version 1 knows) before `now` (ms, default the host's clock) is removed (a folder with what it holds; a link itself, never what it points to). With `hooks` (`<userData>/hooks`; needed in version 1, then with `sessionIds`) also each entry there whose name ends in `.json` and whose name without it is not in `sessionIds`. Nothing else, nothing deeper; an entry that cannot go now goes next time. A folder that is not there is nothing to clean. The shell asks soon after its start and once a day, with 30 days and without `hooks`, and only a host of version 2: first it marks the drops that an unsent message needs as used now. The files of threads that are neither in its list nor running nor starting it removes itself, every hour. |
| `cleanup.orphans { claudeHome, sessions: [{ pid, claudeSessionId }], hosted: [pid] }` | `{ killed: [pid] }` (sorted): `SessionManager.cleanupOrphans` without reframe's own running sessions (the caller leaves those out). A session's process is killed (`taskkill /PID <pid> /T /F`, hidden) only when it runs, is not in `hosted` (sessions a host runs), and `<claudeHome>/sessions/<pid>.json` names that very process (its `pid`) with that `sessionId` and, if it has a `procStart`, the process's creation time matches; its entry is removed after it once it is gone. WSL sessions' claudes are not looked at here (`wsl.stopClaude`). |
| `wsl.list { share?, command? }` | The distributions there are (`wsl.exe -l -q`, UTF-16 or UTF-8), `[]` without WSL. |
| `wsl.running { share?, command? }` | Those that run now (`-l --running -q`), without `docker-desktop*`; asking starts none. Asked afresh each time (reframe's own keeps an answer 3 s). A distribution not running (and not found with claude) is probed again next time. |
| `wsl.info { distro, share?, command? }` | `WslInfo` `{ distro, claude, path, home, claudeHome, mountRoot }` or null: the probe (`PROBE_SCRIPT`, through the user's interactive login shell, which starts the distribution; 60 s), asked once per distribution (by its lower-case name) and host as `WslDistros.info` asks it; `claude` is null when the only one is the Windows one under the mount root. |
| `wsl.isClaude { distro, pid }` | Whether `<share>\<distro>\proc\<pid>\cmdline` is a Claude Code's (`looksLikeClaude`). |
| `wsl.stopClaude { distro, pid }` | `stopped` or `failed`: never a process that is not a claude (`failed` without signalling); else `kill -s INT`, `INT`, then `TERM` in the distribution, each followed by up to 3 s of waiting for its `/proc` folder to go. |
| `wsl.keep { distro, share?, command? }` (version 2) | `WslDistros.keep`: starts the distribution and keeps it running (`wsl.exe -d <distro> -e sleep infinity`, hidden) until `wsl.release`, then probes it afresh (a probe from before the start is dropped) and answers as `wsl.info`. A distribution kept already is not started again. Reframe's "Start" beside a stopped distribution in the session list. |
| `wsl.release` (version 2) | `WslDistros.release`: ends every keeper this host started (for any wsl.exe and share); `null`. A shell calls it when it quits. |
| `wsl.parsePath { path, share? }` | `parseWslPath`: `{ distro, path }` for a folder under `share`, `\\wsl.localhost` or `\\wsl$` (any case, either slash), else null. |
| `wsl.windowsPath { distro, path, share }` | `wslWindowsPath`: the Linux `path` as a Windows path under `share`. |
| `wsl.linuxPath { path, distro, mountRoot, share? }` | `linuxPathOf`: a drive path under `mountRoot` (`C:\x` → `/mnt/c/x`), the distribution's own folder as its Linux path, else null. |
| `history.prepare { backend, cwd, home, root, ids }` | The helper's `prepare` `results` (per chat `{ ok: true, id, plan, sha256, files, bytes, operation }` or `{ ok: false, id, error, code? }`), each chat planned in `<root>\operations\<random UUID>`. |
| `history.retire { backend, cwd, home, jobs: [{ prepared, mode: archive \| delete, metadata }] }` | The helper's `retire` `results` (`{ ok: true, id, archive?, sha256? }` or a failure; `code: chat_active` for a chat that runs). |
| `history.recover { backend, cwd, home, root }` | The helper's `recover` result `{ entries, warnings, restored }`. |
| `history.restore { backend, cwd, home, id, operation, archive, sha256 }` | null once restored. |

`wsl`: `share` and `command` (`{ file, prefixArgs, env }`, as `wslCommand` gives it) replace the share and wsl.exe;
without them, the host's `REFRAME_WSL_SHARE` (else `\\wsl.localhost`) and `REFRAME_WSL_EXE` (else
`%SystemRoot%\System32\wsl.exe`; a `.js`/`.cjs`/`.mjs` stand-in runs by `REFRAME_NODE`; the Rust host has no
fallback for a script without it and then finds no distributions). wsl.exe runs hidden with `WSL_UTF8=1` (10 s for
the lists and signals). `distro` must be a plain name (no `\`, `/`, `.` or `..`). Not served (yet): keeping a
distribution running (`keep`/`release`, which need a keeper process tied to the shell's life) and the takeover
helpers `terminalOf`, `shellsOf`, `idle` (stage S12). Real WSL is not exercised in CI (the conformance tests use
`test/fake-wsl`); the path and parsing rules have unit tests in both languages.

`history` wraps `maintenance/history_backend.py` unchanged (it is not ported): the host runs
`<REFRAME_HISTORY_PYTHON> -I -B <backend> <command> --home <home> …` hidden, in `cwd` (reframe's profile folder),
with `TEMP`/`TMP` set to `REFRAME_RUNTIME` when set, the job list as JSON on its input for `prepare` and `retire`,
and no time limit (a job runs as long as it needs). The Python is the host's own environment's, never the request's:
absolute, and only with `REFRAME_HISTORY_HELPER_SHA256` set (the helper itself verifies its thread-cleanup helper,
`REFRAME_HISTORY_HELPER`, against it); otherwise `io` with reframe's message, nothing run. `backend` must be an
absolute path to a file named `history_backend.py`; `root` an absolute folder not on drive C: (`isArchiveRoot`);
`cwd` absolute. A helper that fails answers `io` with its `error` (else `Chat operation incomplete (<command>).`);
one whose output is not its JSON, `io` starting `Chat operation failed; originals/recovery receipts are kept.`.
The caller chooses `root` (reframe: the archive root setting, `REFRAME_ARCHIVE_ROOT` or `<userData>/archives`) and
applies the results to the state (removing retired chats, recording archives) itself.

**`overview` (version 2; the Rust host only).** The activity index behind the WPF shell's Overview pane, built from
thread activity (Claude Code transcripts `<home>/projects/<project>/<session id>.jsonl`), not from repositories (the
Rust host: `rust/reframe-transcripts/src/overview.rs`). The Node host does not offer it (the Overview is the WPF
shell's). Footprint first: the index is built by one worker thread in background mode
(`THREAD_MODE_BACKGROUND_BEGIN`: lowest CPU, disk and memory priority), streaming each transcript through a 64 KiB
buffer (a line over 4 MiB is skipped, not parsed), pausing 5 ms between transcripts, and waiting while any session the
host follows is `busy`. Per transcript it remembers the offset read and a fingerprint of its first KiB, so afterwards
only appended lines are read; a transcript that got shorter or starts differently is read again from its start (its
earlier counts replaced). A line not finished yet (no newline) is read next time; a line that is not JSON is counted as
skipped. The first pass may take as long as it takes. After it, the worker reads again only when configured anew (at
start) and once per closed day: it sleeps until the next local midnight and reads at the first moment after it with no
session busy. No watchers and no other timers. A transcript that is gone keeps its activity (`gone: true`).

What is counted, per local day (Windows' time zone at the time of the event), per transcript: **prompts** (`user`
lines whose content is text or an image, not tool results, `isMeta` or local command output), **turns** (assistant
messages, one per message id however many lines it takes), **sessions** (on the day of a transcript's first prompt
or turn), **active minutes** (distinct minutes with a prompt or turn), assistant turns per **model** and tool uses per
**kind** (`edit`: Edit, MultiEdit, Write, NotebookEdit; `bash`: Bash, BashOutput, KillShell, PowerShell; `read`: Read,
Glob, Grep, LS; `web`: WebFetch, WebSearch; `other`). Sidechain lines are not counted. Per transcript also its first
`cwd` (the folder), its title (the latest `custom-title`, else the latest `ai-title`) and when it was last active. No
prompt text is ever kept. The cache is one JSON file (`{ schema: 1, firstPassComplete, lastPassDay, files: { path: {
provider, sessionId, offset, fingerprint, …, days: { "YYYY-MM-DD": counts } } } }`), saved (to `<file>.tmp`, then
renamed) after every 64 transcripts read and at the end of a pass, so an interrupted pass resumes; a cache of another
schema is dropped and built again.

| Method | Result |
| --- | --- |
| `overview.configure { cache, homes: [{ provider, home }] }` | Status (as `status`). `cache` is an absolute path in the profile (reframe: `<userData>/overview.json`); `homes` the Claude Code folders, one per provider whose transcripts live apart. A new configuration loads that cache and starts a pass; the same one again does nothing. Not for observers. |
| `overview.status {}` | `{ state, firstPassComplete, filesDone, filesTotal, bytesRead, lastPassDay?, lastPassMs?, lastError? }`, `state` being `unconfigured`, `indexing`, `paused` (a session is busy) or `idle` (until the next day). |
| `overview.summary { year? }` | `{ from, to, days: [{ date, prompts, turns, sessions, activeMinutes }], totals, streaks: { current, longest }, years }`: the days with activity in `year`, or in the 365 days up to today without one; streaks are days in a row with a prompt (over all time; `current` counts up to today or yesterday); `years` has activity, newest first. |
| `overview.threads { limit? }` | `{ threads: [{ sessionId, provider, title, titleSource, folder, turns, prompts, activeMinutes, lastActive, gone }] }`: the most active transcripts (most turns, then latest), at most `limit` (10, up to 1000). |
| `overview.breakdown { year? }` | `{ from, to, providers, models, tools }`: turns per provider and model, tool uses per kind (every kind, zeros included), in the range as for `summary`. |
| `overview.timeline {}` | `{ months: [{ month, sessions, prompts, turns, activeMinutes, folderCount, folders: [{ folder, sessions, prompts, turns, activeMinutes }] }] }`, newest month first, folders by turns. |
| `overview.usage { hours? }` (version 2) | `{ from, to, filling, updatedAt, missing, providers: [{ id, window, resets, unknownModels, threads, cells }] }`: per UTC hour, thread and model token use and estimated share of the weekly quota over the last `hours` (1 to 840; default 24; `from`/`to` unix seconds on UTC hour boundaries; `id` is `openai`, `claude` or `gemini`). `window` is `{ start, reset, used, at }` for the active weekly window or null without a reading; `resets` are window start times inside `[from, to)`; `unknownModels` lists models priced as their provider's regular top model; `threads` maps each thread key to `{ name, sessionId, gone }`; each cell has `{ hour, thread, model, requests, input, cached, written, output, units, percent, since? }` (`percent` is null without a window reading or in an uncovered gap after a window's end; `since` is the slice's start when a window start or end divides the hour, omitted when equal to `hour`). `missing` includes `"wsl"` when any WSL thread is present. Observers may ask it. |
| `overview.capture { sessionId }` (version 2) | `{ saved }`: reads `sessionId`'s files (Claude, ChatGPT or Gemini) off the event loop and writes the ledger durably before answering `{ saved: true }` (`saved: false` if unconfigured; `io` on save failure). Primary only (forbidden for observers). |

Version 2 keeps a separate per-hour token ledger in `<profile>/quota-usage.json` (schema 2: path-free opaque keys
`<session id>` / `<session id>/<helper>` / Gemini conversation id, written whole via a temporary file under
`<profile>/quota-usage.json.lock`, 35-day retention, damaged file started anew while transient read errors fail
without overwriting; never keeps prompt text, account identity or paths). Claude and ChatGPT transcripts (with moved
`history/history.jsonl` and `<session id>/subagents/`, skipping `forkedFrom` lines) are scanned backwards; Gemini
conversations (`<agy home>/conversations/<id>.db`) are read read-only through Windows' `winsqlite3.dll`. On first
use, the last 8 days are filled in the background at background priority (`filling: true` meanwhile); thereafter a
thread is refreshed when it stops working, exits or is disposed, and changed files are brought up to date when
`overview.usage` or `overview.capture` is called. Weekly quota readings and resets are kept for 35 days in
`<profile>/quota.json` (`providers.<id>.history`).

Every read method (`status`, `summary`, `threads`, `breakdown`, `timeline`, `usage`) answers from the index as it is
(during the first pass, what was read so far); observers may ask them (`configure` and `capture` are primary-only).
Footprint measured on fixtures (`cargo test -p reframe-transcripts --release -- --ignored --nocapture
footprint`): see the pull request that added it.

**`monitor` (version 2, since 0.11.0-claudegpt.38, warnings since 0.11.0-claudegpt.40; the Rust host only).** What each running session uses, for the
WPF shell's per-thread meters (`rust/reframe-host/src/monitor.rs`, `rust/reframe-conpty/src/usage.rs`). Each session's
process starts suspended in a job object of its own (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`, so a launcher that asks
`CREATE_BREAKAWAY_FROM_JOB` still leaves it; closing the job ends nothing), so everything it starts is counted, also
once the process that started it ended. A session that got no job (Windows refused) is left out. Nothing is sampled
between calls: the caller decides how often (the WPF shell: every 3 s while a window shows).

| Method | Result |
| --- | --- |
| `monitor.sample {}` | `{ sessions: { <id>: { cpu, memory, gpu, processes: [{ pid, name, cpu, memory, gpu, startedAt }] } } }`: per running session, `cpu` the percent of the whole machine (every logical processor) its job used since the previous sample (0 at its first), `memory` its processes' private bytes now, `gpu` the sum of its processes' GPU use in percent (Windows' `GPU Engine` counters, each process's busiest engine type, as Task Manager; 0 without counters or at the first sample); `processes` the job's live processes (`name` the executable's file name, `startedAt` ms since 1970). Read on a worker thread; observers may ask it. |
| `monitor.warnings {}` | `{ warnings: [warning] }`: the warnings raised and not cleared yet, oldest first. Observers may ask it. |
| `monitor.kill { id }` | `{ killed }`: ends what warning `id` is about, its process and what that started (members of the session's job, matched by id and creation time), or an ended session's leftovers; `killed` counts the processes ended. The warning is cleared. `not-found` if there is no such warning or its session is no longer watched. The primary only. |

Every 15 s the host checks each running session's job (and those of sessions that ended, until nothing they started
runs) on a worker thread (`rust/reframe-host/src/warnings.rs`), and raises a warning once when:

- `cpu`: a process the session started (not its own) has used at least 0.8 of a core for 10 minutes without a break;
- `scan`: a search tool (`grep`, `egrep`, `fgrep`, `rg`, `find`, `fd`, `findstr`, `where`) whose command line names a
  whole disk (`/`, `\`, `C:\`, `C:/`, `C:`, and for the Unix tools `/c`, `/mnt/c`) has run for 2 minutes;
- `leftover`: processes the session started still run 60 s after it ended (one warning for them all).

A warning is `{ id, sessionId, kind, pid, name, since, at, message }` (`since` when the condition began and `at` when
it was raised, ms since 1970; `message` a sentence for people), with `commandLine`, `cores` and `startedAt` for `cpu`
and `scan`, and `processes` (how many) for `leftover`. It is told to the primary and every observer as
`{ type: "svc-event", service: "monitor", event: "warning", data: warning }`, and once what it is about is gone (or
was killed) as `event: "cleared", data: { id }`. A reframe that attaches asks `monitor.warnings` for those raised
before.

**`commits` (version 1).** The commits threads made (docs/manager-work-spec.md), from `<profile>/commits.jsonl`. Observers may ask.

| Method | Result |
| --- | --- |
| `commits.share {}` | `{ managers: [{ id, own: { product, tests }, others: { product, tests } }] }`: per manager (`id` is its thread) the changed lines, added plus deleted, of product code and of tests committed in the last 7 days by itself (`own`) and by its workers and service threads (`others`). Copies (cherry-pick, rebase), squash merges and commits that are not known count for nobody. A manager without any is left out. `io` when the record cannot be read. |

**`running` (version 1).** What each thread keeps running beside its conversation, as its client tells it (docs/chat-threads-spec.md, part B). Observers may ask and are told.

| Method | Result |
| --- | --- |
| `running.list {}` | `{ sessions: [{ sessionId, work: [{ id, kind, description, command, since, until, output }] }] }`, the oldest work first. `kind`: `shell`, `monitor`, `agent` or `other`; `since` and `until` (when a monitor or timer ends by itself) in ms since 1970; all but `id`, `kind` and `since` may be null. An empty `work` says that nothing runs; a session that is missing told nothing yet. |

Event `running.changed { sessionId, work }`: that session's list is another one.

## Hooks

`POST /hook/<encodeURIComponent(sessionId)>/<event>` with `X-Reframe-Token: <hooks.token>`, where `event` is
`UserPromptSubmit`, `Stop`, `StopFailure`, `Notification`, `PreCompact`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `StatusLine` or (the Rust host) `OpenThread` and `SalesPage`; the body is Claude Code's JSON (at most 1 MiB). The
answer is `{}` with 200, 404 (not POST or not that path, or another event), 403 (token) or 400 (an id that does not
decode). The hook goes to the attached reframe; without one, up to 200 (status lines and `OpenThread` excepted) are held for the next.
`PreCompact` stays in the host: its answer is 200 with an empty body, as Claude Code would take a text for instructions to
the summary, and it is neither passed on nor held. The tool events stay in the host too: a `PreToolUse` of the
main conversation makes an `idle` session `busy`; `PostToolUse` and
`PostToolUseFailure` tell it when a shell command of a thread is over (the record of commits below).
`SalesPage { url, page }` tells of a page that sells something (`rust/reframe-services/src/pages.rs` lists them), which a
client of the thread wanted to open in the user's browser: the page gate, `page-gate\rundll32.exe` first in the PATH of a
Windows thread, did not open it. The spawn plan names the gate's file (`<session id>-pages.txt`: the hook's address and
the token) in `REFRAME_PAGES`, and says what the environment is `without` that file (null: not set): when the caller cannot
write it, the thread starts with that and no gate. The route of a thread reframe itself was started from is never passed on. A sales page the gate cannot tell of opens, with the reason in `host.log`. The shell shows each page of a thread once while its process runs, with a click that opens it.
`OpenThread { name, prompt, provider, folder, model }` asks the attached shell to open a thread for the session that
posted it: the WPF shell creates it as its New session dialog would (the provider's remembered choices, the opener's
folder unless `folder` is given), places it in the window showing the opener and starts it with the prompt after a line
naming the opener and its provider.

## Lifetime and quitting

reframe leaves its host in one of two ways (`PtyHostClient.stop`): `keep` closes the connection, and the sessions go
on until the next reframe takes them over; `end` sends `shutdown`. A host with no reframe attached and no session
running for 10 s exits. A connection that closes closes its views. A dead host's sessions are gone; reframe starts
a new host (at most 3 times in a minute).

**Which host a reframe uses.** A reframe attaches to a running host of the profile whose `protocol` it speaks and
whose `kind` is the one it is configured for, and takes its sessions over. A running host of the other kind (or of
another protocol) is left alone: it keeps serving its sessions, which stay out of this reframe, and exits when its
last session ended. New sessions go to the configured host, started if none runs.

The native shell (`wpf/`, `ShellAttach`) attaches to every running host of the profile's protocol. One that plans
starts (`launch` version 2) is its host, as above; one that does not (a host from before 0.11.0-claudegpt.31, kept
running across the update) is attached only for the sessions it runs, beside a Rust host started for new and resumed
sessions, and is let go (closing the connection) once it runs none of the open sessions, so that it exits by itself.

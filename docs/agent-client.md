# Reframe Agent (Windows preview)

The runtime belongs to the thread, not its provider. **Native CLI** remains the default, including Antigravity. Choose **Reframe Agent** in New Session and enter a full API model ID. That route uses the Rust library in `reframe-host` and WPF ChatView, with no terminal, Node, Bun, or CLI child for inference. No provider fallback or conversion of existing histories is performed.

## Recovery without the GUI

Download the `reframe-agent-win-x64` artifact from the Windows CI run for the same commit, extract the executable, open a terminal in the original workspace and run:

```powershell
reframe-agent.exe --provider chatgpt --model gpt-6.2-sol
reframe-agent.exe --provider chatgpt --model gpt-6.2-sol --resume '<profile>\agent-sessions\<conversation-uuid>.jsonl'
reframe-agent.exe --provider anthropic --model claude-haiku-4-5 -p 'Reply OK.'
```

Close the source thread before taking over. `--session-dir DIR` chooses a new session's directory (default `%USERPROFILE%\.reframe-agent\sessions`). The workspace and provider must match; histories are append-only and locked during use. Resume supports Reframe Agent JSONL, not arbitrary CLI histories. Partial records or unresolved tool batches stop recovery rather than repeating actions. Preserve the file and inspect actual effects before starting a new session. `/compact` retains original records; the summary is historical context, not a fresh instruction. `/goal TEXT`, `/goal clear`, `/SKILL arguments` (user `skills/<name>/SKILL.md`) and `/exit` are available in the console. `-p` and redirected input never approve tools.

- ChatGPT: run `reframe-agent --login-openai` and complete the browser prompt within five minutes (localhost port 1455). CLI and host share a Windows-user DPAPI-encrypted record in `%LOCALAPPDATA%\ReframeAgent\openai.dpapi`, not the Codex desktop login. Repeating sign-in replaces only this record after success. No plaintext fallback, manual callback paste, ID-token exchange for a secondary key, or desktop credential import. The access token is renewed near expiry under an exclusive lock. Explicit `CODEX_API_KEY` and `CODEX_ACCOUNT_ID` (or `CHATGPT_ACCOUNT_ID`) take precedence. Use a base ID; the proxy’s suffixes are not direct model IDs. No local proxy or Codex helper is started. Never pass credentials as command-line arguments.
- Anthropic: separately billed direct Messages API using `ANTHROPIC_API_KEY` only. Keep subscription threads on Native CLI. The Rust client does not read or refresh the Claude CLI’s login.
- Gemini: direct Google API model and `GEMINI_API_KEY`, not the agy login or quota. No Antigravity alias translation. The direct API may be billed separately.

`--models` prints the same offline Codex catalog used by New Session (OpenClaude `providerConfig.ts` aliases and `integrations/models/gpt.ts` limits), not live account entitlements. Pick a model and optional effort or enter a newer exact base ID such as `gpt-6.2-sol`. An override clears the picker effort; the CLI accepts `--effort`. `/models`, `/model`, `/status`, `/effort` and `/context` inspect local state. `/usage` explicitly fetches Codex quota (`codexUsage.ts`); reset times are Unix seconds and unknown labels are anonymized. These results stay out of model history and appear until the next submission in chat.

A turn includes global CLAUDE.md and workspace CLAUDE.md/AGENTS.md when present. Only work in a directory you trust with the selected provider. Every tool requires approval; an approved shell is not sandboxed. The Read/Write/Edit/Grep/Glob tools handle bounded UTF-8 data within the workspace; Read before replacing an existing file. Bash and PowerShell commands run in the foreground. Agent runs an isolated same-model read-only search, with a separate read ledger. In the GUI the host dispatches thread tools through its existing handlers; an accepted request does not imply the UI completed it.

For explicit, trusted stdio MCP servers and synchronous Bash command hooks, pass `--config <file>` or set `REFRAME_AGENT_CONFIG` to an absolute file path for the host. This enables executable code. Do not put credentials in the file. The CLI asks before enabling it, the host asks per turn. Configuration example:

```json
{"mcpServers":{"example":{"command":"D:/Tools/example.exe","args":["--stdio"]}},"hooks":{"PreToolUse":[{"matcher":"Write|Edit","hooks":[{"type":"command","command":"exit 1"}]}]}}
```

`/skills` and `/commands` list user and project skills and namespaced Markdown commands. Project skills take precedence; restricted frontmatter and argument substitution are supported, not inline shell execution or privilege overrides. Text Read uses one-based line numbers and continuation offsets; project guidance is loaded verbatim without granting edit authority.

The explicit config accepts `permissions` with `deny`, `ask`, `allow` lists of whole tools or MCP server names, and `defaultMode` of `default`, `plan` (Read/Glob/Grep only) or `dontAsk` (unmatched tools denied). Unsupported selectors and modes stop configuration before commands start. Local allow rules do not replace action approval.

This is not a drop-in replacement for a separately managed CLI's enforcement hooks, plugins or permission settings. Keep native sessions for workflows requiring those integrations. In particular, foreground process cancellation is best effort, not Windows Job Object containment. Host cancellation shuts down the turn’s HTTP pool. DNS, TCP connect and independent OAuth exchange can still wait for their own timeouts. No background shell, dynamic MCP refresh, or native archive/move/fork migration is claimed.

## Delivery plan

**Acceptance target:** OpenClaude + tweakcc-fixed + lobotomized-claude-code − claude-code-proxy. Deliver one shared Windows Rust engine, linked into `reframe-host` for native WPF threads and into a portable `reframe-agent.exe` for recovery. The artifact and the embedded engine must work without the GUI, proxy, Codex helper, Node or Bun for inference. Tools and extensions may have their own runtimes. Native CLI stays selectable per thread and is the default, including agy for Gemini. No silent provider changes, generated client identities, or reinterpretation of a failed request as consent to retry.

### Baseline and change control

- Compare against [OpenClaude 0.39.0, 2fb88b8](https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78), not an inferred clone of an official binary. Use its registries, build flags, source and tests together: `src/tools`, `src/commands` and `src/services/api` include helpers, tests and conditional features, not just public entry points. Track every reachable feature or explicit platform difference; a directory count is not a parity score. Review changes reported by the two-hour upstream watch before moving the pin.
- The adopted Windows reference is Claude compatibility **2.1.336**, tweakcc-fixed **2.9.44** (`45c64c676ff42885acd5f8be24b786e5fcd584f6`), lobotomized-claude-code `50afbbec5207d8edb56af495761521c4e90a6600`, local profile `auth2-prot1`. Keep Rust versioning independent. Compare the selected profile, not every available patch or the older standalone installation. Its manifest contains 19,016 selected IDs, including 9,572 tool-result, 2,266 slash-command and 1,423 system-reminder IDs. These are selection counts, **not** 19,016 different behaviors or verified ports.
- The first versioned hash comparison found 18,040 unchanged, 754 replaced and 194 empty entries. All 18,988 applied hashes matched trimmed profile bodies. Another 28 selected IDs lacked applied hashes; do not infer their behavior or classify them as empty. This measures the adopted profile, not Rust parity.
- For each batch record upstream paths and fixtures, Rust/UI counterparts, passing evidence, and deviations with reasons. Distinguish native alternatives, disabled-by-default behavior, and unimplemented work. Keep synthetic fixtures free of real tokens, instructions and conversation data. Do not copy native installer, PE or bytecode patch machinery into the Rust runtime.

### Implementation order and exit checks

1. **Finish direct providers and the model picker.** Start with `codexDispatch`, `codexShim`, OAuth, usage, model discovery and context-window tests. Share the catalog and effort selection between host and CLI; resolve variants only when actually offered. Exercise refresh contention, cancellation during a stalled stream, malformed and incomplete streams, quota errors and tool continuation without replay. Check an isolated direct host turn followed by CLI resume with no proxy, then test model selection without a proxy catalog. Verify API-key absence and separate billing for Gemini and Anthropic; keep Claude subscriptions native. Track remaining upstream adapters separately rather than treating three routes as full coverage.
2. **Port the effective prompt and settings profile alongside enforcement.** Classify selected IDs by actual change against the pinned source: unchanged, replaced, intentionally empty, superseded or platform-only. Apply text at its original system, tool, reminder, skill or command boundary, not as one giant prompt. Preserve the local action-scope and truthful-reporting changes, destructive-Git warning and untrusted-display-name warning. Exercise empty reminders, numbered reads, honest rewind, title/session memory, summarize-from-here, worktree and model-at-effort settings. Compare generated synthetic requests and visibility across normal, compacted, resumed and child turns. Keep secrets and local configuration out of the repository.
3. **Permissions, hooks, MCP and plugins.** Resolve configuration precedence, workspace trust, deny/ask/allow and plan/edit modes before enabling additional execution surfaces. Port the hook event registry, matchers, structured decisions, timeouts and lifecycle. Add nonblocking MCP discovery, tool search, list changes, resources, authentication, remote transports, and plugin load/reload. Prove a denied call never starts, an approval cannot migrate across turns, commands cannot evade required execution gates, and a disconnected or stalled extension releases its owned resources.
4. **Complete tools and orchestration.** Reconcile each registered tool, including notebook editing, PDF/media, search/fetch, LSP, questions, plans, worktrees, task lists, monitors, background shells, output/stop, workflow, team and messaging tools. Preserve approval and cancellation across child tasks. Implement upstream skill/command discovery, slash commands, agent definitions and model selection, durable goals and scheduling integration. Test real synthetic workspaces, partial failures, bounded output, process-tree exit and no orphan work after host handover. Check both interactive and noninteractive recovery behavior.
5. **Session continuity.** Finish native JSONL branch selection, retained compact segments, large histories and attachments. Implement fork, move, rewind, export, archive and restore with conversation data, task ownership, images and history kept together. Compare model-aware compaction and session memory against upstream. Round-trip a synthetic long session from host to CLI and back; check interrupted writes, simultaneous writers, wrong workspace/provider, no action replay and source preservation. Never experiment on live profiles.
6. **Qualify WPF and memory.** Run locked Windows CI for the integrated head. Inspect CI captures and use the exact packaged app in a disposable Windows Sandbox with WinApp and a fresh guest-local profile. Check provider/runtime switching, missing keys, effort, stream rendering, approvals, cancellation, queueing, restart and history actions. Use isolated host tests for live provider turns, not guest or host desktop automation. Compare equivalent isolated native and Rust workloads at idle, first turn, tool use, long history and multiple concurrent threads. Report private commit and working set separately, shared versus per-thread cost, peak and post-close retention, and any excluded processes. A single short host sample cannot establish savings.
7. **Handoff and maintenance.** Reconcile the ledger against both binaries at the same SHA, including remaining upstream-only gaps. Give the Reframe manager verified artifacts, measurements, recovery instructions, and any unresolved decision. Manager owns audit, merge, release, rollout and rollback; keep existing proxy consumers undisturbed. Only after conversion is complete, move the idle ClaudeGPT maintenance task through Tasks → Move, update its reporting target, and verify ID, history, schedule and watch continuity. Do not replace or duplicate it. Keep the OpenClaude watch separate.

**Definition of done:** both entry points meet the source-derived acceptance checks, applicable customizations are accounted for, the direct route is independent of the proxy, memory and interaction evidence is attached, and every remaining difference is explicit. A green build, partial native fallback, or a successful single provider turn is not completion.

## Parity ledger

Target: OpenClaude 0.39.0 at `2fb88b8` plus the applicable tweakcc-fixed and lobotomized-claude-code changes, without claude-code-proxy. `--version` separates the Rust package version from the **2.1.336** Claude compatibility baseline for the patches. This is version tracking, not a claim to be the native binary. No custom User-Agent override. Native Reframe consumers remain independent of this port.

Ported means code exists, not that it has passed live qualification. Verified entries name the limited evidence; partial rows are not parity sign-off.

| Capability | State | Evidence or gap |
|---|---|---|
| Shared Rust library, WPF host, portable CLI | Verified (8412c3f) | Synthetic named-pipe host, approval, CLI resume; prior provider transport only. |
| Direct Codex request, strict tool schemas, stable history, SSE | Ported, partial | Source-derived fixtures; browser OAuth with isolated Windows storage or explicit environment credentials. Require terminal event before tools. Browser OAuth verified at `3bf41f9`; direct usage, tool continuation and cross-resume verified at `2bf5bb2`. Live refresh, discovery and variants not yet verified. |
| Gemini and Claude | Ported, partial | Explicit API keys only; native by default. Separate billing and absent-key state in picker. No live direct-key qualification. |
| File tools, foreground shells, thread tools | Ported, partial | Previous Read smoke. Image Read (2 MiB signature check, one per batch), notebook v4 sources only. No notebook edits, PDF or background shell yet. |
| Native Claude JSONL | Ported, partial | `--import-claude STOPPED.jsonl` in matching directory creates a new UUID, never modifies source. Linear active lineage only, 64 MiB input, no preserved segments or archive discovery. |
| Move, fork, archive, recovery across profiles | Not yet | Agent-only same-directory resume is separate. |
| Hooks, permissions, plugins, MCP | Ported, partial | Explicit synchronous hooks and stdio fixture verified at 8412c3f. Full event set, policy settings, plugins, dynamic discovery and remote transports not yet. |
| Skills, commands, goals, subagents | Ported, partial | Manual skills, goal loop, read-only child; command and agent catalog not yet complete. |
| Compaction, context, memory | Ported, partial | Synthetic 130,656,073-byte compacted history resumed at 8412c3f. Model-specific budgets and matched long-running comparison not yet. |
| tweakcc-fixed and lobotomized patches | Not yet complete | Scope and provenance guidance adapted; per-patch comparison pending. |
| WPF runtime selection and chat | Ported, partial | Native ModelToggles.Fill remains separate from explicit API IDs. Guest interaction checks pending. |

### Native Reframe integration replacements

These replace Reframe-owned relays only. User-configured OpenClaude hooks, especially PreToolUse enforcement, are a separate requirement.

| Native integration | Rust agent path | Remaining check |
|---|---|---|
| Busy, idle, stop, prompt hook relay | `agent` submit/approve/done events and `AgentStatus` | Queue and disconnect behavior in WPF |
| Statusline context meter and model badge | Session status at open and after main responses or compaction, including cached input | Check live rendering; absent usage hides meter |
| Per-thread Node MCP for Reframe tools | `Bridge::schemas/call` uses `threads::answer` in process | End-to-end dispatch, task ownership and replies |
| Transcript-tail model and effort sync | Host status carries resolved model and effort to the agent badge | Verify resume and changes, exclude native background reconciliation |
| PTY typing for messages, goal, model and effort | Direct submit and launch parameters; goal handled by Session | Complete typed control changes and queued delivery |

## Port decisions and evidence

[Windows CI at 2bf5bb2](https://github.com/Darkaxt/reframe/actions/runs/50164601704): 198 Rust and 699 WPF tests passed, one Rust test ignored. With isolated profiles and no API-key environment, the packaged CLI listed the catalog and refused missing Anthropic and Gemini keys. The authenticated host fetched direct quota without appending it to JSONL, approved exactly one synthetic workspace Read and received the expected GPT response. After clean host shutdown, the CLI resumed that file and repeated the exact answer without another tool call. This tests the pipe and console, not WPF interaction.

[Windows CI at 3bf41f9](https://github.com/Darkaxt/reframe/actions/runs/50156909634): 191 Rust and 687 WPF tests passed, one Rust test ignored. The portable CLI completed user-operated OpenAI OAuth. The packaged host then used that separate encrypted login in an isolated workspace with no environment credentials, returned the exact requested streamed text from `gpt-6.2-sol`, wrote three JSONL rows, used no tools and exited cleanly. The earlier proxy-based tool and resume smoke below is historical; it does not qualify those paths on direct Codex.

Reference: [OpenClaude](https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78), especially the repeated-tool-failure guard, streaming conversion and tool contracts. The port counts failures once per batch, checks stream completion before tool execution, and limits tool output, active history, UI preview and transcript rendering. The host drops the turn's runtime at idle; resume scans JSONL incrementally, not a second in-memory transcript. The active context guard is a conservative byte threshold, not a model-specific token guarantee.

ClaudeGPT review: keep explicit routing (the earlier prototype’s proxy headers and variants do not belong on direct requests), no partial-stream replay, distinction between maintenance summaries and user authority, and bounded tail reads for the context meter. Do not port executable repacking, environment aliases, PTY paste delays, native-client hook relays or duplicate rendered conversation trees. The compact action-scope guidance is adapted from [claude-code-proxy](https://github.com/Darkaxt/claude-code-proxy) `maintenance/windows/client-overrides` and `docs/compaction-provenance.md`.

In an isolated short Windows test of `9185825`, the authenticated host opened a session, requested approval for Read, streamed a fixture value via GPT, exited, and the standalone console resumed and returned the value without a second read. Host baseline/peak working set: 8,040,448 / 9,838,592 bytes. Console peak: 8,224,768 bytes. This excludes the proxy and WPF, and is not a matched long-session or heap comparison. Both Messages endpoints returned text deltas and a final stop in separate synthetic probes. Gemini live credentials, long-context behavior, full native CLI parity, and a production cutover need separate qualification. Track the port in [openclaude#1](https://github.com/Darkaxt/openclaude/issues/1).

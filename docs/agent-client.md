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

A turn includes global CLAUDE.md and workspace CLAUDE.md/AGENTS.md when present. Only work in a directory you trust with the selected provider. Every tool requires approval; an approved shell is not sandboxed. The Read/Write/Edit/Grep/Glob tools handle bounded UTF-8 data within the workspace; Read before replacing an existing file. Bash and PowerShell commands run in the foreground. Agent runs an isolated same-model read-only search, with a separate read ledger. In the GUI the host dispatches thread tools through its existing handlers; an accepted request does not imply the UI completed it.

For explicit, trusted stdio MCP servers and synchronous Bash command hooks, pass `--config <file>` or set `REFRAME_AGENT_CONFIG` to an absolute file path for the host. This enables executable code. Do not put credentials in the file. The CLI asks before enabling it, the host asks per turn. Configuration example:

```json
{"mcpServers":{"example":{"command":"D:/Tools/example.exe","args":["--stdio"]}},"hooks":{"PreToolUse":[{"matcher":"Write|Edit","hooks":[{"type":"command","command":"exit 1"}]}]}}
```

This is not a drop-in replacement for a separately managed CLI's enforcement hooks, plugins or permission settings. Keep native sessions for workflows requiring those integrations. In particular, foreground process cancellation is best effort, not Windows Job Object containment. Provider reads can wait until the next event or timeout. No background shell, dynamic MCP refresh, or native archive/move/fork migration is claimed.

## Parity ledger

Target: OpenClaude 0.39.0 at `2fb88b8` plus the applicable tweakcc-fixed and lobotomized-claude-code changes, without claude-code-proxy. `--version` separates the Rust package version from the **2.1.336** Claude compatibility baseline for the patches. This is version tracking, not a claim to be the native binary. No custom User-Agent override. Native Reframe consumers remain independent of this port.

Ported means code exists, not that it has passed live qualification. Verified entries name the limited evidence; partial rows are not parity sign-off.

| Capability | State | Evidence or gap |
|---|---|---|
| Shared Rust library, WPF host, portable CLI | Verified (8412c3f) | Synthetic named-pipe host, approval, CLI resume; prior provider transport only. |
| Direct Codex request, strict tool schemas, stable history, SSE | Ported, partial | Source-derived fixtures; browser OAuth with isolated Windows storage or explicit environment credentials. Require terminal event before tools. Live direct turn, OAuth onboarding/refresh, usage, model discovery and variants not yet verified. |
| Gemini and Claude | Ported, partial | Explicit API keys only; native by default. Separate billing and absent-key state in picker. No live direct-key qualification. |
| File tools, foreground shells, thread tools | Ported, partial | Previous Read smoke. Image Read (2 MiB signature check, one per batch), notebook v4 sources only. No notebook edits, PDF or background shell yet. |
| Native Claude JSONL | Ported, partial | `--import-claude STOPPED.jsonl` in matching directory creates a new UUID, never modifies source. Linear active lineage only, 64 MiB input, no preserved segments or archive discovery. |
| Move, fork, archive, recovery across profiles | Not yet | Agent-only same-directory resume is separate. |
| Hooks, permissions, plugins, MCP | Ported, partial | Explicit synchronous hooks and stdio fixture verified at 8412c3f. Full event set, policy settings, plugins, dynamic discovery and remote transports not yet. |
| Skills, commands, goals, subagents | Ported, partial | Manual skills, goal loop, read-only child; command and agent catalog not yet complete. |
| Compaction, context, memory | Ported, partial | Synthetic 130,656,073-byte compacted history resumed at 8412c3f. Model-specific budgets and matched long-running comparison not yet. |
| tweakcc-fixed and lobotomized patches | Not yet complete | Scope and provenance guidance adapted; per-patch comparison pending. |
| WPF runtime selection and chat | Ported, partial | Native ModelToggles.Fill remains separate from explicit API IDs. Guest interaction checks pending. |

## Port decisions and evidence

Reference: [OpenClaude](https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78), especially the repeated-tool-failure guard, streaming conversion and tool contracts. The port counts failures once per batch, checks stream completion before tool execution, and limits tool output, active history, UI preview and transcript rendering. The host drops the turn's runtime at idle; resume scans JSONL incrementally, not a second in-memory transcript. The active context guard is a conservative byte threshold, not a model-specific token guarantee.

ClaudeGPT review: keep explicit routing (the earlier prototype’s proxy headers and variants do not belong on direct requests), no partial-stream replay, distinction between maintenance summaries and user authority, and bounded tail reads for the context meter. Do not port executable repacking, environment aliases, PTY paste delays, native-client hook relays or duplicate rendered conversation trees. The compact action-scope guidance is adapted from [claude-code-proxy](https://github.com/Darkaxt/claude-code-proxy) `maintenance/windows/client-overrides` and `docs/compaction-provenance.md`.

In an isolated short Windows test of `9185825`, the authenticated host opened a session, requested approval for Read, streamed a fixture value via GPT, exited, and the standalone console resumed and returned the value without a second read. Host baseline/peak working set: 8,040,448 / 9,838,592 bytes. Console peak: 8,224,768 bytes. This excludes the proxy and WPF, and is not a matched long-session or heap comparison. Both Messages endpoints returned text deltas and a final stop in separate synthetic probes. Gemini live credentials, long-context behavior, full native CLI parity, and a production cutover need separate qualification. Track the port in [openclaude#1](https://github.com/Darkaxt/openclaude/issues/1).

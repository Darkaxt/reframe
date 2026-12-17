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

- ChatGPT: requires the separate local Messages proxy on 127.0.0.1:8317 with its existing sign-in. `--effort` is forwarded on this route. The executable never starts or restarts it. Use the full catalog ID including any variant.
- Anthropic: direct Messages API using `ANTHROPIC_API_KEY`, else `CLAUDE_CODE_OAUTH_TOKEN`, else the current native Claude subscription access token. No credential writes or refresh. Renew an expired login using its owner. No proxy token is inherited as a direct credential.
- Gemini: direct Google API model and `GEMINI_API_KEY`, not the agy login or quota. No Antigravity alias translation. The direct API may be billed separately.

A turn includes global CLAUDE.md and workspace CLAUDE.md/AGENTS.md when present. Only work in a directory you trust with the selected provider. Every tool requires approval; an approved shell is not sandboxed. The Read/Write/Edit/Grep/Glob tools handle bounded UTF-8 data within the workspace; Read before replacing an existing file. Bash and PowerShell commands run in the foreground. Agent runs an isolated same-model read-only search, with a separate read ledger. In the GUI the host dispatches thread tools through its existing handlers; an accepted request does not imply the UI completed it.

For explicit, trusted stdio MCP servers and synchronous Bash command hooks, pass `--config <file>` or set `REFRAME_AGENT_CONFIG` to an absolute file path for the host. This enables executable code. Do not put credentials in the file. The CLI asks before enabling it, the host asks per turn. Configuration example:

```json
{"mcpServers":{"example":{"command":"D:/Tools/example.exe","args":["--stdio"]}},"hooks":{"PreToolUse":[{"matcher":"Write|Edit","hooks":[{"type":"command","command":"exit 1"}]}]}}
```

This is not a drop-in replacement for a separately managed CLI's enforcement hooks, plugins or permission settings. Keep native sessions for workflows requiring those integrations. In particular, foreground process cancellation is best effort, not Windows Job Object containment. Provider reads can wait until the next event or timeout. No media, background shell, dynamic MCP refresh, or native archive/move/fork migration is claimed.

## Port decisions and evidence

Reference: [OpenClaude](https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78), especially the repeated-tool-failure guard, streaming conversion and tool contracts. The port counts failures once per batch, checks stream completion before tool execution, and limits tool output, active history, UI preview and transcript rendering. The host drops the turn's runtime at idle; resume scans JSONL incrementally, not a second in-memory transcript. The active context guard is a conservative byte threshold, not a model-specific token guarantee.

ClaudeGPT review: keep the proxy's scoped session/agent identity headers, variant IDs and explicit routing, no partial-stream replay, distinction between maintenance summaries and user authority, and bounded tail reads for the context meter. Do not port executable repacking, environment aliases, PTY paste delays, native-client hook relays or duplicate rendered conversation trees. The compact action-scope guidance is adapted from [claude-code-proxy](https://github.com/Darkaxt/claude-code-proxy) `maintenance/windows/client-overrides` and `docs/compaction-provenance.md`.

In an isolated short Windows test of `9185825`, the authenticated host opened a session, requested approval for Read, streamed a fixture value via GPT, exited, and the standalone console resumed and returned the value without a second read. Host baseline/peak working set: 8,040,448 / 9,838,592 bytes. Console peak: 8,224,768 bytes. This excludes the proxy and WPF, and is not a matched long-session or heap comparison. Both Messages endpoints returned text deltas and a final stop in separate synthetic probes. Gemini live credentials, long-context behavior, full native CLI parity, and a production cutover need separate qualification. Track the port in [openclaude#1](https://github.com/Darkaxt/openclaude/issues/1).

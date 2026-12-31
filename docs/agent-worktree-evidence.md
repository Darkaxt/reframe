# Session worktree comparison evidence

[Worktree contract](agent-worktrees.md) · [Operator guide](agent-worktree-guide.md) · [Evidence index](agent-client-evidence.md)

## Port decisions

Keep conversation identity, settings and permissions at the launch root. Change only the session's working directory. Unlike OpenClaude's `commands/cd`, `/cd` does not add an unrelated directory to the session's allowed roots: use an explicit workspace handoff for another project. This prevents a navigation command from expanding file access. Keep is the default even for apparently clean checkouts; an unreadable status is not evidence that deletion is safe. For stage ownership and attribution see [the stage contract](agent-progress.md).

Frozen 2.1.336 customization comparison (original and applied template hashes, not a running client): ten changed IDs in the main-session tool families. Hash differences identify replacements, not the original wording.

| Selected group | Decision against OpenClaude `2fb88b8` |
|---|---|
| `tool-description-enterworktree`, `tool-description-exitworktree` | Adapt the concise descriptions to verified named reuse without transferred removal rights, hook removal, possible branch retention, and waiting or keeping when jobs are active. Follow the pin's explicit user request and name-only contract. Instructions and memory cannot authorize a checkout. Do not advertise a path argument or `worktree.baseRef` setting absent from that contract. |
| `tool-parameter-enterworktree-{name,path,path-vcs-listed}`, `tool-parameter-exitworktree-{action,action-session-worktree}`, `tool-parameter-exit-worktree-discard-changes` | Name guidance replaced; other five templates intentionally empty. Keep the validation rule, omit path variants, and state loss and confirmation rules on the actual action and discard fields so they survive schema projection. |
| `tool-result-enterworktree-{now-working-message,use-exitworktree-to-leave}` | Shorten the status, but retain the pinned exit instruction in the result rather than relying on a separate template (empty in the selected profile). |
| Exit dialog, directory changes, setup and worktree settings | No selected wording change identified. One directory-change template lacked an applied row; its body matched the archived original hash. Child and background guidance belongs to the child execution checks in #406. |

## Official Windows reference: static evidence only

[#432](https://github.com/Darkaxt/reframe/issues/432) authenticated the official unmodified Windows CLI 2.1.336, SHA-256 `a0bbd1c23cde505be284a30ff06a2c2bb428a61d7fe0dbc3484c622b9e02508c`, with REA 7.2.0 inventory `ev_08396cc8742492a06dfc701b535ea18f58e8eed6206a52f963f51b89dd16e9ba`. The prior inspection hash-checked 4,258 indexed bodies; 4,154 bytecode bodies were not decoded. Exact inventory occurrence and archive offset were joined to the inventory node and body hash for modules 105, 912, 980, 1055, 1467 and 3067. The REA node is the evidence record, not a claim that the executable runs Node.js; these module IDs refer to the Bun inventory. The derived search index is not independent authenticated evidence.

| Module | Body offsets and observed markers |
|---|---|
| 1467 (archive offset `322513763`; body SHA-256 `39e5bdb1283a5557bd12df97f77b8d706ada9e62355d21f9233d36b4dbf020b1`) | Entry: name `132835`, optional marker `132927`, path-like key `133173`, optional marker `133181`, refinement `133474`, conjunction `133489`. This cluster is distinct from result fields at `140338` and `146560`. Exit: action `151394`, `discard_changes` `151566`, optional marker `151585`. |
| 105 | `baseRef` key `238375`, optional marker `238402`. |
| 912 and 1055 | `worktree.baseRef` accesses at `1217` and `65463`, respectively. |

The observations do not establish the binding, exact enablement conditions, accepted values, defaults, path or base semantics, or any running behavior. No runtime execution, bytecode decoding, or extracted code is included here.

## Authoritative pin and shared Rust comparison

- **Entry:** OpenClaude `2fb88b8` `src/tools/EnterWorktreeTool/EnterWorktreeTool.ts:24–46` separates optional `name` input from `worktreePath` in the result. Shared Rust [`enter_name`](../rust/reframe-agent/src/worktree.rs#L343) rejects other keys. A verified retained checkout can be reopened by name; observing or reusing its path does not transfer deletion rights. [#1171](https://github.com/Darkaxt/reframe/issues/1171) belongs to **WT-REF** in [#426](https://github.com/Darkaxt/reframe/issues/426): reconcile binding and enablement with the pin, and record why to retain name-only entry or verify applicable entry in both clients without ownership transfer or accepting an ambiguous/unverified checkout.
- **Exit:** OpenClaude `2fb88b8` `src/tools/ExitWorktreeTool/ExitWorktreeTool.ts:29–50` defines the action and optional discard input. Shared Rust [`exit_action`](../rust/reframe-agent/src/worktree.rs#L355) validates the keys and values; parsing the discard flag is not approval. Approval, identity and consumer checks are separate. The observed HEAD branch is not the owned deletion candidate; the Git path checks ownership and uses a compare-and-swap deletion guard for the owned ref.
- **Base:** The pinned `src/utils/settings/types.ts:631–663` has no `worktree.baseRef` setting. `src/utils/worktree.ts:353,404–409,1120` uses an internal base input from a separate caller. Shared Rust main-session entry has no `worktree.baseRef` setting; its Git base and network plan are previewed before approval. [#1172](https://github.com/Darkaxt/reframe/issues/1172) belongs to **WT-REF** in [#426](https://github.com/Darkaxt/reframe/issues/426): distinguish the setting from internal callers, and record why to retain pinned behavior or verify revision, network scope, existing ref preservation and unavailable-base handling in both clients.

WT-REF does not extend #402 permissions.

## Saved history comparison against OpenClaude `2fb88b8`

| Finding | Pinned reference (`src/`) | Reframe source comparison |
|---|---|---|
| [#1185](https://github.com/Darkaxt/reframe/issues/1185) · branch and fork | `commands/branch/index.ts`, `commands/branch/branch.ts:402–453,489–492`: named/default branch, `/fork` alias and shared files. | `workspace_history/switch.rs`, `console_worktree/history.rs` and `ShellController.WorkspaceHistory.cs` handle bare and named forms plus message UUID and optional `--before`; the new transcript references the source and shares the checkout without transferring deletion rights. |
| [#1186](https://github.com/Darkaxt/reframe/issues/1186) · history selection | `commands/resume/resume.tsx:472–549`, `commands/replay/replay.tsx:119–170`: bare picker and title lookup. | `console_worktree/history/picker.rs`, `workspace_history/commands.rs`, `AgentHistoryDialog.cs` and `ShellController.WorkspaceHistory.cs` distinguish exact UUID/title selection and list search, present duplicates for disambiguation and retain scope checks and manual cross-project handoff. |
| [#1187](https://github.com/Darkaxt/reframe/issues/1187) · replay | `commands/replay/ReplayTimeline.tsx:54–92,119–169`: overview, recent/all, selectable steps with duration, repeat, result and modified files. | `workspace_history/commands.rs` and `AgentReplayDialog.cs` render the recorded timeline with step inspection and cursor paging rather than just concatenating transcript text. Only recorded facts are available; missing fields are not inferred. |
| [#1188](https://github.com/Darkaxt/reframe/issues/1188) · saved-session removal | `commands/sessions/sessions.tsx:49–51,101–132,196–215`: inactive-session delete action, confirmation, cancel and failure. | `workspace_history/archive.rs`, `console_worktree/history/picker.rs` and `AgentHistoryDialog.cs` replace permanent deletion with a confirmed, reversible archive/restore action. The scope, selected identity, store and ownership are checked; no checkout deletion or ownership transfer. |

These comparisons are static source evidence, not branch QA, runtime verification, or parity sign-off. Verify both interactive clients against the integrated revision, including duplicate/UUID collisions, scope and inert handoff, branch metadata and unchanged checkout ownership, replay steps and stale cursors, and archive/restore confirmation, cancellation and protected-store refusals.

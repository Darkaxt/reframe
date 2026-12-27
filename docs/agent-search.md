# WebSearch — tool and provider selection (#399)

> The idea is to use "a native Rust Gemini API integration" and fallback on Brave free 1000 requests
>
> Instead of Stop and notify, would it be possible to leverage playwrith and use a normal search engine?

Use the accepted keyless DuckDuckGo adapter before considering a browser. Keep the [shared client contract](agent-client.md#delivery-plan), [registration census](agent-tools.md) and [stage criteria](https://github.com/Darkaxt/reframe/issues/399). This is a tool, not a change to the conversation model, billing settings or native CLI.

## Reference inventory → requirements

Source: [OpenClaude 2fb88b8 WebSearchTool](https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src/tools/WebSearchTool), including providers/index.ts, individual adapters and tests, UI.tsx, prompt.ts and src/commands/search. Tool use is inline in chat; no standalone application window. Use synthetic before/after transcripts for text and guest captures for interactive surfaces. Do not execute the official Claude reference.

| ID | Reachable behavior | Required counterpart |
|---|---|---|
| S1 | Deferred read-only Web Search; search hint, summary, query for classification, passthrough permission with allow suggestion | Eligible inventory, policy and hooks; show query, filters, route and potential cost before one-use approval, even with an allow rule. Never let a model specify an endpoint or key. |
| S2 | Strict query (minimum 2), optional string arrays allowed_domains or blocked_domains; missing query and conflicting filters are errors | Accept absent/null optional fields from strict providers. Match case-insensitive host or dot-delimited descendant, reject ambiguous URLs; filter source links locally even with provider-side filtering. |
| S3 | auto, native, explicit WEB_SEARCH_PROVIDER; unknown defaults to auto upstream | Native first when eligible in auto, otherwise configured registry order below. An explicit missing provider must not silently switch or spend. Show unsupported modes. Preserve best filtered-empty output and actionable keyless hints. |
| S4 | Codex Responses web_search, allowed filters, blocked -site terms, approximate timezone, completed message, call sources, annotations and errors | Use existing direct auth and selected model, isolated input, bounded stream, deduplicate citations; never expose tokens or silently treat a failed search as success. |
| S5 | First-party Anthropic web_search_20250305 up to 15 uses, supported Claude 4 Vertex and Foundry eligibility | Native tool only on a real supporting transport, stream queries and result blocks/errors. Coordinate unported provider transports with #372; do not pretend another provider implements them. |
| S6 | Auto 1: Exa API | Keyed; 15 default, 1–50, auto/instant/fast/deep-lite/deep/deep-reasoning; highlights and domain filters. |
| S7 | 2: Ollama | Configured local or hosted base and appropriate key; no cloud key to an unrelated origin. |
| S8 | 3: Firecrawl | Search, not scrape; configured key or base. |
| S9 | 4: Tavily | Keyed results and descriptions. |
| S10 | 5: You | Keyed web hits. |
| S11 | 6: Jina | Keyed search and snippets. |
| S12 | 7: Brave | Search subscription header, web results, never assume a key means free credit. |
| S13 | 8: Bing | Explicit subscription key and web pages; surface service unavailability. |
| S14 | 9: Mojeek | Keyed results using pinned adapter contract. |
| S15 | 10: Linkup | Keyed results using pinned adapter contract. |
| S16 | 11: Exa free | Keyless explicit Exa when no key, or auto; 4096-character objective and 800-character descriptions. |
| S17 | 12: DuckDuckGo | Keyless public search, parse links and snippets without a browser. Stop at denial, CAPTCHA or rate limit; do not turn a challenge into an empty success. |
| S18 | Explicit AnySearch | Optional key, 1–10 results, default 10. |
| S19 | Explicit Keenable | Optional key; not in auto. |
| S20 | Explicit AI/ML Toolbox | web/search, up to 10, $0.025 requested cap, single submission, same-service polling, never auto. |
| S21 | Explicit custom | SearXNG, Google CSE, Brave, SerpAPI and generic URL, method, query parameter, parameters, body template, JSON path, auth header/scheme, headers. Preserve guarded operator configuration including HTTP/private/header switches, never from tool input. Default 300 KiB body and 120 s. |
| S22 | Timeout, cancellation, errors | WEB_SEARCH_TIMEOUT_SEC 1–300, default 15. Bound responses and attempts, redact failures, no credential-bearing redirect, no continuation on cancellation, policy or access denial. |
| S23 | Query, verbose filters, searching, found count, completed search count and rounded ms/s; no phantom indexed hits | Present progress and completion in host and recovery. No synthetic source count for ungrounded text. |
| S24 | Query, duration, commentary, snippets, tool ID, title/URL links, empty/no-links and search error states; 100000-character upstream ceiling | Preserve result semantics, source reminder and current-year guidance; bound further by shared hook and transcript limits. Distinguish generated answer from hits. |
| S25 | Local /search picker, help, status, set backend, test [query], key [backend], remove-key [backend], keep/replace/use without/add key, Enter/save, Esc/cancel, warnings and configuration hints | Sensitive local control, never log secrets or forward to model. Verify interaction with command discovery #405 and guest controls #422; do not confuse command coverage with tool eligibility. |

## Observable behavior required by the rows

### S1, S23–24 — contexts and output

Concurrency-safe, including async child eligibility (`src/constants/tools.ts`, `AgentTool/agentToolUtils.ts`). Evaluate inventory, restrictions, hooks and consent per invocation; never inherit a parent's grant or share a pending response. Disabled means absent; without an interactive approval channel deny before sending. Verify independent concurrent IDs, child denial and noninteractive zero sends, including when integrating the agent runner (#406).

Both WPF and recovery must show quoted query, verbose filters, Searching and Found progress per search, total searches and time (rounded ms below one second, rounded seconds otherwise), 50-character summary/replay with full query available and Copy query (console equivalent: selectable full query). Compare a long multi-search example against UI.tsx, messageActions.tsx and replayIndexBuilder.ts. Use local month/year and instruct the model to end with `Sources:` and relevant Markdown hyperlinks; US-only note for native Anthropic path, not Codex or adapters. Test the actual prompt and a synthetic rendered answer separately: an instruction cannot guarantee model obedience or establish grounding.

### S3, S6–22 — configuration and dispatch matrix

Search options in an explicitly enabled configuration's `env` object override the process environment, which overrides local saved choices. Workspace discovery cannot set destinations, keys or transport permissions. These options are not exported to child processes by the search tool.

`WEB_SEARCH_PROVIDER` modes use the pinned lower-case names. Expose unknown→auto normalization before approval. Capture actual sends and results per provider, not only the preview. No implicit transfer from explicit mode to auto, even with other keys present. Auto adapters continue on recoverable provider failure or declared filtered-empty, retain the first filtered-empty if nothing better succeeds, stop on ordinary empty, and summarize sanitized failures if all fail. Keep terminal refusal, access denial, cancellation, uncertain submission and unapproved spend above fallback and retry rules (intentional tightening). Each paid attempt needs explicit coverage; no repeated ambiguous POST.

| Rows | Operator inputs and request checks |
|---|---|
| S6,16 | `EXA_API_KEY`, `EXA_SEARCH_TYPE` as S6 (unknown → auto), shared `EXA_NUM_RESULTS` as S6. Trim and lowercase `EXA_FREE_TIER`; 0/false/no/off disables keyless. Capture zero free-tier sends for ` No ` without a key in auto and explicit exa. Check first three highlights, free MCP JSON/SSE business errors vs no-results, 500 ms shared spacing and five-minute rate cooldown, cancellation during waits, filters removing all hits. |
| S7 | `OLLAMA_BASE_URL` first, else active `OPENCLAUDE_USE_OPENAI` plus recognized Ollama base or `OPENCLAUDE_PROVIDER_ROUTE_ID=ollama` with `OPENAI_BASE_URL` then `OPENAI_API_BASE`. Normalize trailing /v1, local `/api/experimental/web_search` without key, then hosted ollama.com `/api/web_search` with usable `OLLAMA_API_KEY` Bearer on local failure or unusable results; both destinations disclosed, max_results 10. |
| S8–11 | `FIRECRAWL_API_KEY` or `FIRECRAWL_API_URL` limit 15; `TAVILY_API_KEY` Bearer 15; `YOU_API_KEY` X-API-Key 10; `JINA_API_KEY` Bearer 10, data/results. Bind keys to trusted destinations. |
| S12–15 | `BRAVE_API_KEY` X-Subscription-Token 15; `BING_API_KEY` Ocp-Apim-Subscription-Key 15; `MOJEEK_API_KEY` Bearer fmt=json t=10 nested/flat; `LINKUP_API_KEY` Bearer standard search_type/depth. Keep potential billing explicit outside S26. Wire correction: retain the pinned Mojeek and Linkup capabilities using [upstream #2706](https://github.com/Twigpine/openclaude/pull/2706) rather than the obsolete authentication and output fields above. [Mojeek](https://docs.mojeek.com/quickstart) requires `api.mojeek.com`, an encoded `api_key` query parameter (never show the request URL) and status validation; [Linkup](https://docs.linkup.so/pages/documentation/api-reference/endpoint/post-search) requires `outputType=searchResults` with standard depth. |
| S17–19 | `ddg` strict safe search, up to three attempts with exponential jitter only for safe transient failures, never retry challenges. `ANYSEARCH_API_KEY` optional, `ANYSEARCH_MAX_RESULTS` as S18; optional `KEENABLE_API_KEY`, 10. |
| S20 | Reject marked aimlapi route with noncanonical proxy base even with dedicated key; usable `AIMLAPI_API_KEY` first, `OPENAI_API_KEY` only on canonical inference base. One Toolbox run, no assumption of idempotency; bounded wait, escaped run ID, poll hints 250–5000 ms (default 1000), failed/stopped/timed_out/is_error and missing ID fail. No redirects. |
| S21 | `WEB_URL_TEMPLATE` > `WEB_SEARCH_API` > `WEB_PROVIDER` preset. Encode each `{query}` in URL; apply JSON object `WEB_PARAMS`, then `WEB_QUERY_PARAM` (default q) if no placeholder. `WEB_METHOD` GET/POST, JSON-escaped `WEB_BODY_TEMPLATE` substitutions or default query object. Positive `WEB_CUSTOM_MAX_BODY_KB` and `WEB_CUSTOM_TIMEOUT_SEC`, otherwise defaults. Custom retry at most once subject to S22. |
| S21 auth | `WEB_KEY` with `WEB_AUTH_HEADER` (empty disables header) and `WEB_AUTH_SCHEME` (empty means bare), default Authorization Bearer; brave bare subscription token, google key query plus cx from `GOOGLE_CSE_ID`, no automatic header. `WEB_HEADERS` semicolon name:value pairs, pinned allowlist. `WEB_CUSTOM_ALLOW_HTTP`, `WEB_CUSTOM_ALLOW_PRIVATE`, `WEB_CUSTOM_ALLOW_ARBITRARY_HEADERS` explicit trusted true only. Warn with actual destination before use, not secret URL. Test substitution, overrides and refusal. |
| S21 output | Preserve preset mappings; generic dotted `WEB_JSON_PATH` and nested arrays or detect root array/results/items/data/web/organic_results/hits/entries. Check malformed shapes and bounded extraction. |

### S25 — local controls in this feature

Source-rendered reference views: `src/commands/search/search.tsx` picker with current selection, labels/descriptions and key readiness; key-choice step; masked ApiKeyDialog with key name, storage location, Exa dashboard hint, rotation warning and Enter/Esc footer. Compare these source states to isolated console and WPF guest captures, not to an executed official binary.

* Reserve `/search` before chat echo, prompt history, skill expansion, UserPromptSubmit, attachments and transcript append. Shared Rust command parser and settings store; authenticated host local interaction with WPF picker/PasswordBox and equivalent console picker/no-echo entry. Never use ordinary chat for secret responses. Cancel pending interaction on disconnect; no key values in diagnostics, events for rendering, hooks, child environment or model input.
* Bare picker; case-insensitive modes auto, exa, anysearch, keenable, tavily, brave, firecrawl, you, jina, linkup, mojeek, bing, aimlapi, ollama, ddg, native, plus S26. `duckduckgo` → ddg; `builtin`/`built-in` → native. Custom remains operator-configured, not a picker option. `help`, `-h`, `--help`, unknown → usage. `status` gives effective mode, destination and ordered fallbacks, native unavailable, missing key/setup, free limits and billing warnings.
* Direct selection prompts for required missing keys; picker offers keep/replace or use without/add when applicable. `key` and `remove-key` default to Exa, never change mode. Refuse keyless and provider-owned key edits; missing Toolbox setup leaves selection unchanged. Unknown key argument or stray inline key: discard, warn to rotate, open fresh masked dialog (unknown key → Exa); never apply stray text to keyless selection. Unknown removal errors. Trim, Enter saves, blank/Esc cancels unchanged.
* Verify atomic private per-user DPAPI save by reread before applying, separate from model login. Preserve enabled higher-priority settings overrides; show saved vs effective source on change and restart. Distinguish missing, external shell/settings, removed and still-selected-but-unusable keys; never erase external values. Exercise write failure, restart, override, cancellation, removal and inline/bogus canary absence on both surfaces.
* `test [query]` defaults to `latest stable Node.js release`. Native explains unavailable or built-in test unsupported, zero sends. Adapters use the same approval, budget and cancellation path; report actual backend, count, elapsed seconds to one decimal, query, first title/link or empty, and sanitized failures. Discovery (#405) and generic prompts (#422) are not substitutes.

### S2, S4–5, S24, S26 — wire acceptance oracle

Use bounded search-specific decoders rather than forwarding conversation deltas. Keep Anthropic server use/results/errors, Codex terminal search items and annotations, Gemini grounding chunks and support spans until final validation. Only safe progress with distinct call IDs may stream. Test failed inner calls inside outer success, text without search, incomplete streams, bad support indices and duplicates. Never label unsupported prose a search success.

With filters, preserve independently allowed hits and only text whose entire support is attributable to allowed targets. Drop mixed, unsupported and opaque-target claims and embedded unverified links, including in snippets/titles; if attribution is unavailable return verified links alone or filtered-empty. Never infer hosts from titles or browse redirects to decide. With no filters retain grounded commentary separately from links. Synthetic mixed-domain fixtures must keep the allowed canary and exclude the denied one from every delta, rendered output, hook, transcript and model result. Check actual provider, IDs and counts after serialized size limits, never cut a citation into a different URL.

## Additional routing and verification

S26 (C4): operator-selected Gemini grounding → free-budget Brave → keyless DuckDuckGo, independent of model, no extra paid route. Include possible destinations in approval. Send only query and filters, not chat. Use Gemini REST Google Search grounding with citation metadata, not CLI login. Allow fallback on unavailable capacity, not user refusal, invalid input, moderation, ambiguous submission or cancellation. Never assume a promotional balance from an API key. Require operator-provisioned spending controls and explicit budget; reserve before sending across processes, never refund uncertain sends. Brave needs confirmed free capacity, maximum 1000 per cycle; skip if unknown. Compare optional Playwright against direct search for latency, footprint, session isolation and reliability. No automatic browser at an access barrier.

### S26 free-only boundary

[Pricing](https://api-dashboard.search.brave.com/documentation/pricing) lists prepaid Search at $5/1000 with $5 monthly credit. [Limits](https://api-dashboard.search.brave.com/documentation/guides/rate-limiting) distinguish insufficient prepaid balance (`402 CREDIT_EXHAUSTED`) and a monthly cap (`402 USAGE_LIMIT_EXCEEDED`). [Admin usage](https://api-dashboard.search.brave.com/documentation/guides/admin-api) is not a balance API. Neither a usage header, key, counter, guessed reset nor a spend-limit number proves free capacity.

Positive configuration: dedicated prepaid Search account with **only promotional funds**, provider rejection on exhaustion, no purchased balance, postpay, reload, other funding or account writers. The operator verifies those conditions and current grant in the provider dashboard, binds the dedicated key in private local setup to an account scope, grant ID, verified remaining free requests, verification time and grant start/end, and confirms exclusive funding control for that interval. No project, model or generic environment flag can issue this record. This is a trusted operator assertion about an external invariant, not an automated balance check. Require fresh confirmation on funding/terms/key change or expiry (at most one UTC day and never beyond the grant). Never qualify ordinary mixed funds. If the provider cannot establish these conditions, skip with reason; only approved DDG may follow. External depletion of promo-only funds must result in provider refusal, not payment. No access to billing or admin credentials by the client.

Apply both a UTC calendar-month request ceiling and the confirmed grant interval; never infer a grant renewal from a UTC reset. Share one durable per-user ledger across host, CLI, tests via `/search test`, restarts, sessions and key rotation, outside workspace/profile. Under an exclusive interprocess lock revalidate before dispatch, require a positive minimum and debit **every** applicable allowance (1000 monthly, grant balance, operator cap), flush atomically before sending; refresh cannot replenish the same grant or reset monthly usage. Reject corrupt state, rollback, stale proof or lock failure. Count uncertain sends; carry outstanding reservations into any overlapping new interval. With two monthly slots and one grant slot, spending one then switching grants in the same month leaves one monthly slot. Test this with a controlled clock and capture sends: grounded Gemini success → no fallback; exhausted Gemini capacity and qualified Brave → one Brave send, no DDG on success; Brave exhausted externally → 402 then DDG, stale proof → no Brave, simultaneous last credit across processes, restart, rollover while pending, denial and cancellation before/after dispatch. Assert sends and actual result route. Fixtures prove routing, not live entitlement; never count skipping Brave as verification.

### Integrated stage plan

1. S1–5,22,24,26: validated request → immutable route preview, budget reservation and filtered wire contracts first. Prepare the above clock, contention and wire fixtures before adapter breadth.
2. S3–22,26: feed approved destinations to bounded Rust adapters → normalized results and progress. Capture requests/failures including disabled tier, dual target, proxy profile, strict mode and custom overrides.
3. S1,23–26: connect registration, hooks, approval, rendering and local command/store to authenticated host/WPF and recovery console. Compare canaries and before/after transcripts.
4. Reconcile all source rows, manager source audit (C5), then Windows CI, packaged host/CLI and isolated guest checks, three-way comparison (C1–C4). No live paid calls or account changes. Check every original row again before closure.

Review focus: simultaneous last-credit attempts and rollover; mixed-domain citations and opaque redirects; explicit provider unavailable with other keys present; cancelled or denied searches sending nothing further; credential isolation in errors, hooks and transcripts.

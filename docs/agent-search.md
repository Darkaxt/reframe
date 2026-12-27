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
| S20 | Explicit AI/ML Toolbox | web/search, up to 10, $0.025 requested cap, idempotency, same-service polling, never auto. |
| S21 | Explicit custom | SearXNG, Google CSE, Brave, SerpAPI and generic URL, method, query parameter, parameters, body template, JSON path, auth header/scheme, headers. Preserve guarded operator configuration including HTTP/private/header switches, never from tool input. Default 300 KiB body and 120 s. |
| S22 | Timeout, cancellation, errors | WEB_SEARCH_TIMEOUT_SEC 1–300, default 15. Bound responses and attempts, redact failures, no credential-bearing redirect, no continuation on cancellation, policy or access denial. |
| S23 | Query, verbose filters, searching, found count, completed search count and rounded ms/s; no phantom indexed hits | Present progress and completion in host and recovery. No synthetic source count for ungrounded text. |
| S24 | Query, duration, commentary, snippets, tool ID, title/URL links, empty/no-links and search error states; 100000-character upstream ceiling | Preserve result semantics, source reminder and current-year guidance; bound further by shared hook and transcript limits. Distinguish generated answer from hits. |
| S25 | Local /search picker, help, status, set backend, test [query], key [backend], remove-key [backend], keep/replace/use without/add key, Enter/save, Esc/cancel, warnings and configuration hints | Sensitive local control, never log secrets or forward to model. Verify interaction with command discovery #405 and guest controls #422; do not confuse command coverage with tool eligibility. |

## Additional routing and verification

S26 (C4): operator-selected Gemini grounding → free-budget Brave → keyless DuckDuckGo, independent of model, no extra paid route. Include possible destinations in approval. Send only query and filters, not chat. Use Gemini REST Google Search grounding with citation metadata, not CLI login. Allow fallback on unavailable capacity, not user refusal, invalid input, moderation, ambiguous submission or cancellation. Never assume a promotional balance from an API key. Require operator-provisioned spending controls and explicit budget; reserve before sending across processes, never refund uncertain sends. Brave needs confirmed free capacity, maximum 1000 per cycle; skip if unknown. Compare optional Playwright against direct search for latency, footprint, session isolation and reliability. No automatic browser at an access barrier.

Plan: (1) shared validated request and immutable route preview → (2) Rust adapters with bounded transport, cancellation and source normalization → (3) tool registration, approval, progress and rendering through host and CLI. Exercise together in Windows CI with synthetic fixtures, then package checks and the three-way comparison (C1–C4); manager branch audit (C5). No live paid calls or account changes. Check the original rows again before closure.

Review focus: simultaneous last-credit attempts and rollover; mixed-domain citations and opaque redirects; explicit provider unavailable with other keys present; cancelled or denied searches sending nothing further; credential isolation in errors, hooks and transcripts.

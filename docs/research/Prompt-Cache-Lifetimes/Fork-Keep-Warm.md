# Keeping a Parent's Cache Warm Through a Fork

<!-- cspell:words subtask -->

> Researched 2026-10-13 from provider documentation and third-party source. No live
> inference was run for this report. Evidence labels: **[doc]** primary provider
> documentation (URL given), **[src]** third-party source at the commit named,
> **[obs]** measured earlier in this repo (path given), **[unverified]** inference
> not confirmed by a primary source.

## Question

While a session waits for the user, Agent Harbor forks it and runs one useful turn in
the fork (for example, updating a milestone file). The fork's first request repeats
the parent's prompt prefix, so it reads the parent's cached entry. Does that read
restart the entry's lifetime, so that the parent's next real turn is still a hit?

Three conditions must all hold:

1. **Prefix.** The fork's first request reproduces the parent's prefix
   ([Measured Fork Matrix](../../../specs/3rd-Party-Agents/Prompt-Caching.md#measured-fork-matrix)).
2. **Reach.** The provider lets a different request reach the parent's entry: the
   entry is keyed by content within the isolation scope, or the fork sends the
   parent's routing or partition key.
3. **Refresh.** A read by that other request restarts the entry's lifetime, and for
   at least as long as the parent needs.

Sources read: third-party checkouts `third-party/codex` at `a68a7a6ab0`
(2026-10-13), `third-party/goose` at `69de89c50` (2026-10-12), `third-party/opencode`
at `73ee493` (2025-09-17; the old Go version, not the 1.14.31 TypeScript build in the
fork matrix).

## Providers

### Anthropic: Claude API, Bedrock, Vertex

Sources: API-PC <https://platform.claude.com/docs/en/build-with-claude/prompt-caching>,
CC-PC <https://code.claude.com/docs/en/prompt-caching>,
BR-PC <https://docs.aws.amazon.com/bedrock/latest/userguide/prompt-caching.html>,
GC-PC <https://docs.cloud.google.com/vertex-ai/generative-ai/docs/partner-models/claude/prompt-caching>.

- **Reach: by content, no affinity key.** Isolation is per workspace (Claude API) or
  per organization or project (Bedrock, Vertex); there is no session or routing key
  [doc] API-PC §Cache storage and sharing. Claude Code's page states it directly:
  "Within those boundaries, any two requests with the same model and prefix read the
  same cache", and a fork "inherits the parent's system prompt, tools, and
  conversation history exactly, so its first request reads the parent's cache"
  [doc] CC-PC §Cache scope, §Subagents and the cache.
- **Refresh: yes, including a hit found by lookback.** "The cache is refreshed for no
  additional cost each time the cached content is used" [doc] API-PC. On an earlier
  block reached by lookback the guide is explicit: blocks "previously marked with a
  `cache_control` block are later not marked with this, but they will still be
  considered a cache hit (and also a cache refresh!)" [doc] API-PC, multi-turn
  example. So when the fork's breakpoint is on its own last block and the lookback
  lands on the parent's entry, that entry is refreshed. Bedrock: the TTL "resets
  with each successful cache hit" [doc] BR-PC; Vertex: "refreshed each time the
  cached content is accessed" [doc] GC-PC.
- **The lifetime runs from the start of the reading request** [doc] API-PC, so a fork
  started at minute _t_ gives the parent until _t_ + TTL, not until the fork ends.
- **Mixed TTL: what a 5-minute read does to a 1-hour entry is undocumented.** A
  5-minute request can hit a 1-hour entry: billing position A is "the highest cache
  hit" whatever its tier [doc] API-PC §Mixing different TTLs, and CC-PC says a
  subscription fork (5 minutes) reads its parent's cache (1 hour). Entries have "a
  minimum lifetime of 5 minutes (standard) or 1 hour (extended)" [doc] API-PC §Data
  retention, which suggests the tier belongs to the entry and a read restarts that
  tier, but no page says so. **Unknown.** For contrast, Kimi K3 documents the
  opposite design: the TTL is "locked at first write" and the two tiers "do not share
  entries" (`Google-and-Other-Model-APIs.md` §Kimi).
- **The fork also extends the parent's chain.** Claude Code puts a breakpoint on the
  preceding assistant reply from the second turn on
  ([Agents table](../../../specs/3rd-Party-Agents/Prompt-Caching.md#agents)). In the
  fork's first request that is the parent's last answer, so the fork writes the entry
  the parent's next turn will look for first [unverified: placement inferred from
  the 2.1.142 fixture]. That entry carries the fork's TTL; if it lapses, the parent's
  lookback still falls back to its own older entry.
- **Observed sibling retention.** AN-EXP-001 (Claude Code 2.1.220, Max subscription)
  saw two `--fork-session` children of one base stay readable while requests
  alternated, all within 58 seconds [obs] `docs/research/Active-Proxy/Anthropic.md`.
  It shows siblings coexist; it does not measure refresh or expiry.

### OpenAI API and Azure

Source: <https://developers.openai.com/api/docs/guides/prompt-caching> (fetched as
`.md`).

- **Reach: content plus key.** Routing within an organization and region uses load, a
  hash of the initial tokens including tools, and "a supplied `prompt_cache_key`,
  which **separates cache reuse between groups of requests**" [doc] §Cache location.
  On GPT-5.6+ the key is "not needed to optimize caching" but still partitions reuse:
  separate keys "help prevent cache-hit probing across users" [doc] §Prompt cache
  keys. The guide's multi-turn agent example says the key "stays the same across that
  user's sessions **and forks**" [doc] §Multi-turn agent. A fork with a different key
  should be expected to miss the parent's entry; a fork that sends the parent's key
  can hit it. Whether a request with _no_ key reaches an entry written under a key is
  undocumented.
- **Refresh: yes.** "Reusing the prefix refreshes its lifetime without another
  cache-write charge"; GPT-5.6+ entries live at least 30 minutes "after its most
  recent write or reuse" [doc] §Cache lifetime. Older models: sliding inactivity
  windows, best effort (`OpenAI-Azure-xAI-Groq.md` §1).
- **Routing is still best effort**: "A request can reuse a cached prefix only if it
  reaches a machine holding a matching entry" [doc].

### Codex on a ChatGPT plan

- Root sessions send `prompt_cache_key` and a `session-id` header with the same
  value; the source says "ChatGPT derives cache affinity from the Responses
  session-id header" [src] `codex-rs/core/src/client.rs:646-668`. A fork that keeps
  the parent's key therefore also keeps its affinity header.
- The backend's partitioning and lifetime are undocumented. The operator's A → B → A
  run found two sibling histories both reading under **one** cache key [obs]
  `docs/research/Active-Proxy/OpenAI.md` §Results; nothing has measured a sibling
  under a different key.

### xAI, OpenRouter, Mistral

- **xAI.** "Cache entries are stored per-server"; `x-grok-conv-id` (Chat Completions)
  or `prompt_cache_key` (Responses) routes to the holding server, and entries "can be
  evicted at any time" [doc] <https://docs.x.ai/developers/advanced-api-usage/prompt-caching>.
  A fork needs the parent's conversation ID to land on the parent's server. No
  refresh rule is published. **Unknown.**
- **OpenRouter.** It holds no cache; it routes. The sticky key is `session_id` if
  sent, otherwise a hash of the first system message and the first non-system
  message; stickiness lapses after 10 idle minutes and "each successful request
  resets the timer" [doc] <https://openrouter.ai/docs/guides/best-practices/prompt-caching>.
  A fork that sends no `session_id` hashes to the parent's key and refreshes its
  stickiness; a fork that sends its own `session_id` does not, and may reach a
  different upstream when several serve the model. Behind the router, the upstream's
  rules apply.
- **Mistral.** Automatic prefix caching; `prompt_cache_key` "increases the chance of
  a cache hit" [doc] <https://docs.mistral.ai/studio/conversations/advanced/prompt-caching>.
  Lifetime and refresh undocumented. **Unknown**; send the parent's key.

### Fixed-expiry and capacity caches

- **Gemini explicit `CachedContent`.** The client sets the TTL; reads do not extend
  it; only `caches.update` changes `ttl` or `expire_time` [doc]
  <https://ai.google.dev/gemini-api/docs/generate-content/caching>. A fork cannot keep
  it warm, and none is needed: the expiry is known and can be extended by API call.
  No agent in the fork matrix uses explicit caching.
- **Gemini implicit.** No lifetime or refresh rule is published [doc: absent];
  OpenRouter says the Gemini TTL "does not update" on reads. Treat a fork as **no
  help** until measured.
- **Local inference** (llama.cpp, vLLM, LM Studio, MLX, Ollama). Eviction is by
  capacity (LRU), or by model unload after `keep_alive` on Ollama
  (`Routers-Subscriptions-Local.md` §Local). A fork's request touches the parent's
  blocks (recency) and resets `keep_alive`, so it keeps the parent warm, but it also
  adds its own blocks and, on llama.cpp's per-slot cache, can take the parent's
  slot; the parent then keeps only the common prefix. Only latency is at stake.

## Agents

| Agent and fork mechanism                                          | (a) Prefix                                                                                                                                                                                                      | (b) Key or affinity                                                                                                                                                                                                                      | (c) TTL of the fork's requests                                                                                                                                                                                                                                                                                                                                                                                         |
| ----------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code 2.1.272, `-p --resume <id> --fork-session` (process)  | match [obs]                                                                                                                                                                                                     | none needed (Anthropic)                                                                                                                                                                                                                  | Main-conversation bucket: CC-PC lists "non-interactive `-p` runs" there and reserves "forks" for the forked subagent (`/subtask`) [doc] CC-PC, <https://code.claude.com/docs/en/sub-agents#fork-the-current-conversation>. So 1 h on a subscription within plan, 5 min otherwise. Confirmed on 2.1.280: the fork's writes are all 1 h on a subscription [obs] ([experiment](Claude-Code-Fork-Keep-Warm-Experiment.md)) |
| Claude Code, in-process fork (`/subtask`, `fork` subagent)        | "inherits … exactly" [doc] CC-PC                                                                                                                                                                                | none needed                                                                                                                                                                                                                              | "Everything else" bucket: 5 min on a subscription too, unless `subagentPromptCacheTtl` / `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL` = `1h` [doc] CC-PC. Needs the parent's process mid-session; Agent Harbor cannot start one in a stopped session without a parent turn                                                                                                                                                  |
| Claude Code, session-file reconstruction                          | diverges at `messages[0]` [obs]                                                                                                                                                                                 | none needed                                                                                                                                                                                                                              | as the process fork. Refreshes only the tools and system-prompt entries                                                                                                                                                                                                                                                                                                                                                |
| claude-code-acp 0.52.0, ACP `session/fork`                        | match [obs]                                                                                                                                                                                                     | none needed                                                                                                                                                                                                                              | Runs through the Agent SDK, whose turns are in the main bucket [doc] CC-PC; so 1 h on a subscription [unverified: whether the SDK fork path is tagged as a fork]                                                                                                                                                                                                                                                       |
| Codex 0.154.0, durable fork (`codex exec fork`, `thread/fork`)    | match [obs]                                                                                                                                                                                                     | **fork's own** key and `session-id` [obs]                                                                                                                                                                                                | provider-set (30 min on GPT-5.6+)                                                                                                                                                                                                                                                                                                                                                                                      |
| Codex 0.154.0, ephemeral fork                                     | diverges at `tools` [obs]                                                                                                                                                                                       | fork's own [obs]                                                                                                                                                                                                                         | provider-set                                                                                                                                                                                                                                                                                                                                                                                                           |
| Codex 0.155+, durable fork                                        | match expected                                                                                                                                                                                                  | fork's own: `fork_cache_key` is set only when `config.ephemeral` and the session is a root [src] `core/src/session/session.rs:916-930`                                                                                                   | provider-set                                                                                                                                                                                                                                                                                                                                                                                                           |
| Codex 0.155+, ephemeral fork (incl. `experimentalPredictionMode`) | **diverges at `tools`** by default: goal tools need `persistent_thread_state_available` [src] `ext/goal/src/extension.rs:105-111`, and goals are stable and on by default [src] `features/src/lib.rs:1895-1899` | **parent's** key, sent also as `session-id` [src] `session.rs:916-930, 1802-1807`; `client.rs:660-668`                                                                                                                                   | provider-set                                                                                                                                                                                                                                                                                                                                                                                                           |
| codex-acp 0.13.0, via `codex exec fork --ephemeral`               | diverges at `tools` [obs] (different Codex build)                                                                                                                                                               | fork's own on 0.154 [obs]; parent's from 0.155                                                                                                                                                                                           | provider-set                                                                                                                                                                                                                                                                                                                                                                                                           |
| goose 1.50.1, ACP `session/fork`                                  | match [obs]                                                                                                                                                                                                     | No `prompt_cache_key`; sends `agent-session-id` header and, on OpenRouter, body `session_id` = goose session ID, so the fork's differs [src] `crates/goose/src/session_context.rs:5`, `crates/goose-providers/src/openrouter.rs:527-554` | Anthropic: `cache_ttl` from goose config, same for parent and fork [src] `crates/goose/src/model_config.rs:73-75`                                                                                                                                                                                                                                                                                                      |
| opencode 1.14.31, ACP `session/fork`                              | match [obs]                                                                                                                                                                                                     | none observed against the mock [obs]; whether the TypeScript build sets `promptCacheKey` from the session ID on OpenAI is [unverified] (not vendored)                                                                                    | Anthropic: 5 min in the vendored Go source [src] `internal/llm/provider/anthropic.go:60-193`; the 1.14 build is [unverified]                                                                                                                                                                                                                                                                                           |

Two consequences for Codex:

- **No Codex fork keeps a parent warm today.** Durable forks have the prefix but not
  the key; ephemeral forks have the key (0.155+) but not the tools. On the public
  API the key partitions reuse [doc], so the durable fork's read lands in its own
  partition.
- **Likely fix:** run parent and fork with goals disabled (`-c features.goals=false`)
  so both offer the same tools, and use the ephemeral fork on 0.155+. Then prefix and
  key both match [unverified; the fork test should add this row].

## Alternative: a Maintenance Turn in the Session Itself

For a session whose turn has ended (not one blocked mid-tool-call), Agent Harbor can
send the maintenance prompt to the session instead of to a fork.

- **For:** works on every agent and surface with no fork mechanism; keeps the
  agent's own key, affinity header, TTL bucket (1 h on a Claude Code subscription,
  the parent's key on Codex) and tool set; certain to read the full prefix; extends
  the cached chain to include the maintenance turn.
- **Against:**
  - The history grows by the maintenance prompt, tool calls and answer, every
    keep-warm cycle, and stays in every later request (cost, context, earlier
    compaction).
  - The user sees it: the transcript, the agent's view of what it was last asked,
    and the "waiting for you" state all change; the agent may act on the
    maintenance prompt in later turns.
  - A blocked session (waiting on a permission prompt or a tool call) cannot take a
    turn; only a fork can serve it.
  - A race with the user's reply: the user's message arrives during the maintenance
    turn and queues or interrupts it.
  - On Claude Code 2.1.286+, an ≥200k-token session idle for about 54 minutes may be
    idle-compacted, which a maintenance turn postpones; that may or may not be
    wanted (`Anthropic.md` §4.4).
- **A cheaper variant for Anthropic and OpenAI:** Agent Harbor's LLM proxy already
  holds the parent's last request. Replaying it with `max_tokens: 0` (Anthropic) or
  `prompt_cache_options.prewarm: true` (OpenAI) reads and refreshes the entry with
  the parent's own TTL markers and key, writes nothing to the transcript, and needs
  no agent [doc] API-PC §Pre-warm; OpenAI guide §prewarm. Whether a prewarm read of an
  existing entry refreshes it without a write charge on OpenAI is [unverified], and
  replaying a subscription's credentials outside the agent needs a policy check.

## Verdict

"Warm" means the parent's next real turn reads its full prefix after a wait longer
than one TTL but shorter than the TTL after the fork.

| Surface                                 | Agent / fork                                 | Fork keeps parent warm  | Reason                                                                                                                                                                                                                                                 | Cheapest experiment to settle it                                                                                                                                                                     |
| --------------------------------------- | -------------------------------------------- | ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude API, Bedrock, Vertex (5 min)     | Claude Code process fork                     | **yes**                 | Prefix match; content-keyed; lookback hit refreshes [doc]; both 5 min                                                                                                                                                                                  | Confirmation only: parent turn; at 4 min fork; at 8 min parent turn: `cache_read` ≈ full prefix, `cache_creation` small                                                                              |
| Claude Code subscription, within plan   | Claude Code process fork (`-p`)              | **yes** (5 min forced)  | Fork read restarted the parent's entry; fork writes are 1 h by default [obs] ([experiment](Claude-Code-Fork-Keep-Warm-Experiment.md))                                                                                                                  | Run the fork once with `--output-format json`: `usage.cache_creation.ephemeral_1h_input_tokens` > 0 settles the bucket. Then parent at t=0, fork at 50 min, parent at 100 min                        |
| Claude Code subscription, within plan   | Claude Code in-process fork; claude-code-acp | **unknown**             | In-process fork is 5 min against a 1 h entry; tier after the read undocumented. claude-code-acp: bucket unknown                                                                                                                                        | Parent at t=0 (1 h write); fork at 50 min; parent at 80 min. Hit ⇒ the read restored 1 h; miss ⇒ it inherited 5 min or did not refresh. For claude-code-acp, read the fork's `ephemeral_1h/5m` split |
| Claude, API key (5 min both)            | Claude Code in-process fork; claude-code-acp | **yes**                 | Same TTL both sides; refresh documented                                                                                                                                                                                                                | as row 1                                                                                                                                                                                             |
| Any Claude surface                      | Claude Code reconstruction                   | **no** (partial)        | Diverges at `messages[0]`; refreshes only tools and system prompt                                                                                                                                                                                      | —                                                                                                                                                                                                    |
| Claude API (5 min or `cache_ttl` = 1 h) | goose `session/fork`                         | **yes**                 | Prefix match; same TTL config for both                                                                                                                                                                                                                 | as row 1                                                                                                                                                                                             |
| Claude API                              | opencode `session/fork`                      | **yes**                 | Prefix match; 5 min both                                                                                                                                                                                                                               | as row 1                                                                                                                                                                                             |
| OpenAI API GPT-5.6+, Azure              | Codex durable fork (any version)             | **no**                  | Fork's own `prompt_cache_key`, which "separates cache reuse" [doc]                                                                                                                                                                                     | Parent turn; durable fork (own key) at 25 min; parent at 50 min: expect a miss. Repeat with a proxy rewriting the fork's key to the parent's to confirm the key alone decides                        |
| OpenAI API GPT-5.6+, ChatGPT plan       | Codex ephemeral fork, 0.154                  | **no**                  | Tools diverge and own key                                                                                                                                                                                                                              | —                                                                                                                                                                                                    |
| OpenAI API GPT-5.6+, ChatGPT plan       | Codex ephemeral fork, 0.155+; codex-acp      | **sometimes** (0.159.2) | Observed on 0.159.2: the fork read the parent's full prefix with goals on, so the predicted tool divergence did not occur; keep-warm worked in one of two runs, consistent with best-effort routing ([experiment](Codex-Fork-Keep-Warm-Experiment.md)) | Fork test with `-c features.goals=false` on parent and fork: prefix match ⇒ then the 25/50-minute idle test (expect **likely yes**)                                                                  |
| ChatGPT plan (Codex backend)            | Codex durable fork                           | **no** (0.159.2)        | Read only the cross-session shared part of the prefix, consistent with its own key ([experiment](Codex-Fork-Keep-Warm-Experiment.md))                                                                                                                  | Parent, durable fork at 25 min, parent at 50 min; read `cached_tokens`. Control: same with no fork                                                                                                   |
| OpenAI API GPT-5.6+                     | goose `session/fork`                         | **likely**              | No key sent ⇒ content-hash routing [src]; reads refresh [doc]                                                                                                                                                                                          | 25/50-minute idle test                                                                                                                                                                               |
| OpenAI API                              | opencode `session/fork`                      | **unknown**             | Depends on whether 1.14 sends `promptCacheKey` = session ID                                                                                                                                                                                            | Capture the fork's first request through the proxy and compare `prompt_cache_key` with the parent's; no LLM call needed beyond the mock                                                              |
| OpenRouter                              | goose `session/fork`                         | **unknown**             | Fork sends its own `session_id`, so stickiness is not shared; fine when one upstream or `provider.order`                                                                                                                                               | Same idle test with `provider.order` unset on a multi-upstream model, then with it pinned                                                                                                            |
| OpenRouter                              | agents sending no `session_id`               | **as upstream**         | Sticky key is a hash of the first two messages, which the fork reproduces                                                                                                                                                                              | —                                                                                                                                                                                                    |
| xAI                                     | any                                          | **unknown**             | Per-server cache; fork must send parent's `x-grok-conv-id`; no refresh rule                                                                                                                                                                            | Parent and fork with the same conv ID: fork at _t_, parent at _t_ + learned TTL; repeat with different conv IDs                                                                                      |
| Mistral                                 | any                                          | **unknown**             | Lifetime undocumented; key helps routing                                                                                                                                                                                                               | As xAI, with `prompt_cache_key`                                                                                                                                                                      |
| Kimi K3, Alibaba / MiniMax explicit     | agents with prefix match                     | **likely**              | Content-keyed, sliding [doc]; Kimi tiers do not share entries, so the fork must use the parent's TTL                                                                                                                                                   | Idle test at the tier's TTL                                                                                                                                                                          |
| Gemini explicit `CachedContent`         | any                                          | **no**                  | Fixed expiry; reads do not extend [doc]                                                                                                                                                                                                                | — (extend with `caches.update` instead)                                                                                                                                                              |
| Gemini implicit                         | Gemini CLI (reconstruction)                  | **no / unknown**        | Reconstruction breaks the prefix; reads may not refresh                                                                                                                                                                                                | Only worth testing once a prefix-preserving fork exists                                                                                                                                              |
| Local (llama.cpp, vLLM, Ollama)         | any with prefix match                        | **yes** (latency only)  | Fork touches the parent's blocks and resets `keep_alive`; may take the parent's slot on llama.cpp                                                                                                                                                      | Not worth an experiment                                                                                                                                                                              |

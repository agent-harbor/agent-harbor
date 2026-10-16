# Prompt-cache lifetime and resume cost: routers, bundled subscriptions, local inference

<!-- cspell:words devpack mlxrunner lmcache Cerebras -->

Researched 2026-10-13 for the inbox "warm-first" selector and the pre-expiry auto-respond mode.
Inputs read first: `specs/3rd-Party-Agents/Prompt-Caching.md` (provider survey of 2026-10-09)
and `docs/research/Active-Proxy/README.md` (evidence rules; OpenRouter row: "routing-layer
results cannot qualify upstream caching").

Evidence labels used below:

- **documented**: stated on a primary vendor page (URL given).
- **staff-stated**: said by a vendor employee in an official forum (URL given).
- **source-observed**: read in the upstream source code at the commit named.
- **derived**: computed from documented or measured numbers; the arithmetic is shown.
- **unverified**: secondary source, search snippet, or inference not confirmed against a primary source.

No live inference was run for this report. Every row is `docs_only` or `source_only` in the
Active-Proxy vocabulary.

---

## 1. OpenRouter (routing layer)

**Mechanism.** OpenRouter forwards caching to the upstream provider. It does not keep its own
cache. Anthropic, and Alibaba Qwen via OpenRouter, need explicit `cache_control` breakpoints.
OpenAI, DeepSeek, Grok, Groq, Moonshot, Z.ai and Gemini 2.5+ cache implicitly. OpenAI GPT-5.6+
also accepts explicit `prompt_cache_breakpoint`. For Gemini, OpenRouter uses only the last
`cache_control` breakpoint. (documented: <https://openrouter.ai/docs/guides/best-practices/prompt-caching>)

**Sticky routing.** This is the part specific to OpenRouter, and it decides cache warmth:

- After a cached request, later requests for the same model go to the same provider endpoint.
  The routing key is `session_id` (at most 256 characters) if one is sent. Otherwise it is a hash
  of the first system or developer message plus the first non-system message. (documented, same URL)
- "Sticky sessions expire after **10 minutes of inactivity**; each successful request resets the
  timer." (documented, same URL; and <https://openrouter.ai/blog/tutorials/prompt-caching-sticky-routing/>, updated 2026-09-24)
- Sticky routing is used only when the provider's cache-read price is below its normal prompt
  price. It is turned off when the caller sets `provider.order`. If the sticky provider is
  unavailable, OpenRouter falls back to another provider and the cache is lost. (documented, same URLs)
- Corroboration that a missing session key or a `provider.order` costs real cache hits in
  practice (unverified, third-party issues): <https://github.com/Kilo-Org/cloud/issues/7234>,
  <https://github.com/aaif-goose/goose/issues/12252>.

**Lifetime and who chooses it.** The effective warm window is the smaller of two things: the
upstream cache TTL, and the 10-minute sticky window whenever more than one upstream serves the
model. Upstream TTLs:

- Anthropic: 5 min by default, or 1 h when the client sends `"ttl":"1h"`. The client chooses.
- Gemini implicit: 5 min. Per OpenRouter, the TTL "does not update" on reads; the blog says
  "3–5 minutes". (documented by OpenRouter; Google's own terms belong to the Gemini dossier)
- OpenAI GPT-5.6+: 30 min (`prompt_cache_options.ttl`). Older models: in-memory, provider-chosen.
- Alibaba: 5 min.
- DeepSeek, Grok, Groq, Moonshot, Z.ai: provider-chosen and not published by OpenRouter.

So an Anthropic 1-hour cache reached through OpenRouter can still miss after 10 idle minutes,
because the next request may be routed to Bedrock or Vertex instead of Anthropic. This is
derived from the two documented rules. It has not been measured.

**Expiry semantics.** Expiry is upstream-defined: sliding on Anthropic and Bedrock, fixed
(non-refreshing) on Gemini implicit per OpenRouter. On top of that, the sticky-routing
expiry slides 10 minutes from the last successful request.

**Warm vs cold cost (money).** Prices are relative to base input (documented, OpenRouter docs and blog):

| Upstream        | Cache write             | Cache read |
| --------------- | ----------------------- | ---------- |
| Anthropic       | 1.25× (5 min), 2× (1 h) | 0.1×       |
| Alibaba         | 1.25×                   | 0.1×       |
| OpenAI GPT-5.6+ | 1.25×                   | 0.25–0.5×  |
| DeepSeek        | 1.0× (no surcharge)     | 0.1×       |
| Gemini          | free for implicit       | 0.25×      |
| Grok, Moonshot  | free                    | 0.25×      |
| Groq            | free                    | 0.5×       |
| Z.ai            | not stated              | about 0.2× |

A cold resume of an N-token history on Anthropic costs 1.25·N (or 2·N with 1 h) in input
units. A warm resume costs 0.1·N. The ratio is about 12.5×, or 20× with 1 h.

**Visible to the AH user?** Yes, through a traffic observer. Responses carry
`usage.prompt_tokens_details.cached_tokens`, `cache_write_tokens` and `cache_discount`.
`cache_discount` is negative on write turns for providers that charge for writes. The same
data is available afterwards from `/api/v1/generation`. (documented)

**How an observer predicts expiry.**

- Record `t_last` for each `(model, session_id or routing hash)`.
- Warm deadline = `t_last + min(upstream TTL, 10 min)` unless the request pinned
  `provider.order` or the model has a single upstream. In those two cases use the upstream TTL alone.
- Read the upstream TTL from the request: Anthropic `cache_control.ttl`, OpenAI
  `prompt_cache_options.ttl`.
- For Gemini, measure from the **write** time, not the last read.

**Confidence.** High for the pricing table and the sticky rules (two OpenRouter primary
pages agree). Medium for the "minimum of the two windows" interaction: it is derived and not
tested.

---

## 2. GitHub Copilot (Copilot CLI, Copilot cloud/coding agent, IDE agent mode)

There are two billing regimes, and they must be handled separately.

**A. Usage-based "AI credits": the default since 2026-06-01.**

- "As of June 1, 2026, GitHub replaced request-based billing with usage-based billing."
  1 AI credit = $0.01. (documented:
  <https://docs.github.com/en/copilot/reference/copilot-billing/request-based-billing-legacy/what-changed-with-billing>,
  <https://docs.github.com/en/copilot/concepts/billing-and-usage/individuals/billing>)
- Credits are charged per token. The columns are Input, **Cached input**, **Cache write** and
  Output. Examples (documented, <https://docs.github.com/en/copilot/reference/copilot-billing/models-and-pricing>):
  - Claude Sonnet 5.5: $2.00 / $0.10 / $2.50 / $10.00
  - Claude Opus 5.5: $4.00 / $0.20 / $5.00 / $20.00
  - GPT-5 mini: cached $0.025, no cache write
  - Gemini 3.8 Flash: cached $0.075, no cache write
- "Anthropic models include a cache write cost in addition to cached input." (documented, same URL)
- **Lifetime is documented by GitHub.** "Caches expire after a period of inactivity
  (**24 hours for OpenAI models and 1 hour for most others**)." Switching model, reasoning
  effort, context size or the enabled tool set invalidates the cache. GitHub advises
  "start a new session, or run `/compact`" rather than resuming old sessions.
  (documented: <https://docs.github.com/en/copilot/tutorials/optimize-ai-usage>)
- The cache-write price on Anthropic rows is 1.25× input, which is the Anthropic **5-minute**
  multiplier, yet GitHub states a 1-hour lifetime. Either GitHub absorbs the 1-hour premium or
  the prose is approximate. **Unresolved.** Treat the 1 h figure as GitHub's stated contract.
- GitHub chooses the lifetime. The user cannot change it.
- **Cold vs warm cost.** For Sonnet 5.5, a cold resume of an N-token history costs
  N × $2.50/M. A warm resume costs N × $0.10/M, which is 25× less. For a 100k-token history
  that is 25 credits cold against 1 credit warm. (derived)
- **Visible to the user?** Yes. The Copilot SDK emits an `assistant.usage` event per model
  call with `inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens` and `cost`.
  `session.usage.getMetrics()` returns session AI-credit cost in nano-AIU, and
  `account.getQuota()` returns the remaining allowance. (documented:
  <https://docs.github.com/en/copilot/how-tos/copilot-sdk/features/usage-and-billing>)
  Whether Copilot CLI's own wire responses (api.githubcopilot.com) carry the same fields is
  **unverified**; the repo's recording notes do not cover it.
- **Observer prediction.** Warm deadline = `t_last + 1 h`, or `+ 24 h` for OpenAI models.
  The deadline resets on every model call, including the agent's own tool-loop calls.

**B. Legacy request-based "premium requests".** This applies to annual Pro/Pro+ subscribers
who stayed on the old plan "until the plan ends". (documented, what-changed URL above)

- "Each prompt to Copilot CLI uses one premium request … multiplied by the model's rate."
  The same holds for Chat agent mode and third-party coding agents. Tool calls made inside a
  prompt are not counted. (documented:
  <https://docs.github.com/en/copilot/reference/copilot-billing/request-based-billing-legacy/copilot-requests>)
- **Cache-neutral.** A cold resume costs exactly one premium request × the multiplier, the
  same as a warm one. Only latency differs.
- Multipliers rose sharply in June 2026 for legacy annual users (Opus-class 27×,
  GPT-5-class 6×). (unverified, secondary: <https://www.benday.com/blog/copilot-billing-2026>)

**Confidence.** High for A (several GitHub docs pages), with the 1.25× vs 1 h inconsistency
noted. High for B.

---

## 3. Cursor (Cursor IDE agent, Cursor CLI)

**Mechanism.** Cursor relies on provider caching. Cursor itself does not cache.

- "We use the standard caching provided by our providers (that means 5 minutes for Anthropic
  and 24 hours for most OpenAI models…)". Two days later this was corrected to "in the case of
  GPT 5.6 it would be 30 minutes." (staff-stated by Colin, 2026-07-14 and 07-16:
  <https://forum.cursor.com/t/how-long-does-cursors-prompt-cache-persist-before-expiring/165686>)
- Cursor does **not** request the 1-hour Anthropic TTL and has no keep-alive. (staff-stated, same thread)
- Cursor chooses the lifetime by not sending a TTL, so the user gets the provider default.

**Pricing pass-through.**

- cursor.com lists every model with **Input / Cache write / Cache read / Output** prices.
  Third-party models are "charged at the model's API price", and Teams/Enterprise pay an extra
  Cursor Token Rate of $0.25/M. (documented: <https://cursor.com/docs/models>)
- Examples (documented, same URL):
  - Claude Sonnet 5.5: $2 / $2.5 / $0.1 / $10
  - Claude 4.7 Opus: $5 / $6.25 / $0.5 / $25
  - GPT-5.6 Sol: $4 / $5 / $0.4 / $20
  - GPT-5.4: write "-", read $0.25
  - Composer 2.5: write "-", read $0.2 against $0.5 input
- Included plan usage drains at these rates. After it runs out, on-demand usage is billed
  "at the same API rates". (documented, same URL)
- "we show the precise token consumed in Usage report as provided by AI provider". Cache
  write and cache read are separate chargeable lines. (staff-stated, 2026-03-04:
  <https://forum.cursor.com/t/someone-please-explain-why-are-cache-read-and-write-chargeable/153538>)
- The usage CSV export has the columns `Input (w/ Cache Write)`, `Input (w/o Cache Write)`,
  `Cache Read`, `Output`, `Cost`. (unverified, sample CSV:
  <https://glama.ai/mcp/servers/@M507/AI-SOC-Agent/blob/9ce3f19b82545bfa79f063f82bc1c16f8ef9e407/usage-events/SOC1-usage-events-2025-11-25.csv>)

**Expiry semantics.** Inherited from the provider: Anthropic 5 min sliding; GPT-5.6 30 min;
older OpenAI models "24 h"; Composer and Grok undocumented.

**Warm vs cold cost.** Claude Sonnet 5.5, N-token history: cold costs N × $2.50/M, warm costs
N × $0.10/M, which is 25× less (derived). For Composer and OpenAI models there is no write
surcharge, so cold costs N × input price: 2.5× warm for Composer, 10× warm for GPT-5.4 (derived).

**Visible to the AH user?** Only after the fact, in Cursor's dashboard or CSV. Live traffic is
protobuf Connect to `api2.cursor.sh`, and per-turn cache fields have not been identified on that
wire. (repo: `specs/3rd-Party-Agents/Cursor-Recording-Notes.md`, lines 16 and 73–81)

**Observer prediction.** Warm deadline = `t_last + 5 min` for Claude models, `+ 30 min` for
GPT-5.6. The selected model is recoverable from the Connect request (unverified).

A known failure: "Auto mode" has been reported making requests with zero cache reads and zero
writes. (unverified, user report:
<https://forum.cursor.com/t/auto-mode-not-using-prompt-caching-0-cache-read-write-sudden-usage-spike/154278>)

**Confidence.** High for the pricing pass-through and the 5-minute Anthropic lifetime (docs
plus staff). Medium for OpenAI lifetimes (a staff correction within two days). Low for the
"24 h" on older OpenAI models.

---

## 4. Sourcegraph Amp

**Pricing model (changed 2026-09-13).**

- Amp is free to use with BYOK and the user's own subscriptions: "Use tokens from anywhere",
  "Use your ChatGPT, Claude & other subs", "No Amp token fees or limits".
- Paid tiers meter **orb minutes** (cloud runners). Orbs pause 5 min after agent work stops or
  20 min after the last user interaction; "A paused orb costs nothing".
- When Amp credits are used for model inference: "Amp does not add a markup to providers' API
  prices … if a thread uses $2 of Anthropic API usage and $0.50 of OpenAI API usage, Amp deducts
  $2.50".

(documented: <https://ampcode.com/docs/pricing>, <https://ampcode.com/pricing>; announcement
date from a search snippet, unverified)

**Cache effect.**

- Amp's pages do not mention cache tokens. Because Amp charges provider API cost at zero markup,
  cache reads and writes are passed through as the provider prices them. (inference, unverified)
- Under BYOK or a bring-your-own subscription, cache economics are those of the underlying
  surface (the Anthropic or OpenAI dossiers).
- The TTL Amp requests (5 min or 1 h) is **unknown**. Amp is closed source, and no capture of
  its `cache_control` is in the repo.

**Orb-pause interaction.** This one is documented. An orb paused 20 minutes after the last user
interaction costs nothing, but resuming it has a cold-start cost in runner time and possibly a
cold prompt cache. This bounds how long a "warm" Amp cloud thread is worth keeping.

**Visible to the AH user?** Amp shows thread cost in its UI (unverified). The traffic observer
sees Amp's own `/api/thread-actors` RPC, not provider usage fields
(`specs/3rd-Party-Agents/Amp-Recording-Notes.md:46-49`).

**Observer prediction.** Not possible from Amp traffic without a capture showing which TTL Amp
sets. Use 5 min as the conservative default.

**Confidence.** Medium for pricing (primary pages). Low for anything about Amp's cache TTL.

---

## 5. Other agent subscriptions

### Z.ai GLM Coding Plan

- **Current plans are per-token, and cache-aware.** "Model credit usage = (Input tokens × Input
  multiplier + **Cached Input tokens × Cached Input multiplier** + Output tokens × Output
  multiplier) / 10,000". For GLM-5.3 the multipliers are 6.9 for input and 1.7 for cached input,
  so a cached token costs about 25% of an uncached one.
- Off-peak usage costs 50%. Peak is Mon–Fri 14:00–18:00 SGT.
- There is a rolling 5-hour window ("resets 5 hours after consumption") and a weekly window.
  Pro example: 12,000 credits per 5 h and 60,000 per week.
- (documented: <https://docs.z.ai/devpack/overview>; the credits plan took effect 2026-07-30:
  <https://docs.z.ai/devpack/notice/usage-revision>)
- **Legacy V2 plans** count **prompts**: Lite about 80 per 5 h, Pro about 400, Max about 1,600.
  "One prompt refers to one query … estimated to invoke the model 15–20 times." These plans are
  cache-neutral. (documented, devpack overview / search result)
- **Cache lifetime.** Implicit caching, "Cache has reasonable time limits" with no number given.
  The usage field is `usage.prompt_tokens_details.cached_tokens`.
  (documented: <https://docs.z.ai/guides/capabilities/cache>)
- **Warmth timer?** Yes on credit plans, because cold input costs about 4× warm. The TTL is
  unknown, so it must be learned empirically from `cached_tokens` dropping to zero.

### Kimi Code (Moonshot membership)

- Plus and higher plans have a rolling 5-hour limit. New plans have no weekly limit; legacy
  plans keep one. "Membership features share a monthly credit pool, **metered by actual usage**."
  (documented: <https://www.kimi.com/en/help/membership/membership-pricing>)
- The marketed range is "about 300–1,200 requests every 5 hours". One user states it is
  "calculated based on the number of tokens consumed", but maintainers have not confirmed this.
  (unverified: <https://github.com/MoonshotAI/kimi-cli/issues/2278>)
- The `/coding/v1/usages` response exposes only `used_ratio` and `reset_time` per window.
  (source-observed in issue text: <https://github.com/MoonshotAI/kimi-code/issues/4046>)
- Whether cached tokens are discounted inside the plan is **undocumented**. On the Moonshot API,
  caching is automatic: cached input costs 0.1× and, since 2026-09, cache writes are billed by a
  5-minute or 1-hour lifetime. (unverified, aggregator: <https://www.morphllm.com/kimi-api>)
- **Warmth timer?** Treat the plan as token-metered with an unknown cache discount, so it is not
  cache-neutral. Use a low-priority timer driven by observed `cached_tokens`.

### Qwen Code

- "The Qwen OAuth free tier was **discontinued on 2026-04-15**." (documented:
  <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/auth/>) There is no free-tier
  quota left to model.
- **Alibaba Cloud Model Studio Coding Plan** (the replacement):
  - "Each query consumes quota based on the **number of model calls**." Tokens are not a metric.
  - Pro costs $50/month with 6,000 requests per 5 h, 45,000 per week and 90,000 per month.
  - Lite closed to new subscribers 2026-03-20.
  - The 5-hour quota restores each call 5 h after it was made.
  - (documented: <https://www.alibabacloud.com/help/en/model-studio/coding-plan>)
  - This plan is **cache-neutral**: a cold resume uses the same number of calls.
- Qwen Code with an API key bills per token on DashScope or OpenRouter, so the Alibaba or
  OpenRouter rows apply.

---

## 6. AWS Bedrock: Amazon Nova (and other non-Anthropic models)

- **Nova explicit caching.** Uses `cachePoint` in `system` and `messages`. Minimum 1K tokens per
  checkpoint, at most 4 checkpoints, **at most 20K tokens cacheable**. Supported TTL is
  **5 minutes only**; sending `ttl` raises a `ValidationException`. "The cache has a Time To Live
  (TTL), which resets with each successful cache hit." Applies to Nova 2 Lite, Nova Pro, Lite
  and Micro. (documented: <https://docs.aws.amazon.com/bedrock/latest/userguide/prompt-caching.html>)
- **Nova implicit caching** applies to all text prompts and is "best effort", with no
  guaranteed hit. (documented, same URL)
- **Nova pricing.** Cache reads get a **90% discount** and there is **no charge for cache
  writes**. (unverified: secondary summaries and AWS blog snippets. The pricing page did not
  render: <https://aws.amazon.com/bedrock/pricing/>,
  <https://aws.amazon.com/blogs/aws/reduce-costs-and-latency-with-amazon-bedrock-intelligent-prompt-routing-and-prompt-caching-preview/>)
  If true, a cold resume costs N × input and a warm one 0.1 × N × input: 10× more for cold,
  but on only ≤20K tokens of cached prefix.
- **OpenAI models on Bedrock.**
  - GPT-5.6+ and GPT-6.1 have a **30-minute minimum TTL** (`prompt_cache_options.ttl`, default
    `30m`), writes at 1.25×, and up to 4 cache writes per request.
  - Earlier GPT-5.x models use implicit caching with no write fee.
  - "Cached tokens do not count toward rate limits."
  - (documented, same URL)
- **Usage fields.** Converse returns `cacheReadInputTokens`, `cacheWriteInputTokens` and
  `cacheDetails` (the TTL per write). Responses returns
  `usage.input_tokens_details.cached_tokens` and `cache_write_tokens`. (documented)
- **Cross-region inference** "may lead to increased cache writes" at times of high demand.
  This is a non-timing source of cold misses. (documented)
- **Observer prediction.** Warm deadline = `t_last_hit + 5 min` for Nova and
  `t_last + 30 min` for Bedrock GPT-5.6+. `cacheDetails` confirms the TTL that was applied.
- **Confidence.** High for TTL and limits. Medium-low for Nova prices (not fetched from the
  pricing page).

---

## 7. Local inference

In this section "cost" means prefill latency, plus energy and machine occupancy. There is no
money or quota at stake.

**Typical prefill vs decode speeds.** These come from llama.cpp's community benchmark tables
(measured by contributors, LLaMA/Llama-2 7B Q4_0):

| Hardware              | Prefill (pp512) | Decode (tg128) |
| --------------------- | --------------- | -------------- |
| Apple M3 Max          | 760 t/s         | 66 t/s         |
| Apple M4 Max          | 886 t/s         | 83 t/s         |
| Apple M2 Ultra        | 1,238 t/s       | 94 t/s         |
| RTX 4090 (flash-attn) | 14,771 t/s      | 189 t/s        |
| RTX 3090 (flash-attn) | 5,560 t/s       | 162 t/s        |

(documented by contributors: <https://github.com/ggml-org/llama.cpp/discussions/4167>,
<https://github.com/ggml-org/llama.cpp/discussions/15013>)

Prefill speed drops further at long depth and on larger models (30B–70B are roughly 5–10×
slower, unverified). Derived examples for a 50k-token agent history on a 7B model:

| Hardware | Cold resume (whole history)           | Warm resume (500-token suffix) | Ratio |
| -------- | ------------------------------------- | ------------------------------ | ----- |
| M3 Max   | about 66 s, more given depth slowdown | about 0.7 s                    | ~100× |
| RTX 4090 | about 3.4 s                           | about 0.03 s                   | ~100× |

On a 30B-class model on a Mac, a cold resume is several minutes. In practice the cold-to-warm
latency ratio is **about 10–200×**, scaling with history length divided by new-input length. (derived)

### llama.cpp `llama-server` (master a17e94d, 2026-10-13)

- **Per-slot prompt cache.** `cache_prompt` reuses the common prefix of the slot's last prompt.
  `--cache-reuse N` additionally reuses chunks of at least N tokens through KV shifting (default
  0, off). (documented: `tools/server/README.md`; source-observed in `common/arg.cpp`)
- **Slot choice.** Picks the slot whose cached prompt is most similar (LCS ratio above
  `--slot-prompt-similarity`, default 0.10). Otherwise it takes the **LRU** idle slot by
  `t_last_used`. (source-observed: `tools/server/server-context.cpp` `get_available_slot`)
- **Host-RAM prompt cache.** `--cache-ram` defaults to **8192 MiB**. When a slot is reassigned,
  its state is saved (`prompt_save`) and the best match for the new task is loaded
  (`prompt_load`). Eviction removes the oldest entry when the size limit is reached, and prompts
  fully contained in a newer prompt are dropped. **There is no time-based expiry.**
  `--cache-idle-slots` defaults to on. (source-observed: `tools/server/server-task.cpp:1725-1880`,
  `common/common.h:636-640`)
- **Disk persistence.** `/slots/{id}?action=save|restore|erase` with `--slot-save-path`.
  Survives a restart. (documented)
- **Idle unload.** `--sleep-idle-seconds` defaults to −1 (disabled). If it is set, the server
  destroys the context after that idle time and reloads the model on the next request; the KV is
  lost. (source-observed: `common/common.h:660`, `server-context.cpp:1063-1078`)
- **Observability.** Responses carry `timings.cache_n` (reused tokens) and `prompt_n` (newly
  processed tokens). (documented)
- **Expiry semantics.** The cache is lost through capacity pressure (other sessions, size limit)
  or a process restart, never through time. A warmth _timer_ is the wrong model here; an
  "eviction pressure" estimate would fit better.

### Ollama (main 665f9e0, 2026-10-13)

- **Model residency.** "models are kept in memory for **5 minutes** before being unloaded".
  `keep_alive` and `OLLAMA_KEEP_ALIVE` accept a duration, a negative value (forever) or 0.
  `OLLAMA_NUM_PARALLEL` defaults to 1. A model may also be unloaded early to make room for
  another. (documented: <https://docs.ollama.com/faq>)
- **GGUF models now run on an upstream `llama-server` subprocess.** "All GGUF models are served
  via the upstream llama-server subprocess" (`llm/server.go:105`). Ollama launches it with
  `-np <numParallel>` and no `--cache-ram`, so llama.cpp's 8 GiB host prompt cache default
  applies. It sends `cache_prompt: true` on requests (`llm/llama_server.go:386-400, 1680, 2288`).
  (source-observed)
  - **While the model is loaded, the prompt KV lasts until it is displaced** by other prompts in
    the slot or the 8 GiB host cache. There is no time limit.
  - **When `keep_alive` expires (default 5 min after the last request), the process unloads and
    every KV cache is gone.** The 5-minute default, which is reset by each request, is therefore
    Ollama's effective cache TTL.
- **MLX runner (Apple).** A prefix trie with snapshots paged out to memory. LRU eviction by
  `lastUsed` once paged-out snapshots exceed 8 GiB. No TTL. (source-observed:
  `mlxrunner/prefix_cache.go:45, 658-707`)
- **Observer prediction.** Warm deadline = `t_last + keep_alive`, where `keep_alive` comes from
  the request field or `OLLAMA_KEEP_ALIVE` (default 5 min). Mark the session cold early if
  another model is loaded and memory is tight, or if another session used the same model with
  `NUM_PARALLEL=1` (the slot is overwritten, though the host cache may still restore it).
  `prompt_eval_count` in Ollama's response shows how much was recomputed (unverified field
  semantics under the new runner).

### vLLM automatic prefix caching

- **On by default.** `enable_prefix_caching: bool = True`. (documented:
  <https://docs.vllm.ai/en/stable/api/vllm/config/cache/>)
- Blocks are hashed over the parent hash plus the block's tokens. A block with `ref_cnt = 0`
  goes onto a free queue, and blocks are **evicted LRU only when needed**, with **no
  time-based TTL**. (documented: <https://docs.vllm.ai/en/latest/design/prefix_caching.html>)
- Optional CPU KV offload: `--kv-offloading-size` GiB, backend `native` or `lmcache`,
  disabled by default. (documented: <https://docs.vllm.ai/en/latest/configuration/engine_args.html>)
- **Expiry semantics.** Purely capacity-driven: a cached prefix survives until other traffic
  needs its GPU blocks. On a single-user workstation it can stay warm for hours. On a shared
  server it can be evicted in seconds. Prefill throughput on data-center GPUs is high, so a
  cold resume costs seconds, not minutes.

### LM Studio

- The MLX engine (v1.8.5, 2026-06-05) checkpoints KV every 256 tokens into a temporary
  scratch file on disk, with **LRU eviction**, so follow-up requests restore an exact cached
  prefix. It handles sliding-window and hybrid models such as Qwen 3.5 and Gemma 4. No TTL is
  stated. (documented: <https://lmstudio.ai/blog/mlx-engine-agentic-workloads>)
- The llama.cpp engine behaves like llama-server slots, except that hybrid/SWA models (for
  example Qwen3.5-35B-A3B) silently disable KV reuse and recompute the full prompt on every
  request. (unverified, user bug report:
  <https://github.com/lmstudio-ai/lmstudio-bug-tracker/issues/1563>)
- Model auto-unload is governed by LM Studio's JIT/TTL setting (not fetched; unverified). When
  it fires, the in-memory KV is lost, but MLX disk checkpoints survive while the scratch file exists.

**Confidence (local).** High for llama.cpp and Ollama mechanics (source-read at today's
commits). High for vLLM's defaults. Medium for LM Studio. The latency ratios are derived and
hardware-dependent.

---

## 8. Agent → provider coverage check

Contents of `specs/3rd-Party-Agents/` (agent descriptions): Amp, AntiGravity, Claude-Code
(and Web), Codex / OpenAI-Codex-CLI / Web, Crush, Cursor / Cursor-CLI / Cursor-Cloud,
Gemini-CLI, GitHub-Copilot-CLI and Coding-Agent, Goose, Grok-Build, Groq-Code-CLI,
Jules-Cloud, OpenCode, OpenHands, Sourcegraph-Cody-CLI, and Qwen (recording notes only).

The given list covers Anthropic, OpenAI, Azure OpenAI, Gemini/Vertex, xAI, Groq, DeepSeek,
Qwen, Moonshot, Z.ai, MiniMax, Mistral, OpenRouter, Copilot, Cursor, Amp, Bedrock and local.
These surfaces are missing from it:

| Agent                                | Surface not in the list                                                                           | Quota unit                                                                                                                                                                                                                       | Cache relevance                                                                                                                |
| ------------------------------------ | ------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| **AntiGravity**                      | Google AI Pro/Ultra subscription quota (not the Gemini API)                                       | "usage is correlated with the 'work done' by the agent". Refresh every 5 h on Pro/Ultra, weekly on Free (documented: <https://blog.google/feed/new-antigravity-rate-limits-pro-ultra-subsribers/>)                               | Unknown. "Work done" may or may not discount cached tokens. Needs its own dossier.                                             |
| **Jules (cloud)**                    | Google AI plan task quota                                                                         | Tasks: 15/100/300 per rolling 24 h; 3/15/60 concurrent (documented: <https://jules.google/docs/usage-limits/>)                                                                                                                   | **Cache-neutral** for the user (tasks, not tokens).                                                                            |
| **Gemini CLI, Google login**         | Gemini Code Assist (individual, Standard, Enterprise) and Google AI plans                         | Model requests per day: Standard 1,500, Enterprise 2,000. "one prompt might result in multiple model requests" (documented: <https://docs.cloud.google.com/gemini/docs/quotas>). Free individual: 1,000/day (unverified snippet) | **Cache-neutral** (request-counted). Only the API-key path is token-priced.                                                    |
| **Sourcegraph Cody CLI**             | Sourcegraph Cody Enterprise (seat-licensed; models routed by the Sourcegraph instance)            | Seat. Cody Free/Pro ended 2025-07-23 (unverified secondary: <https://en.wikipedia.org/wiki/Sourcegraph>)                                                                                                                         | **Cache-neutral / invisible** to the user.                                                                                     |
| **OpenHands**                        | OpenHands LLM provider (`openhands/` models via OpenHands Cloud; LiteLLM proxy, "at cost")        | Tokens at provider list price, cached input discounted (documented-ish: <https://docs.openhands.dev/openhands/usage/llms/openhands-llms>)                                                                                        | Pass-through like Amp credits, so the upstream TTL applies.                                                                    |
| **OpenCode**                         | opencode's hosted gateway/subscription (Zen/Go) (unverified; not in the repo spec)                | —                                                                                                                                                                                                                                | Needs a check if AH supports it.                                                                                               |
| **Crush, Goose**                     | "OpenAI-compatible APIs" (any gateway: Together, Fireworks, Cerebras, LiteLLM, Vercel AI Gateway) | —                                                                                                                                                                                                                                | Long tail. Treat generically: trust `cached_tokens` if present; otherwise unknown.                                             |
| **Grok Build**                       | Mentions Together once (`Grok-Build.md`)                                                          | —                                                                                                                                                                                                                                | Minor.                                                                                                                         |
| **Claude Code, Codex subscriptions** | Claude Pro/Max and ChatGPT plans                                                                  | Plan-window quotas                                                                                                                                                                                                               | Covered under Anthropic/OpenAI, but listed separately as **subscription surfaces** because quota, not money, is what is spent. |

---

## Implications for a cache-warmth timer

**Give these surfaces a warmth timer.** The cost of resuming depends on elapsed time, and the
observer can compute the deadline:

| Surface                                          | Deadline                                                                                                                                                                                        | Cold / warm input cost                                                                                             |
| ------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| OpenRouter                                       | `t_last + min(upstream TTL, 10 min sticky)`, or the upstream TTL alone if `provider.order` is pinned or there is one upstream. Gemini-on-OpenRouter counts from the write time (non-refreshing) | Up to 12.5–20× on Anthropic, 4–10× on implicit-cache upstreams                                                     |
| Copilot on AI credits (default since 2026-06-01) | `t_last + 1 h` (`+ 24 h` for OpenAI models)                                                                                                                                                     | About 25× on Anthropic models (cache write vs cached input). The long TTL makes this a low-urgency timer           |
| Cursor                                           | `t_last + 5 min` for Claude, `+ 30 min` for GPT-5.6                                                                                                                                             | 25× (Claude), 10× (GPT-5.4), 2.5× (Composer). Included usage drains at API rates, so plan users pay too            |
| Bedrock Nova                                     | `t_last_hit + 5 min` (only ≤20K tokens cacheable)                                                                                                                                               | Small absolute stakes                                                                                              |
| Bedrock GPT-5.6+                                 | `t_last + 30 min`                                                                                                                                                                               | —                                                                                                                  |
| Z.ai GLM credit plans                            | TTL undocumented; learn it from `cached_tokens` turning to 0                                                                                                                                    | About 4×, halved off-peak                                                                                          |
| Kimi Code (new plans)                            | Learn empirically                                                                                                                                                                               | Token-metered credits; cache discount undocumented, so lower priority                                              |
| Amp credits, OpenHands provider                  | The upstream's TTL. Amp's chosen TTL is unknown, so default to 5 min until captured                                                                                                             | Provider pass-through                                                                                              |
| Ollama                                           | `t_last + keep_alive` (default 5 min)                                                                                                                                                           | The cost is latency (10–200× longer time-to-first-token) and nothing else. A useful tiebreaker, not a money signal |

**Treat these as cache-neutral.** For the user, the charge does not depend on timing, so the
inbox should not reorder for cache reasons. Latency is the only difference, and it is the
provider's to absorb:

- Copilot **legacy premium requests**: one request × multiplier per prompt, warm or cold.
- **Alibaba Model Studio Coding Plan** (Qwen Code's paid path): counted by model calls.
- **Z.ai legacy prompt plans**: counted by prompts.
- **Jules**: counted by tasks.
- **Gemini CLI on Google login / Code Assist**: counted by requests.
- **Sourcegraph Cody Enterprise**: seat-based.
- **AntiGravity** until "work done" is shown to discount cached tokens.

AH should show the session as "cache: n/a (request-billed)" so that the user is not nudged for
nothing.

**Capacity-evicted, not time-expired.** These need a different signal from a TTL countdown:

- **llama.cpp server**: LRU slots plus an 8 GiB host cache, no TTL.
- **vLLM APC**: LRU blocks, no TTL.
- **LM Studio MLX**: LRU disk checkpoints.
- **Ollama while loaded**: as llama.cpp.

For these, show "likely warm" while no other session has used the same model and server since
`t_last`. Read `cache_n` and `prompt_n` (llama.cpp) after each turn to confirm. An auto-respond
"fire before expiry" mode is pointless here, except under Ollama's `keep_alive` where the expiry
is real but merely reloads the model and re-prefills.

**Design notes that follow from this:**

1. The timer key must be **surface + model + routing identity** (OpenRouter `session_id` or its
   message hash, Codex `prompt_cache_key`), not just the session. A model switch makes the cache
   cold at once on every surface.
2. Each turn should take the TTL from the observed request (`cache_control.ttl`,
   `prompt_cache_options.ttl`, Bedrock `cacheDetails`, Ollama `keep_alive`). Fall back to
   documented defaults only when the request does not show it.
3. A keep-alive ping (auto-respond) only pays off when the cache read of a ping costs less than
   the expected cold write. On Anthropic-backed surfaces a ping costs about 0.1×N. It is
   worthwhile only if the user is likely to reply within one more TTL, and it is never worthwhile
   on request-billed plans, where a ping burns a whole request or prompt from the quota.
4. Surfaces where the observer cannot see usage fields live (Cursor's Connect wire, Amp's RPC)
   get documentation-default deadlines. They should be flagged "unconfirmed" in the UI until a
   capture shows cache fields.

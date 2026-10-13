# Prompt-Cache Lifetime and Pricing: OpenAI, Codex Plans, Azure, xAI, Groq

<!-- cspell:words Ultrafast subpages mult overweights -->

Fetched 2026-10-13. Evidence labels:

- **[doc]**: stated in a primary provider document (URL given).
- **[src]**: read in source code (repo path:line or upstream file).
- **[obs]**: measured earlier in this repo (cited path).
- **[unverified]**: inference or undocumented. Treat as a hypothesis.

This extends `specs/3rd-Party-Agents/Prompt-Caching.md` (fetched 2026-10-09) and
`docs/research/Active-Proxy/{OpenAI,xAI}.md`. The section "Corrections to existing
repo research" at the end lists the places where those files are now out of date.

---

## 1. OpenAI public API (Responses and Chat Completions)

Primary sources:

- Guide: <https://developers.openai.com/api/docs/guides/prompt-caching> (Markdown at `.md`)
- Responses reference: <https://developers.openai.com/api/reference/resources/responses/methods/create>
- Pricing: <https://developers.openai.com/api/docs/pricing>
- Data controls: <https://developers.openai.com/api/docs/guides/your-data>
- Conversation state: <https://developers.openai.com/api/docs/guides/conversation-state>
- WebSocket mode: <https://developers.openai.com/api/docs/guides/websocket-mode>

### Mechanism

There are two regimes, split by model generation.

**GPT-5.6 and later (5.6 Sol/Terra/Luna, GPT-6 Astra/Sol/Luna, GPT-6.1 Sol).**
Caching is implicit by default, with optional explicit breakpoints [doc, guide
§"GPT-5.6 and later"].

- `prompt_cache_options.mode` is `implicit` (the default) or `explicit`.
- Implicit mode puts a breakpoint at the end of the latest eligible message:
  a user message, the last tool response in a group, or the last developer message
  of the initial block.
- `prompt_cache_breakpoint: {"mode":"explicit"}` marks a content block.
- A request can write at most 4 cache entries. In implicit mode one slot goes to
  the implicit breakpoint.
- Explicit mode with no breakpoints disables caching and cache-write charges for
  that request.
- `prompt_cache_options.prewarm: true` writes the cache without generating output.
  Prewarm writes are billed at the cache-write rate [doc, guide §"Prewarm the cache"].

**Earlier models (≤ GPT-5.5).** Caching is implicit only. Breakpoints fall at fixed
intervals: every 2,048 tokens for GPT-5.5 and GPT-5.5 Pro, and at model-dependent
intervals for older models [doc, guide §"Summary of model differences"].

### Lifetime tiers and who sets them

| Models                                                                                             | Field                      | Allowed values                                               | Default                                                      | Documented lifetime                                                                                                                                                                |
| -------------------------------------------------------------------------------------------------- | -------------------------- | ------------------------------------------------------------ | ------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GPT-5.6+                                                                                           | `prompt_cache_options.ttl` | `"30m"` only                                                 | `"30m"`                                                      | "A cached prefix remains eligible for reuse for 30 minutes after its most recent write or reuse, though OpenAI may retain it longer." [doc, guide §Cache lifetime]                 |
| GPT-5.5, GPT-5.5 Pro                                                                               | `prompt_cache_retention`   | `"24h"` only (`in_memory` returns an error [doc, your-data]) | `24h`                                                        | "Typically around 30 minutes, up to 24 hours" [doc, guide table]                                                                                                                   |
| gpt-5.4, gpt-5.2, gpt-5.1(-codex/-codex-max/-codex-mini/-chat-latest), gpt-5, gpt-5-codex, gpt-4.1 | `prompt_cache_retention`   | `in_memory`, `24h`                                           | `24h` if the org has no ZDR; `in_memory` if it has ZDR [doc] | `in_memory`: "around 5 to 10 minutes of inactivity, up to one hour". `24h`: "typically keeps entries available for around 30 minutes and can retain them for up to 24 hours" [doc] |
| Other older models (gpt-4o, o-series, etc.)                                                        | `prompt_cache_retention`   | `in_memory`                                                  | `in_memory`                                                  | 5 to 10 minutes of inactivity, at most 1 hour [doc]                                                                                                                                |

Notes on these fields:

- The extended-retention model list is quoted from the guide's footnote: "`gpt-5.5`,
  `gpt-5.5-pro`, `gpt-5.4`, `gpt-5.2`, `gpt-5.1-codex-max`, `gpt-5.1`,
  `gpt-5.1-codex`, `gpt-5.1-codex-mini`, `gpt-5.1-chat-latest`, `gpt-5`,
  `gpt-5-codex`, and `gpt-4.1`" [doc].
- `prompt_cache_retention` is now marked **Deprecated** in both the Responses and
  the Chat Completions references. It "expresses a maximum retention policy, while
  `prompt_cache_options.ttl` expresses a minimum cache lifetime. The two fields are
  independent and do not interact" [doc, Responses reference; [src]
  openai-python `src/openai/types/chat/completion_create_params.py:199-231`].
- your-data guide: "When Zero Data Retention is not enabled for an organization,
  all queries use extended prompt caching for all supported models." It also says
  that cached KV "is not retained after the 24-hour expiration" [doc].

**Who chooses the lifetime.** On GPT-5.6+ nobody has a real choice: `30m` is the
only value. On older models the client can choose, and the organization's ZDR
setting sets the default.

### Expiry semantics

- **GPT-5.6+.** Expiry is sliding and per prefix entry: 30 minutes from the most
  recent write _or reuse_. "Reusing the prefix refreshes its lifetime without
  another cache-write charge" [doc, guide §Cache lifetime]. The 30 minutes is
  documented as a _minimum_. "OpenAI may retain it longer", and the backend may keep
  entries past 30 minutes [doc, reference `ttl`].
- **Older models.** Expiry is sliding on inactivity, with a hard cap. `in_memory`
  allows at most 1 hour; `24h` allows at most 24 hours. Both are described as
  "typically", so they are best effort.
- **Routing caveats apply to every model.** "Cached states live on individual
  machines, where traffic above 15 requests per minute can lead to overflow
  routing. A request can reuse a cached prefix only if it reaches a machine holding
  a matching entry that has not expired" [doc, §Cache location]. The 30-minute
  promise is therefore about eligibility. A hit still depends on routing.
- **No manual invalidation.** "Manual cache clearing is not currently available"
  [doc, FAQ].

### Warm vs cold cost (multipliers of base uncached input)

| Models                                          | Cold resume (prefix rewritten)                              | Warm resume (prefix read)         | Source                      |
| ----------------------------------------------- | ----------------------------------------------------------- | --------------------------------- | --------------------------- |
| GPT-5.6+ (implicit mode)                        | **1.25×** (the implicit breakpoint writes the whole prefix) | **0.1×** (GPT-6.1 Sol: **0.05×**) | [doc, guide; pricing table] |
| GPT-5.6+ (explicit mode, no breakpoint written) | 1.0×                                                        | n/a                               | [doc]                       |
| GPT-5.5, 5.4, 5.2, 5.1, 5, gpt-5.3-codex        | 1.0× (no write charge)                                      | 0.1× (5.4: 0.25/2.50)             | [doc, pricing]              |
| gpt-4.1                                         | 1.0×                                                        | 0.25×                             | [doc, pricing]              |
| gpt-4o / gpt-4o-mini                            | 1.0×                                                        | 0.5×                              | [doc, pricing]              |
| o3 / o4-mini                                    | 1.0×                                                        | 0.25×                             | [doc, pricing]              |

The guide gives the write-then-read economics directly: "writing a prefix once and
fully reusing it once costs 1.35× its ordinary input cost, compared with 2× for
processing it twice" [doc].

Selected standard-tier prices per 1M tokens (input / cached / cache-write / output,
short context ≤272K) [doc, pricing]:

| Model                                                          | Input | Cached | Cache write | Output |
| -------------------------------------------------------------- | ----- | ------ | ----------- | ------ |
| gpt-6-astra                                                    | 10.00 | 1.00   | 12.50       | 50.00  |
| gpt-6.1-sol                                                    | 2.00  | 0.10   | 2.50        | 10.00  |
| gpt-6-sol                                                      | 2.00  | 0.20   | 2.50        | 10.00  |
| gpt-6-luna                                                     | 0.10  | 0.01   | 0.125       | 0.50   |
| gpt-5.6-sol (promotional "at least through November 21, 2026") | 4.00  | 0.40   | 5.00        | 20.00  |
| gpt-5.6-terra                                                  | 2.00  | 0.20   | 2.50        | 12.00  |
| gpt-5.6-luna                                                   | 0.20  | 0.02   | 0.25        | 1.20   |
| gpt-5.5                                                        | 5.00  | 0.50   | —           | 30.00  |
| gpt-5.4                                                        | 2.50  | 0.25   | —           | 15.00  |
| gpt-5.3-codex                                                  | 1.75  | 0.175  | —           | 14.00  |

Other price rules on the same page:

- The long-context tier (>272K tokens) doubles the input, cache, and write rates.
- Batch and Flex tiers halve them. Fast doubles them. Ultrafast multiplies them by 6.
- The cached-to-input ratio is the same on every tier.
- Regional-processing (data residency) endpoints add a 10% uplift.

All of the above is [doc, pricing].

### Minimum prefix

- **GPT-5.6+:** 1,024 visible input tokens. OpenAI's hidden system tokens do not
  count [doc].
- **Earlier models:** the minimum "varies with request settings, including tools,
  images, output schemas, reasoning effort, and verbosity" [doc]. Reported
  `cached_tokens` is rounded down to a multiple of 128 [doc].

### Usage fields

- **Responses:** `usage.input_tokens_details.cached_tokens` and
  `usage.input_tokens_details.cache_write_tokens` [doc, guide §Monitor; Responses
  reference, usage schema].
- **Chat Completions:** `usage.prompt_tokens_details.cached_tokens` and
  `usage.prompt_tokens_details.cache_write_tokens` [src: openai-python
  `src/openai/types/completion_usage.py`, class `PromptTokensDetails`]. This
  settles an item the repo marked _(unverified)_. Chat Completions also accepts
  `prompt_cache_options` [src, same SDK file].
- **Agents API:** usage does _not_ expose a cache-write count [doc,
  <https://developers.openai.com/api/docs/guides/agents-api/observability>].
- **Accounting rule:** cached and written tokens are included in `input_tokens`.
  Ordinary input is `input_tokens − cached − cache_write` [doc, guide cost function].

### `prompt_cache_key` and routing

- **GPT-5.6+.** "OpenAI handles cache routing automatically; the key is not needed
  to optimize caching." The key is now framed as a tool for separating cache
  accounting and preventing cache-hit probing [doc, guide §Prompt cache keys].
- **Older models.** A stable key "helps route related requests to the same cache".
  Above about 15 requests per minute per prefix, requests can overflow to other
  machines [doc].
- **Isolation.** The cache is never shared across organizations, and "cannot be
  reused across regional processing boundaries". Within an org and region, routing
  uses machine load, a hash of the initial tokens (which includes tools), and the
  key [doc, §Cache location].

### `previous_response_id` and stored conversation state

- Server-side state does not create a separate or longer KV cache. "Even when using
  `previous_response_id`, all previous input tokens for responses in the chain are
  billed as input tokens" [doc, conversation-state]. The prompt cache then
  discounts whatever prefix matches, exactly as with full-input requests.
- The rendered prefix is the same either way. So the TTL rules above apply
  regardless of `store` or `previous_response_id` [unverified inference, consistent
  with the docs].
- WebSocket mode keeps a **connection-local in-memory cache of previous-response
  state**. This is not the KV prompt cache.
  - With `store=false`, an uncached ID fails with `previous_response_not_found`.
  - Connections last at most **60 minutes**.
  - [doc, websocket-mode §How continuation works, §limits]
  - The connection limit bounds the continuation-state lifetime, not the prompt
    cache's.
- Stored responses persist for 30 days. Conversation items have no TTL [doc]. This
  is a data-retention property, not a cache property.

### How a traffic observer can predict expiry

Track the key `(org, region, model, prompt_cache_key or leading-token hash)`. For
each key, record the start time of the last request whose prefix covers the
session's history.

- **GPT-5.6+:** warm until `last_prefill + 30 min` (guaranteed eligibility, with
  possible bonus time). Confirm with `cached_tokens > 0` and `cache_write_tokens`
  on the next request.
- **Older models with `24h` retention:** assume about 30 minutes is typical and 24
  hours is the maximum.
- **Older models with `in_memory`:** assume 5 to 10 minutes.

Caveat: the lifetime is per prefix entry, and background requests made by the
agent (titles, guardian reviews, compaction) may or may not reuse the session's
prefix [unverified].

**Confidence:** high for the GPT-5.6+ values (the guide, the reference, and the SDK
agree). Medium for the older-model "typically" figures.

---

## 2. ChatGPT-plan traffic via Codex CLI (subscription)

### What Codex sends

Source: `third-party/codex` (a workspace sibling of this repo), HEAD `a68a7a6ab0`, 2026-10-13.

- **No retention or TTL fields.** The request struct has no
  `prompt_cache_retention` and no `prompt_cache_options`. A grep across `codex-rs`
  finds neither, so Codex always takes provider defaults [src:
  `codex-rs/codex-api/src/common.rs:278-303` (`ResponsesApiRequest`), `:336-366`
  (`ResponseCreateWsRequest`)].
- **`prompt_cache_key` is always sent.** It defaults to the session/thread id.
  Internal sub-sessions use `"{source}:{parent_thread_id}"`. An override is used
  for guardian review sessions [src: `codex-rs/core/src/client.rs:646-657`;
  `codex-rs/ext/guardian-v2/src/async_scorer/sampler.rs:248`].
- **Cache affinity comes from a header on the ChatGPT backend.** The source
  comment says: "ChatGPT derives cache affinity from the Responses session-id
  header." Root sessions send the cache key as `session-id` [src:
  `codex-rs/core/src/client.rs:660-668`;
  `codex-rs/codex-api/src/requests/headers.rs:8`]. This differs from the public
  API, where routing on GPT-5.6+ is automatic.
- **Other request settings:**
  - `store: false` [src: `client.rs:1079`].
  - WebSocket transport with a `generate=false` prewarm.
  - `previous_response_id` incremental continuation on the same socket [src:
    `client.rs:10-21`, `:2115-2151`].
  - Base URL `https://chatgpt.com/backend-api/codex` [src:
    `codex-rs/model-provider-info/src/lib.rs:80`].
- **Usage parsing.** Codex reads both `cached_tokens` and `cache_write_tokens`
  [src: `codex-rs/codex-api/src/sse/responses.rs:128-151`].

### Lifetime on the subscription backend

- **Undocumented.** No OpenAI page states a TTL for `chatgpt.com/backend-api/codex`.
- **Assumption [unverified]:** the public-model rules apply, since the backend
  serves the same model families. That would mean 30 minutes minimum on GPT-5.6+
  (the default, because Codex sets nothing). For GPT-5.5 it would mean "24h"
  extended retention, typically about 30 minutes.
- **Repo evidence [obs]:** the ChatGPT endpoint returned `cache_write_tokens: 0`
  even when later requests read newly written prefixes
  (`docs/research/Active-Proxy/OpenAI.md`, "Results" section). On this surface the
  write counter cannot detect writes.

### Cost accounting against plan limits

- **No write charge.** "Codex credit billing has no separate cache-write charge.
  API-key usage follows API pricing" [doc,
  <https://learn.chatgpt.com/docs/pricing>, §Token rates; the same text appears in
  <https://learn.chatgpt.com/docs/codex-manual.md>].
- **Credit rates per 1M tokens** (input / cached input / output) [doc, same page]:

  | Model         | Input | Cached input | Output |
  | ------------- | ----- | ------------ | ------ |
  | GPT-6 Astra   | 250   | 25           | 1,250  |
  | GPT-6.1 Sol   | 50    | 2.5          | 250    |
  | GPT-6 Sol     | 50    | 5            | 250    |
  | GPT-6 Luna    | 2.5   | 0.25         | 12.5   |
  | GPT-5.6 Sol   | 100   | 10           | 500    |
  | GPT-5.6 Terra | 50    | 5            | 300    |
  | GPT-5.6 Luna  | 5     | 0.5          | 30     |
  | GPT-5.5       | 125   | 12.5         | 750    |

  Cached input costs 0.1× input on the plan (0.05× on GPT-6.1 Sol). Cold resume
  costs 1.0× input, not 1.25×.

- **Included-limit conversion is unpublished.** "Credit prices alone don't
  determine included subscription usage." The plan FAQ says "Model choice, context,
  reasoning, tool use, retrieval, and caching all affect usage" [doc, same page]. So
  caching visibly affects the 5-hour and weekly allowance, but the exact weight of
  cached tokens against _included_ limits is **unverified**. The credit rate card is
  the best available proxy.
- **Speed-mode multipliers** (relative to Standard on included usage): Fast 2.5×,
  Ultrafast 8× [doc]. These scale warm and cold costs equally.
- **Help-center rate card** (<https://help.openai.com/en/articles/20001106-codex-rate-card>)
  returned HTTP 403 to the fetcher. Search snippets agree with the learn.chatgpt.com
  rates (GPT-6.1 Sol cached 2.5 credits; gpt-5.3-codex cached 4.375 credits)
  [unverified beyond snippets].

**Confidence:** high on what Codex sends (source) and on credit billing (doc). Low
on the backend TTL (undocumented).

---

## 3. Azure OpenAI / Microsoft Foundry

Primary source: <https://learn.microsoft.com/en-us/azure/foundry/openai/how-to/prompt-caching>
(ms.date 2026-08-11). Prices come from the Azure Retail Prices API
(`https://prices.azure.com/api/retail/prices`, serviceName `Foundry Models`,
eastus2, fetched 2026-10-13). The public pricing page showed placeholders.

### Mechanism

- **GPT-5.6+:** the same as OpenAI. `prompt_cache_options.mode`
  (implicit/explicit), explicit breakpoints on both the Responses and the Chat
  Completions APIs, at most 4 writes per request.
- **Read window:** "Azure OpenAI considers up to the latest 50 breakpoints" [doc].
- **Unsupported cases:** PTU-M (provisioned) deployments do not support
  breakpoints and do not report `cache_write_tokens`. Models before GPT-5.6
  return **400** if sent `prompt_cache_options` or `prompt_cache_breakpoint` [doc].
- **Earlier models:** automatic caching. The minimum is 1,024 tokens, and the
  first 1,024 tokens must match. Hits come in 128-token increments up to GPT-5.5
  [doc].

### Lifetime

- **GPT-5.6+:** `prompt_cache_options.ttl: "30m"` is the only value and the
  default. The prefix "remains eligible for reuse for at least 30 minutes, but the
  service might retain it longer" [doc].
- **In-memory (all models GPT-4o and newer):** "typically clears caches within 5
  to 10 minutes of inactivity and always removes them within one hour of the
  cache's last use" [doc]. The hard maximum is sliding from last use, which is
  stated more precisely than in OpenAI's text.
- **Extended (up to 24h)** applies to gpt-5.5, gpt-5.4, **gpt-5.3-codex**,
  gpt-5.2, gpt-5.1-codex-max, gpt-5.1, gpt-5.1-codex, gpt-5.1-codex-mini,
  gpt-5.1-chat, gpt-5, gpt-5-codex, and gpt-4.1. It works by "offloading the
  key/value tensors to GPU-local storage when memory is full" [doc].
- **Default differs from OpenAI.** "For `gpt-5.4` and older models, if you don't
  specify a retention policy, the default is `in_memory`. … For `gpt-5.5`,
  extended retention is enabled by default" [doc]. On OpenAI, a non-ZDR org
  defaults to `24h`.

  > **Implication:** an Azure deployment of gpt-5.4 or older with no client-set
  > retention keeps the cache warm for only about 5 to 10 minutes.

### Pricing

- **Read and write rates.** "Cache reads are billed at a discount … for Standard
  deployment types and up to 100% discount on input tokens for Provisioned." The
  same cache pricing applies to both retention policies. Cache writes are charged
  on GPT-5.6+ [doc].
- **Retail meters (USD per 1M, Global Standard, short context):**

  | Model         | Input | Cached input | Cache write | Output |
  | ------------- | ----- | ------------ | ----------- | ------ |
  | gpt-5.6-sol   | 4.00  | 0.40         | 5.00        | 20.00  |
  | gpt-5.6-terra | 2.00  | 0.20         | 2.50        | 12.00  |
  | gpt-5.6-luna  | 0.20  | 0.02         | 0.25        | 1.20   |
  | gpt-6.1-sol   | 2.00  | 0.10         | 2.50        | —      |
  | gpt-5.4       | 2.50  | 0.25         | —           | —      |
  | gpt-5.3-codex | 1.75  | 0.175        | —           | —      |

  These match OpenAI list prices: write 1.25×, read 0.1× (0.05× on 6.1 Sol).

- **Data Zone meters** are 1.1× Global (for example gpt-5.6-sol DZ input 4.40,
  cache write 5.50). Long context doubles the rates. A "PP" variant (priority,
  presumably) doubles them again.

### Usage fields, isolation, data residency

- **Usage fields:** `prompt_tokens_details.cached_tokens` and, on Standard PAYG
  with GPT-5.6+, `cache_write_tokens` [doc].
- **Isolation:** "The system doesn't share prompt caches between Azure
  subscriptions" [doc].
- **Data residency:** extended caching keeps data inside the Data Zone or region
  for DZ and Regional deployments [doc].
- **`prompt_cache_key` and 15 RPM:** still recommended on 5.6+, with "~15 requests
  per minute" per prefix+key [doc]. This text predates or diverges from OpenAI's
  newer statement that the key is unneeded on 5.6+.

**Confidence:** high (doc plus retail API). Azure-specific pricing of
cached-to-input ratios for older models matches OpenAI.

---

## 4. xAI (Grok API)

Primary sources: <https://docs.x.ai/developers/advanced-api-usage/prompt-caching>
and its subpages (`/how-it-works`, `/maximizing-cache-hits`, `/usage-and-pricing`,
`/best-practices`, `/multi-turn`), plus <https://docs.x.ai/developers/pricing>.

### Mechanism

- **Automatic exact-prefix caching** over the start of the messages array. No
  breakpoints, no TTL parameter, and no write fee [doc, how-it-works,
  usage-and-pricing].
- **Supported models:** "all `grok` language models" [doc, best-practices].
- **Sticky routing:** Chat Completions uses the `x-grok-conv-id` header, and
  Responses uses the `prompt_cache_key` body field ("functions identically"). Both
  route requests to the same server, because "cache entries are stored per-server"
  [doc, maximizing-cache-hits].
- **Reasoning models** must send back encrypted `reasoning_content`, or use
  `previous_response_id`. Omitting it "is the top cause of cache misses" [doc,
  multi-turn].

### Lifetime

- **No TTL is documented.** The FAQ answer to "How long do cache entries persist?"
  is: "Cache entries can be evicted at any time due to server load or restarts. Use
  `x-grok-conv-id` to maximize retention by routing to the same server" [doc,
  best-practices].
- **Best effort:** "Prompt caching is not 100% guaranteed. Cache entries can be
  evicted due to memory pressure, and requests may be routed to different servers"
  [doc, how-it-works].
- **Expiry semantics are unverified.** Pure LRU under memory pressure is the
  likely model. No sliding window is promised.

### Pricing (USD per 1M tokens; input / cached / output) [doc, pricing]

| Model                  | <200K prompt       | ≥200K prompt        | Cached / input |
| ---------------------- | ------------------ | ------------------- | -------------- |
| grok-4.7, grok-4.6     | 2.00 / 0.50 / 6.00 | 4.00 / 1.00 / 12.00 | **0.25×**      |
| grok-4.5               | 2.00 / 0.30 / 6.00 | 4.00 / 0.60 / 12.00 | 0.15×          |
| grok-4.3, grok-4.20-\* | 1.25 / 0.20 / 2.50 | 2.50 / 0.40 / 5.00  | 0.16×          |
| grok-build-0.1         | 1.00 / 0.20 / 2.00 | 2.00 / 0.40 / 4.00  | 0.20×          |

Pricing rules:

- **Long context:** when the prompt (cached tokens included) reaches 200K, _all_
  tokens use the long-context rates [doc].
- **Priority:** priority billing is 2×. The US regional endpoint is 1.1×. "Prompt
  caching discounts are applied before the multiplier" [doc].
- **Cold resume** costs 1.0× (no write charge). **Warm resume** costs 0.15× to
  0.25×.

### Usage fields and stateful responses

- **Usage fields:** Chat Completions `usage.prompt_tokens_details.cached_tokens`;
  Responses `usage.input_tokens_details.cached_tokens`. There is no write counter
  [doc, usage-and-pricing].
- **Minimum prefix:** not documented [unverified].
- **Isolation scope:** not documented beyond per-server storage. Cross-team sharing
  is unstated [unverified].
- **Stateful Responses:** responses are stored for 30 days, and
  `previous_response_id` gives "automatic caching of conversation history" [doc,
  <https://docs.x.ai/developers/model-capabilities/text/comparison>]. The 30-day
  storage is a data-retention window, not a KV-cache lifetime.

### Observer prediction

The observer cannot predict expiry from documentation. It must estimate empirically:
record the gap between requests against `cached_tokens` for each
`x-grok-conv-id` / `prompt_cache_key`, and fit a survival curve.
`docs/research/Active-Proxy/xAI.md` already lists the open experiment.

**Confidence:** high on pricing and mechanism. **Low** on lifetime.

---

## 5. Groq

Primary sources: <https://console.groq.com/docs/prompt-caching> (`.md`), and
<https://console.groq.com/docs/models> and
<https://console.groq.com/docs/model/openai/gpt-oss-120b> for prices.

### Mechanism

- **Automatic exact-prefix caching**, which cannot be disabled. It has "no
  additional fees" [doc].
- **Supported models** are only `openai/gpt-oss-20b`, `openai/gpt-oss-120b`, and
  `openai/gpt-oss-safeguard-20b` ("starting with a limited selection") [doc].
- **Invalidation:** changes to `tool_choice` or to images invalidate the cache
  [doc].

### Lifetime

- "All cached data automatically expires after **2 hours without use**" [doc, §How
  it works]. This is sliding from last use.
- The FAQ phrases it as "automatically expires within a few hours". Hits are "not
  guaranteed" [doc].
- Storage is volatile memory only [doc].

### Pricing

- "50% discount for cached input tokens" [doc]. Cold resume costs 1.0× and warm
  resume 0.5×.
- **Model prices:** gpt-oss-120b $0.15 input, $0.075 cached, $0.60 output.
  gpt-oss-20b $0.075 input (and presumably $0.0375 cached) [doc, model pages].
- **Batch:** the cache discount does not stack with the 50% batch discount [doc].

### Other properties

- **Rate limits:** "Cached tokens do not count toward your rate limits" (they are
  subtracted after processing) [doc]. This is unique among these providers. OpenAI
  counts cached tokens toward TPM [doc, OpenAI FAQ].
- **Minimum prefix:** "ranging from 128 to 1024 tokens depending on the specific
  model" [doc].
- **Usage field:** `usage.prompt_tokens_details.cached_tokens` [doc].
- **Isolation:** never "shared between organizations" [doc].
- **Context limit:** the supported models have a 131,072-token context window
  [doc, models]. A 150K-token prefix cannot exist on Groq.

**Confidence:** high (one coherent doc page).

---

## Corrections to existing repo research

1. **`prompt_cache_key` on GPT-5.6.** `docs/research/Active-Proxy/OpenAI.md` (§GPT-5.6
   and later) says a stable `prompt_cache_key` "is required for the more reliable
   GPT-5.6 matching path" at about 15 requests per minute per key. The current guide
   says the opposite: on 5.6+, "OpenAI handles cache routing automatically; the key
   is not needed". Azure's doc still says to use it. Codex on the ChatGPT backend
   uses the `session-id` header for affinity.
2. **Read multiplier.** The same file says reads cost 0.1×. GPT-6.1 Sol now reads
   at **0.05×**.
3. **Breakpoint lookup counts.** The guide now says "the first 2 and latest 50
   explicit breakpoints, the implicit breakpoint, up to 20 earlier eligible message
   endings…". The API reference still says "latest 80". Azure says 50.
4. **Older-model retention.** `specs/3rd-Party-Agents/Prompt-Caching.md` should add
   two facts:
   - `prompt_cache_retention` is deprecated.
   - GPT-5.5 and 5.5 Pro accept only `24h` (`in_memory` errors).
     It already says `"30m"` is measured from last write or reuse, which is correct.
5. **Chat Completions usage fields** are no longer _(unverified)_: `cached_tokens`
   and `cache_write_tokens` are both in `prompt_tokens_details` (SDK source).
6. **Codex source citation.** The spec's citation
   `third-party/codex/codex-rs/core/src/client.rs:638-651` has drifted. At HEAD
   `a68a7a6ab0` the key logic is at `:646-668`.

---

## Implications for a cache-warmth timer

### Worked example

Assume a 150K-token prefix and a small new suffix (ignored). Cost is shown in
multiples of base input; "cold/warm" is the ratio between them.

| Surface / model                                                   | Safe warm window (fire before)                  | Likely real window            | Expiry anchor                              | Cold                   | Warm                  | Cold/warm     | Example cold vs warm                                      |
| ----------------------------------------------------------------- | ----------------------------------------------- | ----------------------------- | ------------------------------------------ | ---------------------- | --------------------- | ------------- | --------------------------------------------------------- |
| OpenAI API, GPT-5.6 / GPT-6 (implicit)                            | **30 min**                                      | ≥30 min ("may retain longer") | Sliding from last prefill (write or reuse) | 1.25×                  | 0.10×                 | **12.5×**     | gpt-5.6-sol: $0.75 vs $0.06                               |
| OpenAI API, GPT-6.1 Sol                                           | 30 min                                          | ≥30 min                       | sliding                                    | 1.25×                  | 0.05×                 | **25×**       | $0.375 vs $0.015                                          |
| OpenAI API, GPT-5.5 (24h only)                                    | ~30 min typical                                 | up to 24 h                    | sliding, best effort                       | 1.0×                   | 0.10×                 | 10×           | $0.75 vs $0.075                                           |
| OpenAI API, gpt-5.4 / 5.x-codex / 4.1, non-ZDR org (24h default)  | ~30 min typical                                 | up to 24 h                    | sliding, best effort                       | 1.0×                   | 0.10× (4.1: 0.25×)    | 10× (4×)      | gpt-5.4: $0.375 vs $0.0375                                |
| OpenAI API, same models with ZDR (`in_memory`) or gpt-4o/o-series | **5 min** (doc: 5–10 min idle)                  | ≤1 h                          | sliding idle, best effort                  | 1.0×                   | 0.1–0.5×              | 2–10×         | —                                                         |
| Codex on ChatGPT plan (GPT-5.6+/GPT-6)                            | 30 min [unverified, assumes API rules]          | unknown                       | presumably sliding                         | 1.0× (no write charge) | 0.10× (6.1 Sol 0.05×) | **10× (20×)** | GPT-6.1 Sol: 7.5 vs 0.375 credits                         |
| Azure, GPT-5.6+ Standard                                          | 30 min                                          | ≥30 min                       | sliding                                    | 1.25×                  | 0.10×                 | 12.5×         | same as OpenAI (DZ +10%)                                  |
| Azure, gpt-5.4 and older, **default** in-memory                   | **5 min**                                       | ≤1 h after last use           | sliding idle                               | 1.0×                   | 0.10×                 | 10×           | —                                                         |
| Azure, gpt-5.5 or `24h` set                                       | ~30 min                                         | ≤24 h                         | sliding                                    | 1.0×                   | 0.10×                 | 10×           | —                                                         |
| Azure PTU                                                         | as above                                        | as above                      | —                                          | PTU capacity           | up to 100% off        | —             | —                                                         |
| xAI grok-4.7/4.6                                                  | **undocumented**; start with ~5 min and measure | unknown                       | eviction under memory pressure             | 1.0×                   | 0.25×                 | **4×**        | $0.30 vs $0.075                                           |
| xAI grok-4.3/4.20/build                                           | undocumented                                    | unknown                       | —                                          | 1.0×                   | 0.16–0.20×            | 5–6.25×       | grok-build-0.1: $0.15 vs $0.03                            |
| Groq gpt-oss                                                      | **2 h**                                         | "a few hours"                 | sliding from last use                      | 1.0×                   | 0.5×                  | **2×**        | 150K does not fit; 120K on gpt-oss-120b: $0.018 vs $0.009 |

### Design notes

1. **Anchor the timer on the start of the last request, not the end of the
   response.** The cache is written or refreshed at prefill, so a long reasoning
   turn burns part of the window before the user sees the reply. On OpenAI GPT-5.6+
   the sliding refresh is per prefix entry. Every tool-call request in an agent turn
   re-reads and extends the session prefix, so the relevant anchor is the _last_
   provider request of the turn.
2. **For OpenAI and Azure GPT-5.6+, 30 minutes is a floor, not a typical value.**
   An auto-respond mode can safely target about 25 minutes after the last request.
   Firing does not need to be early by much more than the expected network and queue
   delay. Overflow routing above about 15 RPM per prefix, and region or org changes,
   can still miss. Confirm with `cached_tokens` on the next request.
3. **The cost of going cold is highest on GPT-5.6+ API-key traffic.**
   - It costs 12.5×, or 25× on GPT-6.1 Sol, because the implicit breakpoint
     _re-writes_ the whole prefix at 1.25×.
   - On ChatGPT-plan Codex the ratio is 10× (20×), with no write premium.
   - On xAI it is 4–6×, and on Groq only 2×.
   - Prioritization weight ∝ `prefix_tokens × input_price × (cold_mult − warm_mult)`.
     The ratio alone overweights cheap models.
4. **Azure pre-5.5 deployments default to in-memory.** A nudge must reach the user
   within about 5 minutes, or Agent Harbor should set `prompt_cache_retention:
"24h"` when it controls the request. OpenAI API-key traffic in a non-ZDR org
   already gets 24h by default on supported models.
5. **For xAI, do not show a countdown.** Show "likely warm" with decaying
   confidence until the planned experiment (`docs/research/Active-Proxy/xAI.md`)
   produces an empirical idle-gap survival curve.
6. **A deliberate keep-warm ping is possible but costly.**
   - On GPT-5.6+ a `prewarm: true` request costs a cache _write_ at 1.25× for any
     new tokens. A read-only refresh of an existing prefix costs 0.1× of the prefix.
   - A keep-alive every 25 minutes therefore costs about 0.1× prefix per ping,
     against 1.25× for a cold restart. It pays off only when the expected resume is
     less than about 12 pings away.
   - That calculation is from the documented multipliers. Whether a `prewarm`
     request refreshes the TTL of an already-cached prefix without a write charge is
     **unverified**.

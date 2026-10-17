# Prompt-Cache Lifetime and Pricing: Google, Chinese Providers, Mistral

<!-- cspell:words Philipp Schmid Willison Zhipu Plateforme -->

Researched 2026-10-13. Each claim is tagged **[doc]** (stated in primary
documentation), **[src]** (seen in source code), **[obs]** (reported by a
third party or user, not by the provider), or **[unverified]** (inference or
missing from primary docs).

"Warm" means the next request reads the prefix from the cache. "Cold" means it
misses. Multipliers are relative to the base (uncached) input price.

## Repo context read first

- `specs/3rd-Party-Agents/Prompt-Caching.md:62-71` says Gemini implicit caching
  is on for 2.5+ models with a 2,048–4,096-token minimum, and that explicit
  caching has an hourly storage price and about 10% read pricing. It marks the
  one-hour default TTL "(unverified)". This report confirms the one-hour default
  [doc]. The table at line 78 says Gemini CLI uses implicit caching only, which
  the source confirms (§3).
- `docs/research/Active-Proxy/Google-Gemini.md:84-129` lists implicit TTL and
  refresh behaviour as unknown. This report fills that gap only partly (§1, §2).
- `crates/ah-llm-cost/data/price-table.toml:344-356` models Google as
  `cache_read_multiplier = 0.1` with write = 1.0 and leaves out explicit
  storage. That matches current docs. There are no entries for DeepSeek, Qwen,
  Kimi, GLM, MiniMax or Mistral.

---

## 1. Google Gemini Developer API (ai.google.dev)

**Mechanism.** There are two kinds of caching.

- Implicit caching is automatic. It is "enabled by default for all Gemini 2.5
  and newer models" and comes with "no cost saving guarantee" [doc]
  (<https://ai.google.dev/gemini-api/docs/generate-content/caching>).
- Explicit `CachedContent` objects give a "cost saving guarantee". They are in
  Beta under `v1beta` [doc] (same page).

**Lifetime tiers and who chooses them.**

- Implicit: Google publishes no lifetime [doc: absent from
  https://ai.google.dev/gemini-api/docs/caching and the generate-content page].
  The only guidance is "send requests with similar prefix in a short amount of
  time" [doc].
  - Philipp Schmid (Google DeepMind), quoted by Simon Willison: "There is no
    fixed time, but it's should be a few minutes" [obs]
    (<https://simonwillison.net/2025/May/9/gemini-implicit-caching/>).
  - A third-party claim that the window is "5 min sliding" appears only in
    secondary blogs [unverified].
- Explicit: the client sets `ttl` or `expire_time`. "If not set, the TTL
  defaults to 1 hour." "There are no minimum or maximum bounds on the TTL."
  [doc] (generate-content/caching page).

**Expiry semantics.**

- Implicit: best-effort, provider-managed, no guarantee [doc].
- Explicit: a fixed expiry. "You can set a new ttl or expire_time for a cache.
  Changing anything else about the cache isn't supported." [doc]. The docs never
  say a read extends the TTL, so treat it as fixed unless `caches.update` is
  called [unverified, inferred from that omission].

**Warm vs cold cost.**

- Paid tier "Context caching" price is 0.1x input for every current model
  [doc] (<https://ai.google.dev/gemini-api/docs/pricing>):
  - Gemini 3.1 Pro Preview: $2.00 input, $0.20 cached (≤200k); $4.00 and $0.40
    above 200k.
  - Gemini 2.5 Pro: $1.25 and $0.125 (≤200k); $2.50 and $0.25 above 200k.
  - Gemini 3.8 Flash: $0.75 and $0.075 through 2026-12-31, then $1.50 and
    $0.15.
  - Gemini 2.5 Flash: $0.30 and $0.03.
- Implicit caching has no write charge: a miss is billed at 1.0x [doc, Vertex
  page: "billed for the input tokens used to create the cache at the standard
  input token price"]. So cold/warm = 10x.
- Explicit storage is charged per hour [doc, pricing page]:
  - $4.50/M tokens/hour for 3.1 Pro and 2.5 Pro.
  - $1.00/M/hr for 2.5 Flash.
  - 3.8 Flash: $0.50/M/hr through 2026-12-31, then $1.00.
- The old 75% discount (0.25x) applied to Gemini 2.0 models only. Vertex docs
  still say "on Gemini 2.5 or later models, this discount is 90%; on Gemini 2.0
  models, this discount is 75%" [doc, Vertex overview below].

**Minimum prefix.** Implicit and explicit share one table [doc]:

- 4,096 tokens: Gemini 3.8 Flash, 3.6 Flash, 3.1 Pro Preview.
- 2,048 tokens: 2.5 Flash, 2.5 Pro.

**Usage fields.**

- `generateContent` returns `usageMetadata.cachedContentTokenCount`
  (`cached_content_token_count` in Python) [doc + src: gemini-cli
  `packages/core/src/telemetry/types.ts:691`].
- The Interactions API returns `usage.total_cached_tokens` [doc]
  (<https://ai.google.dev/gemini-api/docs/caching>).
- No field reports a cache write.

**Isolation.**

- The Developer API caching pages do not state the scope [doc: absent].
- Paid-tier zero-data-retention docs say explicit cached content "is stored with
  a user-defined ttl or expire_time" [doc]
  (<https://ai.google.dev/gemini-api/docs/zdr>).
- Per-project isolation is likely, as on Vertex [unverified].

**How an observer could predict expiry.**

- Explicit: exact. The `cachedContents` create and update responses carry
  `expireTime`, and `GET cachedContents/{id}` returns `expire_time` [doc].
- Implicit: not predictable. The best available heuristic is warm for about 3–5
  minutes after the last request with that prefix, falling off afterwards
  [obs/unverified]. Calibrate it from observed `cachedContentTokenCount` and the
  gap between requests.

**Confidence.** High for pricing, minimums and the explicit TTL. Low for the
implicit lifetime.

## 2. Google Vertex AI / Gemini Enterprise Agent Platform

Source: <https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/context-cache/context-cache-overview>
(the old `cloud.google.com/vertex-ai/...` URL redirects here; last updated
2026-10-12). Facts below are [doc] unless marked.

**Mechanism.**

- Implicit: "All Google Cloud projects have implicit caching enabled by
  default." It gives a "90% discount on cached tokens" and also covers MaaS
  open models.
- Explicit: Gemini API `cachedContents`. The discount is 90% on 2.5+ and 75% on
  2.0.
- Caching works with Provisioned Throughput (Preview). "Caches work across
  traffic types" (a cache created under Provisioned Throughput also works with
  pay-as-you-go).

**Lifetime.**

- Explicit: default 60 minutes, minimum 1 minute, "There isn't a maximum cache
  duration".
- Implicit: no hit window is published. The zero-data-retention page says
  in-memory caching of customer data "is isolated at the project level, and has
  a 24-hour TTL" (<https://docs.cloud.google.com/vertex-ai/generative-ai/docs/vertex-ai-zero-data-retention>).
  That is a ceiling on how long data is retained, not a promise of a hit
  [doc for the ceiling; interpreting it as a hit window would be unverified].
- An administrator can turn implicit caching off per project for all regions
  (`cacheConfig`) [doc, same ZDR page].

**Warm vs cold cost.**

- Same list prices as the Developer API: 3.1 Pro $2.00 input, $0.20 cached;
  2.5 Pro $1.25 and $0.125 [doc]
  (<https://cloud.google.com/vertex-ai/generative-ai/pricing>).
- Priority tier: 3.1 Pro $3.60 input, $0.36 cached.
- Flex/Batch tiers list no cached price ("N/A") for 3.1 Pro.
- Storage for explicit caches [doc, same pricing page]:
  - $0.0000045 per token-hour ($4.50/M/hr) for 3.x and 2.5 Pro.
  - $0.000001 per token-hour ($1.00/M/hr) for Flash and Flash-Lite.
- Implicit caching has no storage cost. Cache creation is billed at standard
  input.

**Minimums.** These differ from the Developer API:

- 4,096 tokens for the Gemini 3 family.
- **6,144 tokens** for implicit caching on 3.0 Flash Preview, 3.1 Pro Preview,
  3.7 Flash and 3.8 Flash.
- 2,048 tokens for the Gemini 2 family.

**Usage field.** `cachedContentTokenCount` is used "for both implicit and
explicit caching".

**Isolation.** "Google Cloud uses your project number to isolate cached data,
and cached content is never shared across projects."

**Differences from the Developer API.**

- Vertex documents a 6,144-token implicit minimum for some 3.x models.
- It has a 1-minute minimum TTL; the Developer API says there are no bounds.
- It has a 24-hour retention ceiling.
- Implicit caching can be turned off per project.
- It works with Provisioned Throughput.
- It has data-residency guarantees.
- Explicit caching is generally available; on the Developer API it is Beta.

**Observer prediction.** Same as the Developer API.

**Confidence.** High, except for the implicit hit window, which is unknown.

## 3. Gemini CLI (Google login / Code Assist) and Google Antigravity

**Gemini CLI never creates explicit caches** [src].

- `third-party/gemini-cli` (a workspace sibling of this repo) was checked at commit `51617c1bc`
  (2026-10-12).
- No `caches.create` or `cachedContents` call exists anywhere under `packages/`.
- `cachedContent` is only forwarded when a caller sets it:
  `packages/core/src/code_assist/converter.ts:44,170` and
  `packages/core/src/utils/apiConversionUtils.ts:24,54`.
- Everything else only reads `cachedContentTokenCount` for `/stats` and
  telemetry: `packages/cli/src/ui/utils/computeStats.ts:27-31,61`, the "cache
  efficiency" figure; and `packages/core/src/telemetry/types.ts:691`.

**Its docs claim caching is unavailable on Google login.**

- `docs/cli/token-caching.md:3-16`: caching "is not available for OAuth users
  (Google Personal/Enterprise accounts) - the Code Assist API does not support
  cached content creation at this time." It "is available for" Gemini API-key
  and Vertex users [doc, repo].
- In practice that "token caching" is the providers' implicit caching, since
  the CLI creates no caches [src].
- Code Assist (`cloudcode-pa.googleapis.com`, `code_assist/server.ts:73`) passes
  `usageMetadata` straight through (`converter.ts:158`). Whether its responses
  include `cachedContentTokenCount`, and whether implicit caching happens
  server-side, is [unverified]. Prefix reuse by Google's backend is likely but
  unobservable except through that field.

**Quota under Google login counts requests, not tokens.**

- Daily limits: Code Assist Individual 1,000 requests, AI Pro 1,500, AI Ultra
  2,000, Code Assist Standard 1,500, Enterprise 2,000 [doc, repo
  `docs/resources/quota-and-pricing.md:17-29`].
- So cache warmth affects latency and Google's cost, not the user's quota.

**Google Antigravity counts tokens weighted by API price.**

- Quota is a "single rate limit, drawn down according to API pricing", e.g. "X
  tokens on Gemini Pro, 8X tokens on Gemini Flash (assuming the same ratio of
  input, output, and cache read tokens)" [doc]
  (<https://antigravity.google/blog/changes-to-antigravity-plans/>).
- Cache-read tokens are therefore a separate, presumably cheaper, input to
  quota.
- AI Pro and Ultra quotas "refresh every five hours"; the free plan has a weekly
  limit [obs, press summaries:
  https://blog.google/feed/new-antigravity-rate-limits-pro-ultra-subsribers/,
  https://9to5google.com/2026/05/21/google-has-tripled-gemini-usage-limits-for-antigravity-twice/].
- An open user report shows a 95.6% cache hit rate across 101M tokens that
  still used 59% of a 5-hour Pro quota. It asks whether the cache discount is
  degraded above 128k tokens. No maintainer has answered [obs]
  (<https://github.com/google-antigravity/antigravity-cli/issues/960>,
  2026-09-07).
- Whether Antigravity creates explicit caches is unknown; there is no public
  source [unverified].

**Implication.** Warmth matters for Antigravity quota (cache reads are
discounted against quota) but not for Gemini CLI's request-count quota.

**Confidence.** High for the source-level facts. Medium-low for Antigravity
internals.

## 4. DeepSeek API

Source: <https://api-docs.deepseek.com/guides/kv_cache> [doc].

**Mechanism.**

- "Context Caching on Disk" is "enabled by default for all users". It is
  implicit and cannot be turned off; there are no cache-control parameters.
- Prefix units are persisted at the end of the user input and at the end of the
  model output for each request. Common prefixes detected across requests are
  also persisted, as are fixed token intervals in long inputs.
- A hit requires a _full_ match of a persisted unit. This follows from Sliding
  Window Attention: request A+C will not hit unit A+B.
- "Cache construction takes seconds."

**Lifetime.** "Once the cache is no longer in use, it will be automatically
cleared, usually within a few hours to a few days." It is best-effort: "does not
guarantee a 100% cache hit rate."

**Expiry semantics.** Inactivity-based and provider-managed. A sliding window is
implied by "no longer in use" [doc-ish].

**Pricing** (<https://api-docs.deepseek.com/quick_start/pricing>) [doc]:

- deepseek-flash (V4.1-Flash), peak hours: hit $0.006, miss $0.30 → 0.02x
  (50x cold/warm).
- deepseek-v4-pro, peak hours: hit $0.044, miss $1.32 → 0.033x (30x).
- Off-peak prices are half. Peak is 01:00–04:00 and 06:00–10:00 UTC, Monday to
  Friday. There is no write surcharge.

**Minimum unit.** "The cache system uses 64 tokens as a storage unit; content
less than 64 tokens will not be cached." [doc]

**Usage fields.** `usage.prompt_cache_hit_tokens` and
`usage.prompt_cache_miss_tokens` [doc].

**Isolation.** Per account. The optional `user_id` request parameter gives
"KVCache Isolation … for users on your business side"
(<https://api-docs.deepseek.com/quick_start/rate_limit>) [doc].

**Observer prediction.** The cache is almost always warm within a working day.
The main risk is a prefix change, not elapsed time. Expect units at turn
boundaries, so a continuation that appends after the last assistant output
should hit.

**Confidence.** High.

## 5. Alibaba Cloud Model Studio / DashScope (Qwen; also Qwen Code)

Source: <https://www.alibabacloud.com/help/en/model-studio/context-cache> [doc].

**Mechanism.**

- Implicit caching is always on: "You cannot disable it".
- Explicit caching uses Anthropic-style `"cache_control": {"type":
"ephemeral"}`. It allows up to 4 markers and a 20-content-block lookback, and
  works with the OpenAI-compatible, DashScope and Anthropic-compatible APIs.
- The Responses API has a separate "Session cache".
- Hosted third-party models also support it: DeepSeek, Kimi, GLM, MiniMax.

**Lifetime.**

- Explicit: "The validity period is 5 minutes, and each cache hit resets it to
  another 5 minutes. If the cache block is not hit within 5 minutes, the system
  automatically clears it." This is a sliding window, and `ephemeral` is the
  only type.
- Implicit: "no fixed validity period. The system periodically clears cache data
  that has not been used for a long time"; "a cache miss may occur even if the
  request context is identical."

**Warm vs cold cost.**

- Explicit: creation costs 1.25x, and only the incremental tokens beyond an
  existing cached prefix are charged at that rate. A hit costs 0.1x. Cold/warm =
  12.5x.
- Implicit: a miss costs 1.0x and a hit "typically" 0.2x, so cold/warm = 5x.
- Exceptions: qwen3.8-max, qwen3.8-flash, deepseek-v4-pro and others have
  non-20% implicit rates shown only in the console. GLM models hosted there are
  priced at 25% for glm-5.2.

**Minimums.**

- Explicit: a cache block holds at least 1,024 tokens.
- Implicit: a common prefix of at least 1,024 tokens, or 512 for GLM models
  deployed by Zhipu.

**Usage fields.**

- OpenAI-compatible: `usage.prompt_tokens_details.cached_tokens` and
  `usage.prompt_tokens_details.cache_creation_input_tokens`.
- Anthropic-compatible: `cache_read_input_tokens` and
  `cache_creation_input_tokens`.
- Singapore vision models: `usage.cached_tokens`.

**Isolation.** Not stated on the page [unverified]. Endpoints are per workspace
(`{WorkspaceId}.<region>.maas.aliyuncs.com`), so per-workspace or per-account
isolation is likely.

**Qwen Code.**

- `model.generationConfig.enableCacheControl` controls the explicit markers. The
  old setting `disableCacheControl` maps to it [doc]
  (<https://github.com/QwenLM/qwen-code/blob/main/docs/users/configuration/settings.md>).
- The DashScope provider marks the last message's last content block [obs:
  search summary of the repo; https://github.com/QwenLM/qwen-code/pull/11651].
- So on DashScope, Qwen Code most likely runs on the explicit 5-minute sliding
  window by default [unverified; there is no local checkout to confirm the
  default].

**Observer prediction.**

- Explicit: deterministic. Warm until 5 minutes after the last hit or write.
  Every turn that carries the marker refreshes it.
- Implicit: unknown.

**Confidence.** High for the docs. Medium for the Qwen Code default.

## 6. Moonshot / Kimi API (platform.kimi.ai, api.moonshot.ai)

Sources: <https://platform.kimi.ai/docs/guide/context-caching> and
<https://platform.kimi.ai/docs/pricing/chat> [doc].

**Mechanism.** Automatic prefix caching ("mode": "implicit"). For kimi-k3 the
client can pick the TTL:

- Chat Completions and Responses: `prompt_cache_options: {"mode": "implicit",
"ttl": "5m"|"1h"}`.
- Anthropic Messages: a top-level `cache_control.ttl`; markers inside messages
  are ignored.
- The default is `5m`.

**Lifetime and expiry.** Sliding:

- "each hit resets the validity to 5 minutes" for `5m`, or to 1 hour for `1h`.
- "A cache entry's TTL is locked at first write". The `5m` and `1h` tiers "do
  not share entries".
- Entries "expire automatically after inactivity exceeding the selected TTL (for
  example, a 5m entry expires after at least 5 minutes of inactivity)".
- There is no manual deletion.

**Pricing for kimi-k3** ($/M tokens): input or miss $3.00; write (5m) $3.00
(1.0x); write (1h) $6.00 (2.0x); hit $0.30 (0.1x). Cold/warm = 10x for `5m` and
20x for `1h`.

**K2 series.** Hit/miss pricing only; these models do not support Cache Write
billing.

- kimi-k2.7-code: $0.19 / $0.95 (0.2x).
- kimi-k2.6: $0.16 / $0.95 (≈0.17x).
- Lifetime is not documented [unverified].

**Minimum.** "Cache is stored in blocks. A portion smaller than one full block
cannot be written". The block size is not stated.

**Usage fields.**

- Chat Completions: `usage.prompt_tokens_details.cached_tokens` and
  `usage.prompt_tokens_details.cache_write_tokens`.
- Responses: the matching `input_tokens_details` fields.
- Messages: `cache_read_input_tokens`, `cache_creation_input_tokens`, and
  `cache_creation.ephemeral_5m_input_tokens` / `ephemeral_1h_input_tokens`.
- Response headers `Msh-Usage-Cache-Write-Tokens-5m` and
  `Msh-Usage-Cache-Write-Tokens-1h`.

**Isolation.** Per organization: "shared within an organization, not across
organizations".

**Observer prediction.** Exact. Read the TTL from the request
(`prompt_cache_options.ttl` or `cache_control.ttl`) or the write headers. Expiry
is the last hit or write plus the TTL.

**Confidence.** High for K3. Low for the K2 lifetime.

## 7. Z.ai / Zhipu GLM API

Sources: <https://docs.z.ai/guides/capabilities/cache> and
<https://docs.z.ai/guides/overview/pricing> [doc].

**Mechanism.** Implicit and automatic ("Automatic Cache Recognition") for
GLM-5, 4.7, 4.6 and later. There is no client control.

**Lifetime.** Not documented on either the Z.ai or the BigModel (Chinese) pages
[doc: absent]. Third-party pages also say "Z.ai doesn't publish that time limit"
[obs] (<https://glm-ai.chat/docs/context-caching/>). The BigModel page notes
caching takes effect asynchronously ("缓存为异步生效"), so a client should wait
briefly after the first request [doc]
(<https://docs.bigmodel.cn/cn/guide/capabilities/cache>).

**Pricing** ($/M tokens):

- GLM-5.3 / 5.2 / 5.1: input $1.40, cached $0.26 (≈0.186x).
- GLM-5: $1.00 / $0.20 (0.2x).
- GLM-4.7 / 4.6: $0.60 / $0.11 (≈0.18x).
- GLM-5.3-Flash: $0.15 / $0.03 (0.2x).
- "Cached Input Storage: Limited-time Free" suggests a future storage charge.
- The cache guide still says "usually 50% of standard price", which contradicts
  the price table. Trust the table.
- The docs note this pricing does not apply to the GLM Coding Plan.
- Cold/warm ≈ 5.4x.

**Minimum.** Not stated by Z.ai. Alibaba's hosting doc says 512 tokens for
Zhipu-deployed GLM [doc, Alibaba page].

**Usage field.** `usage.prompt_tokens_details.cached_tokens`.

**Isolation.** Not documented [unverified].

**Observer prediction.** None from the docs. It has to be learned empirically
from `cached_tokens` against the gap between requests.

**Confidence.** High for prices. None for the lifetime.

## 8. MiniMax API

Sources: <https://platform.minimax.io/docs/api-reference/text-prompt-caching>,
<https://platform.minimax.io/docs/api-reference/anthropic-api-compatible-cache> and
<https://platform.minimax.io/docs/guides/pricing-paygo> [doc].

**Mechanism.**

- Passive (automatic) caching on all APIs. Prefix order is tools → system →
  user messages.
- Explicit Anthropic-compatible `cache_control` on the Anthropic API, with a
  20-block lookback.

**Lifetime.**

- Passive: "Expiration time automatically adjusted based on system load" (best
  effort, unspecified).
- Explicit: "Cached content has a lifetime of 5 minutes. Each time the cached
  content is hit, the cache lifetime is automatically refreshed at no additional
  cost" (5-minute sliding).

**Pricing.**

- Passive, MiniMax-M3 (≤512k tokens): input $0.30, cache read $0.06, so 0.2x
  and cold/warm = 5x. List prices before the "permanent 50% off" were $0.60 and
  $0.12. There is no write charge.
- Explicit, M2.x: input $0.30; write $0.375 (1.25x); read $0.03 (0.1x) for M2,
  M2.1 and M2.5, or $0.06 (0.2x) for M2.7.
- Cold/warm for explicit: 12.5x for M2.5 and 6.25x for M2.7.
- M3 explicit pricing is not in the table [unverified].

**Minimum.** 512 input tokens for passive caching. The explicit minimum is not
stated.

**Usage fields.**

- Passive (OpenAI-style): `usage.prompt_tokens_details.cached_tokens`; with the
  Anthropic API, `cache_read_input_tokens`.
- Explicit: `cache_creation_input_tokens` and `cache_read_input_tokens`.

**Isolation.** Not documented [unverified].

**Confidence.** High for explicit. Low for the passive lifetime.

## 9. Mistral API (La Plateforme)

Source: <https://docs.mistral.ai/studio/conversations/advanced/prompt-caching> [doc].

**Mechanism.**

- Automatic prefix caching, helped by an optional `prompt_cache_key` (OpenAI
  style), e.g. a conversation ID. The key "increases the chance of a cache hit,
  but it doesn't guarantee one".

**Lifetime.** Not documented [doc: absent].

**Pricing.**

- Cached tokens cost "10% of the standard input token price" (0.1x), so
  cold/warm = 10x.
- There is no write surcharge (misses are billed as standard input).

**Minimum.** 64-token blocks: "`cached_tokens` is a multiple of 64. Prompts with
fewer than 64 prompt tokens do not have cache hits."

**Usage field.** `usage.prompt_tokens_details.cached_tokens`.

**Isolation.** Not documented. The usage view is per organization [unverified].

**Confidence.** High for price and mechanism. None for the lifetime.

---

## Implications for a cache-warmth timer

The typical prefix is 150,000 tokens (≤200k, so no long-context tier). "Cold"
is a full miss: base input plus any write surcharge. "Warm" is a full read. The
suffix and output are the same either way and are ignored.

| Surface                                               | Warm window to target (from last request)                                | Window type                      | Cold $ / warm $ for 150k                                                   | Cold/warm ratio                                  |
| ----------------------------------------------------- | ------------------------------------------------------------------------ | -------------------------------- | -------------------------------------------------------------------------- | ------------------------------------------------ |
| Gemini Dev API implicit, 3.1 Pro                      | **≤3 min "likely", 3–10 min "maybe"**, then assume cold (undocumented)   | Best effort                      | $0.300 / $0.030                                                            | 10x                                              |
| Gemini Dev API implicit, 3.8 Flash                    | same                                                                     | Best effort                      | $0.1125 / $0.01125 (2026 promo price)                                      | 10x                                              |
| Gemini Dev API / Vertex explicit `CachedContent`      | Exactly until `expireTime` (default 60 min, client-set)                  | Fixed; extended only by `update` | 1.0x vs 0.1x, plus storage: 3.1 Pro $0.675/hour for 150k; Flash $0.15/hour | 10x per read; pays off at ≥2.5 reads/hour on Pro |
| Vertex implicit                                       | Same heuristic as the Dev API; data retained ≤24h, but hits not promised | Best effort                      | as Dev API                                                                 | 10x                                              |
| Gemini CLI, Google login                              | Implicit at best [unverified]                                            | —                                | No $ to the user; quota counts requests                                    | Irrelevant to quota                              |
| Antigravity                                           | Unknown                                                                  | —                                | Quota drawn down at API-price ratios including cache reads                 | ~10x for quota (assumed)                         |
| DeepSeek                                              | **Hours** (docs: "a few hours to a few days")                            | Inactivity, best effort          | flash peak: $0.045 / $0.0009; v4-pro peak: $0.198 / $0.0066                | 50x (flash) / 30x (pro)                          |
| Alibaba explicit (`cache_control`, Qwen Code default) | **5 min, sliding**, refreshed on every hit                               | Sliding, documented              | 1.25x / 0.1x                                                               | 12.5x                                            |
| Alibaba implicit                                      | Unknown ("periodically clears… not used for a long time")                | Best effort                      | 1.0x / 0.2x                                                                | 5x                                               |
| Kimi K3, 5m (default)                                 | **5 min, sliding**                                                       | Sliding, TTL locked at write     | $0.45 / $0.045                                                             | 10x                                              |
| Kimi K3, 1h                                           | **60 min, sliding**                                                      | Sliding                          | $0.90 (re-write at 2x) / $0.045                                            | 20x                                              |
| Kimi K2.x                                             | Unknown                                                                  | —                                | k2.6: $0.1425 / $0.024                                                     | ~6x                                              |
| Z.ai GLM-5.3                                          | Unknown (not published)                                                  | —                                | $0.21 / $0.039                                                             | ~5.4x                                            |
| MiniMax explicit (M2.5)                               | **5 min, sliding**                                                       | Sliding                          | $0.05625 / $0.0045                                                         | 12.5x                                            |
| MiniMax passive (M3)                                  | Unknown ("adjusted based on system load")                                | Best effort                      | $0.045 / $0.009                                                            | 5x                                               |
| Mistral                                               | Unknown                                                                  | Best effort                      | 1.0x / 0.1x                                                                | 10x                                              |

### Design recommendations

1. **The timer state has three values: Exact, Heuristic and Unknown.**
   - Exact surfaces document a sliding TTL or return an expiry time:
     - Kimi K3 (5m or 1h, read from the request or the `Msh-Usage-Cache-Write-Tokens-*` headers).
     - Alibaba explicit and MiniMax explicit (5m).
     - Gemini explicit (`expireTime`).
   - For sliding windows, expiry = time of last request + TTL. An auto-respond
     mode should fire with a safety margin of about 30–60 s, so before 4 min on
     a 5-minute window.
2. **Gemini implicit (all Google surfaces) uses a decaying heuristic.** Treat it
   as warm for 3 minutes, possibly warm up to about 10 minutes, cold after that.
   Learn per account from observed `cachedContentTokenCount`/prompt ratio
   against the gap since the previous request. Google publishes no number; the
   only primary-adjacent statement is "a few minutes".
3. **DeepSeek barely needs a timer.** Its retention is hours, so ordering by
   warmth adds little. But its cold/warm ratio is the largest (30–50x), so after
   long idle periods (overnight) the "cold" penalty is real.
4. **Unknown surfaces should use the observed data.** For Z.ai, MiniMax passive,
   Mistral, Kimi K2 and Alibaba implicit, start with a 5-minute default and fit
   it from the observed hit ratio against the idle gap.
5. **The value of a warm reply is (cold − warm) × prefix.** For 150k tokens that
   is about $0.27 per turn on Gemini 3.1 Pro or Kimi K3 (5m), and $0.19 on
   DeepSeek V4-Pro peak. It is about $0.17 on GLM-5.3, about $0.05 on 3.8 Flash
   and Alibaba-hosted Flash models, and under $0.05 on MiniMax and DeepSeek
   flash. Rank sessions by this expected saving times the probability the cache
   is still warm, not by time alone.
6. **Gemini CLI on Google login: give warmth no weight.** Quota counts requests,
   and the CLI creates no explicit caches. Warmth only affects latency.
   Antigravity is the exception, because its quota counts tokens at API-price
   ratios.

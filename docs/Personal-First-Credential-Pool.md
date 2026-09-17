# Personal-first Codex subscription pool

The pool keeps tools and conversations on each operator's computer. Each
operator's requests use their own subscription until a holder reports an
explicit `usage_limit_reached` error. Further requests can borrow from accounts
whose owners have explicitly allowed that operator. Personal routing resumes at
the reported reset time, or after a configurable probe interval when the
provider gives no reset.

This is opt-in. Existing launch and credential-selection behavior is unchanged.
The implementation lives in `llm-api-proxy::credential_pool` and is exposed by
two `llm-api-proxy` subcommands. It does not require the commercial platform.

## Topology and credential ownership

```text
Local agent and tools → pool router → selected account's holder → Codex backend
```

Each holder runs on the machine that owns that account's native login. The pool
knows a separate holder access key, not the subscription's access or refresh
token. Manager access keys are distinct from holder keys. A manager cannot
nominate another owner, supply a holder URL, or inject provider authentication.
The pool and holders should be exposed through HTTPS on a private network. Their
HTTP listeners default to loopback; a TLS front door forwards only
`POST /v1/responses`. There is no public management route.

The router handles model traffic only. SD-card copies, terminal commands,
attached devices, desktop actions, and workspace files remain local. Requests
and their included conversation context transit the pool and the selected
holder; operators must trust those machines. An offline holder cannot donate.
An unavailable personal holder does **not** count as exhausted quota, so it
does not automatically authorize borrowing. The pool itself must be reachable.

### Personal history and the trust boundary

A borrower's pool key does not expose a login, account-management API, ChatGPT
history route, or the native credential file. Shared inference requests must use
`store: false`, inline conversation content, and locally executed function/custom
tools. Stored response/item/file references, hosted tools and connectors, remote
image/file URLs, stored prompt templates, and unknown request features cannot
overflow to a donor. New provider features require an explicit policy review.
This matters because limiting the URL alone does not limit everything a
[Responses request can ask the provider to access](https://developers.openai.com/api/reference/python/resources/responses/methods/create).

The pool operator can inspect requests passing through the pool. The holder's
machine owner or administrator can inspect forwarded requests and has access to
the native login. These are trusted roles, not ordinary borrowers. The native
login must be protected like a password, as the
[Codex authentication guidance](https://learn.chatgpt.com/docs/auth#credential-storage)
explains. This implementation does not prove provider-side isolation from all
personalization or future account features; dedicated work accounts are the
stronger boundary when personal chats are sensitive. Never treat the proxy as
a sandbox against someone with administrator access to a holder machine.

## Policy

- Personal account first, even if another account has more remaining capacity.
- Only a structured HTTP 429 `usage_limit_reached` fault permits overflow.
  Generic rate limits, provider overload, expired login, network errors, and
  permission failures on a member's own account do not spend someone else's
  subscription.
- `shared_with` is an explicit identity allowlist; empty means private.
- A member's `personal_account` is optional. Omit it for a **borrow-only
  member**: an operator the pool serves who contributes no subscription of
  their own. They have no personal tier to exhaust, so the shared tier is
  reachable immediately, bounded exactly as any other borrowing is: by their
  own budgets, by each donor's limits and reserved slots, and by which donors
  name them in `shared_with`. Configuration is
  rejected if no account shares with them, so a key that could never work is
  never issued. This is the shape for a fleet with more operators than
  subscriptions.
- Member budgets, each optional and each per fixed window:
  `max_borrowed_tokens` caps weighted tokens drawn from other people's
  accounts, `max_concurrent_borrowed` caps borrowed calls in flight at once,
  and `max_borrowed_requests` caps borrowed attempts. Zero requests opts out of
  borrowing. Prefer the first two: see "Usage budgets" below.
- Donor limits, each optional: `max_shared_tokens` and `max_shared_requests`
  cap what one account serves to borrowers per window, and
  `max_shared_threads` caps borrowed threads placed on it at once. Owners' own
  requests spend none of these.
- `owner_reserved_slots` reserves concurrent request slots for the owner.
  **This reserves concurrency, not a share of the subscription.** Token budgets
  bound what borrowers consume, but only as closely as the provider's reported
  usage tracks its own limits.
- Reservations count upstream attempts, including failed or disconnected ones.
  They are persisted before dispatch, preventing crash/restart budget resets.
- Concurrency is reserved until streaming ends or the caller disconnects.
- A request that finds every slot it could use busy **waits for one** instead
  of being refused, for up to `admission_wait_seconds` (default 180, at most
  3600; zero refuses at once). Codex 0.154 never retries an HTTP 429 from a
  provider (its retry policy sets `retry_429: false`), so an immediate refusal
  ended the member's turn; Codex also sets no timeout while waiting for a
  response to start, so a wait shows up only as a slower turn. On 2026-09-14,
  before this existed, twelve pooled turns ended within forty minutes because a
  donor lent three slots to five busy sessions. Only concurrency is waited out:
  an account's slots, the slots a donor lends, and a member's
  `max_concurrent_borrowed`. A spent budget, a used-up account, a donor in
  cooldown or a full thread cap is refused at once, and those persistent
  conditions are checked first, so nobody waits for a slot that would refuse
  them anyway. A waiting request holds no slot, keeps the policy it arrived
  under, wakes as soon as any call releases a slot, and re-checks every five
  seconds as insurance.
- One pool process owns one locked ledger. Independent replicas would bypass
  aggregate limits and are unsupported. Corrupt state or failed writes close
  admission instead of replenishing budgets. Keep the state directory across
  restarts; removing it resets accounting.
- Account IDs and member IDs are stable accounting identities. Renaming one or
  assigning it a different physical subscription requires administrative budget
  reconciliation. Changing the budget-window duration requires reconciliation;
  startup rejects an incompatible ledger.

### Choosing among donors

When a member borrows, eligible donors are ranked with Agent Harbor's own
account-selection policy (`ah_credentials::selection::score_observed`), fed from
what real traffic last recorded for each donor:

- **Window pressure.** Remaining share divided by remaining time in the window.
  A donor with much left and little time to use it ranks up, because that
  capacity otherwise expires unused at the reset. A donor roughly on pace does
  not: 20% of a weekly allowance with a day to go is not waste.
- **Fresh windows.** A donor whose window reset within the last hour ranks up.
  A window that has rolled over since it was last observed is treated as
  refilled and at the start of its next window.
- **Headroom under load.** A donor near its cap with requests in flight ranks
  down, quadratically in inverse headroom, since that is where limit errors
  cluster.
- **Recent failures.** A donor with a failure streak ranks down.

Codex reports only a consumed percentage, never request counts. The selection
policy previously required counts, so for Codex every term silently scored zero;
it now derives remaining share from the percentage when counts are absent, which
also fixes Agent Harbor's own Codex account selection.

Load enters the score as Agent Harbor counts concurrent sessions: the number of
live threads placed on the donor. Ties, including donors with no telemetry
yet, go to the donor with the fewest live threads, then the fewest borrowed
requests this window, so load spreads rather than draining the first donor
listed. Configuration order breaks any remaining tie.

### Thread placement

Ranking decides where a thread goes the first time it needs a donor. After
that the thread stays, following Agent Harbor's session placement: a session is
assigned an account and keeps it until that account fails or runs out, because
every move throws away the provider's prompt cache for that conversation.

- A thread is identified by the `session-id` header Codex sends, or the body's
  `prompt_cache_key`, which Codex sets to the same session. Only a hash is
  retained, in memory. After a restart a thread is simply placed again.
- On each call the member's own subscription is still tried first. Otherwise
  the account the thread was placed on goes to the front of the ranking, and
  the thread moves only if that account is exhausted, cooling down after
  failures, or at one of its limits.
- A thread counts as live on an account for ten minutes after its last call,
  and is forgotten after six idle hours.
- `max_shared_threads` refuses new borrowed threads on a donor that already
  carries that many. Threads already placed there keep their place.

### Cache routing

The ChatGPT Codex backend derives prompt-cache affinity from the `session-id`
request header, and pins the follow-up calls of one turn to one server with an
`x-codex-turn-state` token returned on the turn's first reply
([Codex 0.154 headers](https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/codex-api/src/requests/headers.rs),
[client](https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/core/src/client.rs)).
The pool originally forwarded neither, and the holder sent a new random
`session_id` on every call, so pooled sessions read 58% of their input from the
cache where direct sessions read 97%.

- The pool forwards a fixed set of routing headers after validating each
  value's shape: `session-id`, `thread-id`, `x-client-request-id`,
  `x-codex-window-id`, `x-openai-subagent`, `x-codex-beta-features` and the
  responses-lite flag. The holder sends the client's session under both
  spellings Codex has used.
- `x-codex-turn-metadata` carries the client installation ID, so like
  `client_metadata` it reaches only the member's own account.
- The provider's turn-state token never reaches the client. The client gets
  an opaque handle, and the pool presents the token again only to the account
  that issued it, so a turn that moves accounts starts fresh rather than
  sending one subscription's routing token to another.
- The holder adds `x-codex-routing-hint: model=<model>`, with `;tier=<tier>`
  when the request names a service tier. Codex sends this hint itself only
  when signed in to the Codex backend directly, which a pooled client is not,
  and the holder is the component that talks to that backend. Model and tier
  are read from the request and must be plain identifiers.

### Compaction

Codex compacts on the server only for a provider it recognises as OpenAI or
Azure
([`ConfiguredModelProvider::capabilities`](https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/model-provider/src/provider.rs)).
The pool is neither, so Codex compacts locally: it sends the thread's history
back with a summarization prompt and no tools
([`compact.rs`](https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/core/src/compact.rs)).
Captured against a recording server, that request differs from the thread's
ordinary calls only in its leading `additional_tools` item: the tool list is
empty, and so is the item ID Codex derives from it. Tool definitions open the
prompt, so every pooled compaction re-read the whole history uncached,
typically 180,000 to 240,000 tokens.

- The pool keeps each thread's tool definitions from its ordinary calls, as
  the exact bytes sent. Codex marks every request's kind (`turn`,
  `compaction`, ...) in its turn metadata.
- A compaction request with an empty tool list gets the thread's definitions
  spliced back in, and `tool_choice` set to `none`: Codex takes the summary
  from the reply's last assistant message, so the model must not answer with a
  tool call. The splice edits the request's bytes rather than re-serializing
  it, so a request the member's own account serves keeps every other byte, key
  order included.
- Definitions are scoped to the member and to Codex's `thread-id`. A sub-agent
  shares its parent's session but has its own thread and tools, and one
  member's tool list, which can name internal MCP servers, never enters
  another member's request.
- Nothing is restored for another model, the other request shape, a body with
  duplicate keys, or a thread with no ordinary call since the router started.
  Definitions are kept for six idle hours, within 64 MiB for all threads,
  least recently used forgotten first.
- Measured on 2026-09-14 through a test router and the live `sub-work` holder,
  with a scratch thread compacting at 24,000 tokens. On the deployed binary
  the compaction read 3,968 of 23,077 input tokens from cache. With the tools
  restored it read 18,560 of 27,465, all of the previous call's prompt, on
  both the member's own account and a borrowed one. Uncached input fell from
  19,109 to about 8,900 tokens, and the summaries and final answers were
  unchanged.

### Usage budgets

Request counts are a poor budget. Someone running many quick sessions in
parallel exhausts one, while a single 200,000-token thread barely registers.
The pool therefore meters what each reply actually consumed: the provider
reports usage in the reply's terminal `response.completed` event, and the pool
reads it from the relayed stream without altering or delaying it.

- Usage is combined into **weighted tokens**: uncached input at full weight,
  cached input and output at `usage_weights` (defaults 0.1 and 8, following
  OpenAI's API price ratios for GPT-5-class models). Subscription limits are
  not published in tokens, so calibrate the weights from the usage log.
- A borrowed reply is charged to the member's `max_borrowed_tokens` and the
  donor's `max_shared_tokens` when it completes. Admission checks the total so
  far, so replies still streaming can carry a member past the cap once;
  `max_concurrent_borrowed` bounds by how much. A reply cut off before its
  terminal event is not charged.
- Every served reply, borrowed or not, appends a line to
  `state/usage/YYYY-MM-DD.jsonl`: member, account, whether it was borrowed, a
  hashed thread ID, model, effort, service tier, Codex's request kind, whether
  the pool restored a compaction's tools, how long the request waited for a
  slot (`admission_wait_ms`) and how many provider overloads were waited out
  first (`overload_retries`), the account's reported primary-window usage, and
  the token counts. The two waiting fields appear only when non-zero. The log
  holds no conversation content. Sizing subscriptions reads it.
- A refusal names the limit that stopped it, in the member's terms and without
  naming any other account: their own subscription used up or with every slot
  in flight, a budget of theirs spent, or how many of the accounts shared with
  them are busy, used up, cooling down, out of sharing budget or at their
  thread limit, and how long the pool waited first. The router log line
  "Credential pool found no eligible account" lists the same obstacles by
  account.

### Broken donors and provider overload

A borrowed attempt whose donor returns 401 or 403, or whose holder is
unreachable, is recorded against that donor and the request moves on to the next
donor at once. Borrowing was already authorised by the member's own quota fault,
so a colleague's dead login is no reason to fail the turn. The donor then sits
out a cooldown of one minute, doubling per consecutive failure up to thirty
minutes, so later requests skip it instead of each rediscovering the failure. A
success clears the streak. The member's **own** account is never skipped this
way and never triggers borrowing: a broken own login is surfaced as-is.

An **unreachable** donor is different from a rejected login: a holder on a
manager's own machine is reached over the tailnet, and a path change there drops
connections for seconds, while an internet drop at either end lasts minutes. On
2026-09-17 a blip, with every other account used up, refused two sessions' calls
at once, and later that day the only donor's machine was off the internet for
about ten minutes. So when no other account can take the request, a donor whose
holder could not be reached, by this request or by an earlier one during its
cooldown, is waited for, for up to `unreachable_wait_seconds` (default 1800, at
most 86400), or `admission_wait_seconds` if that is longer. The request probes
that holder again after 1, 2, 5, 10 and then every 20 seconds, ignoring the
cooldown for the probe, and a success clears the cooldown for everyone. The
member's turn then carries on by itself once the holder answers; Codex waits for
a response to start without a time limit of its own. Once anyone reaches the
holder, the requests still waiting take its slots as they free, and they keep the
longer budget even if they now wait for a busy slot. Another usable account is
still taken at once, and limits that persist, such as a spent budget, are still
refused at once. A request that waits out the whole budget is refused with the
account described as "offline, its holder not reachable". A donor cooling down
after a 401 or 403 is not waited for.

Every wait is measured on the clock from when the request first had to wait,
including the attempts made meanwhile: a probe of an unreachable holder can take
as long as the ten-second connect timeout, and counting only the pauses between
probes stretched a three-minute wait to five minutes and twenty seconds. A
request can still overrun its budget by one attempt.

A holder whose token refresh never reached the token service, because the
network was down, clears its refresh marker and refreshes again on the next
request. Only a refresh that may have been delivered keeps the marker and needs
a new sign-in, since the token service spends a refresh token once.

A transient provider overload is waited out on the same account rather than
failed back to the client or moved to a colleague. Detection is Agent Harbor's
`proxy::overload_retry_wait`, so the pool and the proxy agree on what is an
overload as opposed to a per-account quota: HTTP 529, or 503 or 429 carrying
`Retry-After`. Retries are bounded to four and sixty seconds in total. Other
refusals, such as a malformed request, are returned to the client and are not
recorded against the account, so they cannot make a healthy account read as
broken.

A provider can also accept a call, answer `200`, and fail it inside the event
stream: a `response.failed` event with error code `server_is_overloaded`
("Selected model is at capacity. Please try a different model.") or
`slow_down`. Codex maps both to `ServerOverloaded`, which is not retryable, so
the turn ends. On 2026-09-14 seven pooled turns ended this way within forty
minutes, each failure arriving 0.4 to 2 seconds after the reply's headers.
Before relaying an event stream, the pool therefore reads its opening events,
which carry no output (`response.created`, `response.in_progress`,
`response.queued`, metadata and keep-alive comments), for up to fifteen seconds
or 4 MiB. An overload failure among them is discarded and the same account is
asked again after 2, 4, 8 and 16 seconds, within the same bound of four retries
and sixty seconds; past it the provider's own failure is relayed unchanged.
Nothing of a discarded reply has reached the client and no tool has run for it,
so a retry cannot replay anything. Any other event commits the reply, and a
failure after output has begun is relayed as it is. The router logs each retry
as "Provider failed a reply for load before any output".

### Changing policy while serving

`SIGHUP` re-reads the policy file and swaps it in without dropping a connection.
Budgets, recorded exhaustion and in-flight counts carry over, because they are
keyed by stable account and member identities. Each request pins the policy it
was admitted under, so a stream in progress finishes against the holder it
started with even if the reload moves or removes that account. New requests see
the new policy immediately: sharing grants, budget limits, added accounts and
members all apply at once, and a removed member's key is refused for new
requests. Active streams are not cut; stop the router if those must end too.

A reload that names a different ledger or budget window, fails validation, or
references an unreadable key is refused, logged, and the previous policy keeps
serving.

`SIGUSR1` forgets every recorded quota exhaustion and broken-donor cooldown, so
each account is tried again, without touching budgets. Use it when accounts
recover ahead of the provider's stated reset, such as after a goodwill or banked
reset. Both signals are local: only the router's owner or root can send them,
so they add no remote management surface.

## Capacity visibility

A successful response carries the serving account's remaining subscription
capacity. The holder parses the provider's rate-limit headers and relays a fixed
set of them; the pool validates them again rather than copying, so a
misconfigured or compromised holder still cannot push free-form text at a
borrower. Anything that is not a plain non-negative decimal within a plausible
range is dropped.

They are relayed under the provider's own names, because the Codex CLI files
any `x-<id>-primary-used-percent` family as a rate-limit bucket keyed by `<id>`
and treats `codex` as its native usage:

| Relayed header                                                                  | Meaning                       |
| ------------------------------------------------------------------------------- | ----------------------------- |
| `x-codex-primary-used-percent` / `x-codex-secondary-used-percent`               | Share of each window consumed |
| `x-codex-primary-window-minutes` / `x-codex-secondary-window-minutes`           | Window lengths                |
| `x-codex-primary-reset-after-seconds` / `x-codex-secondary-reset-after-seconds` | Time until each window resets |
| `x-codex-primary-reset-at` / `x-codex-secondary-reset-at`                       | Absolute reset time           |

`x-ah-credential-source` reports `personal` or `shared` for the same response.

What identifies a donor or what they pay for is **never** relayed: plan tier
(`x-codex-active-limit`), per-model limit names, credit balance and unlimited
flags, and the limit-reached reason. The absolute reset time is relayed
deliberately, since it equals the reply time plus the reset-after duration and
so discloses nothing new.

### Why the Codex TUI still shows no limits

A pooled session records a native usage snapshot, but the TUI's status line and
`/status` panel read limits from the ChatGPT account API, which requires the
session to be signed in to ChatGPT (`chatgpt authentication required to read
rate limits`). A pooled client deliberately has no ChatGPT login: that is the
boundary that keeps borrowers from holding anyone's token. Making the native
display work would mean giving it one, so it is not done.

### `GET /v1/capacity`

Members read capacity from the router instead. The endpoint is authenticated by
the member's own pool key and answered from the router's ledger, so asking never
spends quota. It returns JSON by default and a short terminal summary for
`accept: text/plain`:

```text
georgi
  personal   0% left (exhausted) · resets in 5d · seen 14h ago
  shared     1 account available · ~83% left
  borrowing  117 requests · 3.3M of 60.0M weighted tokens this window · resets in 33m
  in flight  3 of 12 borrowed calls
  slots      3 of 7 lending slots in use
```

`in flight` is the member's own borrowed calls against their
`max_concurrent_borrowed`. `slots` is the limit donors set: borrowed calls from
any member occupying the lending slots of the donors available to this member.
When it is full, new borrowed calls wait for a slot.

A member sees their own subscription in full. Accounts shared with them are
reported only in aggregate: how many are usable now, their mean remaining share,
and when the soonest exhausted donor recovers if none is usable. No account
identifier, owner, plan or email appears. The mean is approximate by
construction, because plans differ in size and the pool does not reveal which
plan a donor holds.

Readings come from real traffic. Usage made outside the pool, such as an owner
running `codex` directly on a pooled login, is invisible until the pool next
serves a request from that account; `observed_seconds_ago` says how old each
reading is.

## Configure holders

Create a separate random holder key, stored in a private file. The native
`auth.json` must be a ChatGPT subscription login with a `tokens.account_id`
matching `account_id`. API-key mode and a different logged-in identity are
rejected. The holder uses the existing AH Codex subscription header builder and
the fixed `https://chatgpt.com/backend-api/codex/responses` endpoint. No metered
fallback is possible through this holder.

Example `holder.json` (replace paths, account ID and model allowlist):

```json
{
  "auth_file": "/private/agent-harbor/codex/auth.json",
  "account_id": "the-native-chatgpt-account-id",
  "token_file": "/private/agent-harbor/holder.key",
  "models": ["your-enabled-codex-model"],
  "request_timeout_seconds": 300,
  "manage_refresh": true
}
```

```bash
llm-api-proxy codex-credential-holder --config /private/agent-harbor/holder.json
```

With `manage_refresh: true`, the holder is the sole refresh authority. On a 401
it serializes an OAuth refresh, atomically saves the new native tokens, and
retries the same request once. Concurrent requests reuse the refreshed token.
A durable refresh marker prevents reuse of a possibly consumed refresh token
after a crash, timeout, or cancellation; an unresolved refresh requires a fresh
login. The holder refuses to overwrite a native login changed during refresh.
Use a dedicated native login file and do not run another application's refresh
loop against it. The refresh protocol follows
[Codex's native auth implementation](https://github.com/openai/codex/blob/main/codex-rs/login/src/auth/manager.rs).

With `manage_refresh: false` (the default), an existing external authority
maintains the file, and the holder only re-reads it. Neither mode runs initial
login, 2FA, or recovery login automatically. Do not copy rotating logins between
computers. A holder holds an exclusive local lock for its login file.

## Configure the pool

Create the state directory with mode `0700`, and all key files with mode `0600`
on Unix. Use random access keys of at least 32 bytes. Keys must be unique across
members and holders. The JSON contains file paths, never the key values.

Example `pool.json` for two operators:

```json
{
  "state_file": "/private/agent-harbor/pool/usage.json",
  "models": ["your-enabled-codex-model"],
  "budget_window_seconds": 86400,
  "quota_probe_seconds": 300,
  "request_timeout_seconds": 300,
  "admission_wait_seconds": 180,
  "unreachable_wait_seconds": 1800,
  "members": [
    {
      "id": "operator-a",
      "token_file": "/private/agent-harbor/pool/operator-a.key",
      "personal_account": "subscription-a",
      "max_borrowed_requests": 100
    },
    {
      "id": "operator-b",
      "token_file": "/private/agent-harbor/pool/operator-b.key",
      "personal_account": "subscription-b",
      "max_borrowed_requests": 100
    }
  ],
  "accounts": [
    {
      "id": "subscription-a",
      "owner": "operator-a",
      "responses_url": "https://holder-a.example/v1/responses",
      "holder_token_file": "/private/agent-harbor/pool/holder-a.key",
      "shared_with": ["operator-b"],
      "max_concurrent_requests": 2,
      "owner_reserved_slots": 1,
      "max_shared_requests": 100
    },
    {
      "id": "subscription-b",
      "owner": "operator-b",
      "responses_url": "https://holder-b.example/v1/responses",
      "holder_token_file": "/private/agent-harbor/pool/holder-b.key",
      "shared_with": ["operator-a"],
      "max_concurrent_requests": 2,
      "owner_reserved_slots": 1,
      "max_shared_requests": 100
    }
  ]
}
```

```bash
llm-api-proxy credential-pool --config /private/agent-harbor/pool/pool.json
```

Connect the local agent using a custom Responses provider whose base URL is the
pool's HTTPS `/v1` endpoint and whose bearer key is that manager's pool key.
Supply the complete conversation input on each turn. The subscription login
belongs to the holder, not to this custom-provider connection. Provisioning
these endpoints and selecting the custom provider are explicit setup steps;
there is no automatic fleet deployment or WebUI toggle in this change.

For the Codex CLI, add this provider to the client's `config.toml`, replacing
the URL and model. Keep this client configuration separate from the holder's
dedicated login directory:

```toml
model = "your-enabled-codex-model"
model_provider = "harbor_pool"
web_search = "disabled"

[model_providers.harbor_pool]
name = "Agent Harbor pool"
base_url = "https://pool.example/v1"
env_key = "AH_POOL_KEY"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
```

Load `AH_POOL_KEY` from that operator's private key file into the client process
environment. Leave `request_max_retries` and `stream_max_retries` at Codex's
defaults. An earlier version of this guide set both to zero, so that a borrowed
request could not be charged twice; in practice every transient stream drop then
failed the whole turn, where a direct session reconnects unnoticed, and the user
re-sent it anyway. A retried request is a fresh request: it goes through admission
again and is charged as another attempt, exactly like a manual re-send. These settings
follow the [Codex configuration reference](https://learn.chatgpt.com/docs/config-file/config-reference)
and [custom-provider authentication](https://learn.chatgpt.com/docs/auth#alternative-model-providers).
The holder's dedicated native login uses `cli_auth_credentials_store = "file"`
so its credentials live at `CODEX_HOME/auth.json`; initial login remains an
interactive operator setup step.

Provider-hosted web search is disabled because borrowing permits local tools
only. A web-search tool executed locally with the borrower's own authority can
still be exposed as a function tool.

## Context and retry boundaries

The same serialized request, including tool history, goes to the alternate
holder, with one deliberate transformation: provider-assigned item IDs are
removed on the borrowed path. Every real client replays the model's own output,
and the Responses API stamps an `id` on each item it returns, so an unmodified
turn would otherwise carry the originating account's identifiers into a donor
request. Under `store: false` those IDs address nothing server-side, so dropping
them is lossless. Inline content, item order and encrypted reasoning survive,
and encrypted reasoning has been verified to port across accounts intact.
`client_metadata` is also removed when borrowing. It carries a stable
installation ID alongside session, thread and window identifiers that
fingerprint the borrower's own machine, and a donor account has no need for
them; the provider accepts a turn without the field.

Requests served by the caller's own account are forwarded byte-for-byte; only a
borrowed attempt is re-serialized.

Every turn resends the whole conversation, so request bodies grow with the
thread, and images grow them fastest: a screenshot costs far more bytes than
tokens. A real thread with 17 screenshots sent about 11 MiB per turn while using
225k of its 258k-token window. OpenAI documents a 50 MB total payload for image
inputs (<https://platform.openai.com/docs/guides/images-vision>), but the Codex
subscription backend served a turn of nearly 64 MiB carrying 87 images, and
that thread's next turn, 66.4 MiB, stalled on the pool's former 64 MiB cap. The
router and holders now buffer up to 256 MiB per request, so the pool is never
the tighter limit. A larger body is refused with `413` and
`request_too_large` before it reaches any account, and the router logs the
refusal with the declared size. A body that declares a larger length is refused
without being read. Retrying or compacting cannot shrink such a request, since
both resend the same history; the thread has to continue in a new session.

Both the router and each holder check the caller's key before reading any of
the body, so only pool members, and for a holder only the router, can make
them buffer a request that large.

Recent Codex clients declare their tool surface as an `additional_tools` input
item rather than the top-level `tools` field. Both forms are validated by the
same rule, recursing through namespaces: every declared tool must execute on
the borrower's machine, so a hosted tool cannot reach a donor through either
path.

Because the request vocabulary is an explicit allowlist, a client release that
introduces a new top-level field or input item type loses the ability to
overflow until that field or type is reviewed and classified here. This has
happened three times: `client_metadata`, `additional_tools`, and the
`agent_message` items Codex 0.154 records when a sub-agent reports to its
parent. A multi-agent thread replays those items on every request, so one
unclassified item stopped the whole thread from borrowing. A refusal now
names the obstacle, by field or type name only, both in the router log
("Credential pool cannot lend for this conversation") and in the error the
client shows, so an unexplained stall no longer needs a captured request body. The pool does not restart the agent, rerun
local tools, or summarize its conversation. Beyond reading a reply's opening events, it does not buffer or
replay a response after successful response headers: a dropped or errored stream is returned to the client as a stream
failure, never silently retried on another account. The one exception is a
reply the provider fails for load before any output, which is retried on the
same account; see "Broken donors and provider overload".

`previous_response_id` and `conversation` refer to provider-held state and
cannot be transferred to a different account. Requests carrying these references
may use the personal account, but cannot overflow. Clients must use full-input
requests with `store: false` and local tools for cross-account continuation.
Stored files/items and hosted tools likewise cannot overflow. This is not website-chat migration.
Compatibility of a real Codex version, including encrypted reasoning items and
its native HTTP/SSE behavior, still requires live validation. WebSocket transport
and account-side background jobs are outside this POST-only interface.

## Verification

The focused suite uses local HTTP fixtures and does not launch agent binaries:

```bash
nix develop .#rust-focused --command just test-rust-package-focused llm-api-proxy --lib credential_pool::tests::
```

Run the remaining checks from the full repository Nix development environment:

```bash
just test-rust
just lint-rust
prek run
```

Tests cover unchanged request bodies, persistent borrowing caps, explicit sharing,
owner concurrency reserves, personal-account reset, unauthorized access,
non-quota errors, identity pinning, streaming lease release, waiting for a busy
slot and giving up after the admission wait, refusing spent budgets at once,
refusal wording that names no account, and overloads failed inside the stream:
retried before output, relayed after it, and bounded. Every test keeps
a unique `credential-pool-*.log` in the system temporary directory.

## Related specifications

- [Credential management](../specs/Public/Credentials-Management.md#runtime-credential-switching)
- [Credential automation](../specs/Public/Credential-Automation.md)
- [Fault injection and credential switching](../specs/Public/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md)

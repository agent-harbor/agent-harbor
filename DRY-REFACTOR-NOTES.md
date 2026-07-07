<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# DRY refactor: `ah threads` vs the existing chat-history / RPC code

## Duplication found (mapped precisely)

### TS adapters (`electron-app/src/main/browser-automation/adapters`)

1. **Per-provider `listChats` are near-verbatim copies.** ChatGPT, Gemini,
   Claude and Grok each implement `listChats` with an identical shape: find the
   `chatItemSelector()` anchors, read `href`, extract the conversation id with a
   provider-specific regex (`/\/c\//`, `/\/app\//`, `/\/chat\//`), read the
   title from `textContent`, push `{ id, title, url }`, then apply the `limit`
   slice. The only difference is the URL segment — which the base adapter already
   knows via `conversationUrlSegment()` / `conversationIdFromUrl()`.

2. **`listThreads` (ChatGPT + Gemini) re-does the map + limit + dedup** that the
   threads path shares with listing. Both overrides scrape raw
   `{ id, title, url }` rows (in-page), then repeat the `scraped.map(...) +
dedup + limit.slice(...)` tail that `listChats` also has.

3. **Markdown extraction formatting is duplicated.** The base
   `extractConversationMarkdown` formats `enumerateMessages()` as
   `## User/Assistant/System\n\n{content}` joined by blank lines. Gemini's
   override re-implements the exact same role-heading formatting inline (in the
   page-`evaluate`) because it walks Gemini's `<user-query>`/`<model-response>`
   custom elements. Same output shape, two copies.

   > Note: `exportChat` on ChatGPT/Claude turned out **not** to overlap — those
   > are settings-page stubs that verify the provider's "email me my data"
   > export button exists; they never extract conversation content. There is no
   > `exportChat` RPC handler. So the "full chat-history-export" overlap with
   > `ah threads` is smaller than the brief assumed; the real shared surface is
   > the **thread/chat enumeration + markdown extraction** primitives, which is
   > what this refactor converges.

### Rust bridge (`crates/ah-cli/src/cloud_coding.rs`)

4. **Every `ElectronRpcClient::call_*` method re-implements the JSON-RPC
   request/response boilerplate.** `call_list_threads` and `call_get_thread`
   (the new threads path) are byte-for-byte the same skeleton as
   `call_verify_login_status`, and share the send-preamble and
   response-matching branch with `call_await_login`,
   `call_submit_research_brief`, `call_session_open`, `call_session_eval_script`
   and `shutdown`: allocate `next_id`, build a `JsonRpcRequest`, write+flush to
   stdin, then loop over `recv_electron_stdout_line`, parse `JsonRpcResponse`,
   match the id, convert a JSON-RPC error to `anyhow::Error`, else deserialize
   the result. There was **no** shared helper — the threads structs
   (`ListThreadsResponse` / `GetThreadResponse` / `ThreadSummary`) were parsed
   through a parallel hand-rolled loop.

## Shared primitives extracted

### TS — `base-adapter.ts` (+ types in `adapters/types.ts`)

- `RawThreadSummary` (types.ts): intermediate `{ id, title?, url? }` shape that
  every scraper produces.
- `ConversationTurn` (types.ts): `{ role, content }` shape consumed by the
  markdown formatter.
- `ChatServiceAdapter.finalizeThreadSummaries(raw, options)` — dedup by id,
  map to `ChatSummary`, apply `limit`. **Callers:** base `listChatsFromSidebar`,
  ChatGPT `listThreads`, Gemini `listThreads`.
- `ChatServiceAdapter.listChatsFromSidebar(frame, options)` — the shared
  anchor-scrape used by every provider `listChats`; extracts the id via the
  adapter's own `conversationIdFromUrl()` (no per-provider regex). **Callers:**
  ChatGPT / Gemini / Claude / Grok `listChats`.
- `ChatServiceAdapter.formatConversationTurns(turns)` — the role-heading
  Markdown formatter. **Callers:** base `extractConversationMarkdown`, Gemini
  `extractConversationMarkdown` (its page-`evaluate` now returns structured
  turns instead of a pre-formatted string).

### Rust — `cloud_coding.rs` (`ElectronRpcClient`)

- `send_rpc_request(method, params) -> Result<u64>` — the id + build + write +
  flush + trace preamble. **Callers:** all `call_*` methods + `shutdown`.
- `match_rpc_response(line, id) -> Result<Option<Value>>` — interpret one
  stdout line as the final response for `id`: `Ok(None)` = keep reading
  (notification / other id), `Ok(Some(result))` = matched, `Err` = JSON-RPC
  error. **Callers:** every `call_*` receive loop.
- `call_rpc::<T>(method, params, timeout, timeout_message) -> Result<T>` — the
  full typed request/response for the pure (no-notification) calls, built on the
  two helpers above. **Callers:** `call_verify_login_status`,
  `call_list_threads`, `call_get_thread`.

## Callers now converged

- `ah threads list` → `call_list_threads` → `call_rpc` (same primitive as
  verify-login) → `ThreadSummary`/`ListThreadsResponse`.
- `ah threads get` → `call_get_thread` → `call_rpc`.
- TS `listThreads`/`listChats`/`extractConversationMarkdown` all funnel through
  the three shared base-adapter helpers.

## Behavior deliberately preserved

- CLI surfaces (`ah threads list`/`get`) and their output formatting are
  unchanged.
- Provider-specific DOM scraping (ChatGPT scroll/virtualization, Gemini sidebar
  reveal + custom-element walk, diagnostic-on-empty errors) is kept — only the
  map/dedup/limit tail and the markdown formatting were hoisted.
- `listThreads` still emits absolute URLs; `listChats` still emits the raw
  `href` (Gemini test asserts `/app/chat-uuid-1`).

### Overview

Goal: Implement the Credentials Management system described in [Credentials-Management.md](../../../specs/Credentials-Management.md), covering secure multi-account storage, encryption, acquisition workflows, account selection across CLI/TUI, health reporting, and migration from legacy single-account setups. The plan aligns with configuration paths and layering rules in [Configuration.md](../../../specs/Configuration.md) and UI expectations from the TUI/CLI specs.

**Responsibilities by crate (current design):**

- `ah-credentials`: library-first crate for registry/storage, file format (generic key-value payloads), encryption, key management, and passphrase caching. It knows nothing about agent-specific credential shapes.
- `ah-agents`: provides agent-specific acquisition helpers (launch + extract credentials into key-value maps) built on its AgentExecutor implementations.
- `ah-credentials-tests`: shared fixtures/mocks for storage/encryption and acquisition harness wiring.
- `ah-cli`: glue surface that drives acquisition flows by invoking `ah-agents` extractors and persisting results via `ah-credentials`.

### Planned Crates (repository-aligned)

- `crates/ah-credentials/`: library-first crate for registry/storage, file format, encryption/key management, verification hooks, and passphrase caching APIs consumed by `ah-cli`, `ah-agent start`, and TUI. No agent-specific extraction logic lives here.
- `crates/ah-credentials-tests/` (optional): shared fixtures and mock-agent harnesses for integration tests to keep `ah-credentials` deps slim; mirrors the workspace pattern of test helper crates.

### Milestones

**M1. Storage Registry & Config Wiring**

- **Deliverables:**
  - Define `accounts.toml` schema and load/store layer (metadata, aliases, status, timestamps, `encrypted` flag) in a reusable crate (library-first, binary-free).
  - Implement file layout under `{config-dir}/credentials/` with `keys/` and `temp/` subdirectories; enforce owner-only permissions.
  - Integrate config defaults (`[credentials]` block) honoring precedence rules from Configuration.md, including `storage-path`, `default-accounts`, and `auto-verify-*`.
  - Validation routines for account names/aliases, agent type matching, and stale metadata cleanup.
- **Verification:**
  - [ ] Unit tests for TOML round-trip and schema validation (valid/invalid cases).
  - [ ] Permission tests ensuring created files/dirs are `0600`/`0700` on supported platforms.
  - [ ] Config precedence tests covering AH_HOME override and repo/user/system layering.
  - [ ] In-memory registry operations (add/update/delete/list) fuzzed for alias collisions and duplicate agents.

**M2. Encryption & Key Management** _(Status: Complete – Dec 4, 2025)_

- **Deliverables:**
  - AES-256-GCM encryption module with Argon2id passphrase derivation (PHC strings stored per account) and authenticated envelopes for credential payloads.
  - Session unlock cache (per-process) with secure zeroization and configurable inactivity timeout surfaced via config.
  - Key rotation flow supporting re-encryption of existing `*.enc` files with new passphrases/ciphers.
  - Optional plaintext support maintained for non-sensitive accounts; mixed encrypted/unencrypted coexistence.
- **Library guidance:** Use RustCrypto `aes-gcm` crate (audit by NCC Group) and pin to >=0.10.3 (or >=0.11 once stable) to avoid recent AEAD CVEs; enable the `zeroize` feature.
  - **KDF guidance:** Derive keys with RustCrypto `argon2` (Argon2id default) and store PHC strings with per-account salt; expose tunable params with secure defaults (e.g., m≥64 MiB, t≥3, p=1) informed by current hardening guidance.
- **Verification:**
  - [x] Crypto property tests (encrypt→decrypt round-trip, tag tampering detection, salt/iteration variation).
  - [x] Rotation tests migrating sample payloads between ciphers/keys without data loss.
  - [x] Memory hygiene tests (drop wipes buffers, no plaintext persisted on disk after operations).
  - [x] CLI unlock prompt mocked to ensure no repeated passphrase asks within a session cache window.

**M3. Credential Acquisition Pipelines** _(Status: Complete – Dec 5, 2025)_

- **Deliverables:**
  - Agent-specific acquisition helpers in `ah-agents` (Codex, Claude, Cursor) that create isolated temp HOME, launch the agent binary, wait for login completion, and return extracted credentials as key-value maps (per 3rd-Party-Agents specs).
  - `ah-credentials` remains agent-agnostic; it only provides the temp directory utilities and storage hooks used by the glue layer.
  - `ah-cli` glue that orchestrates acquisition: calls `ah-agents` helpers, enforces temp workspace cleanup (no residual credentials), and persists the returned key-value pairs via `ah-credentials`.
  - Pluggable extraction interface in `ah-agents` to support future agents plus detectors for success/failure and expiry metadata.
  - Verification hook (lives in `ah-agents` or `ah-cli` glue) to probe freshly acquired credentials against provider APIs/CLIs to populate `status/plan/limits`.
- **Verification:**
  - [x] Integration tests using mock agents and fixture credential stores to assert extraction paths and cleanup (in `ah-agents` + glue).
  - [x] Expiry detection tests (expired tokens rejected; fresh tokens marked active).
  - [x] Failure-path tests (login aborted, missing binaries) with actionable error messages.
  - [x] Concurrency test ensuring two acquisitions for different agents do not leak temp dirs or cross-contaminate HOME.

**M4. Account Management CLI Surface** _(Status: Complete – Feb 16, 2026)_

- **Deliverables:**
  - Implement CLI commands: `ah credentials add/list/remove/verify/reauth/import/encrypt/decrypt/encrypt-status`, following the formatting rules in CLI.md and confirmation/backup prompts in the spec.
  - JSON and human output with color/status indicators; `--compact` flag support.
  - Alias handling, default account inference, and clear errors for unknown/expired accounts.
  - Test log file generation per AGENTS testing guidelines.
- **Completed:**
  - [x] `ah credentials add <agent> [name]` - Interactive credential acquisition with isolated HOME
  - [x] `ah credentials import <agent> [name]` - Import credentials from system locations (HOME, CODEX_HOME, keychain)
  - [x] `ah credentials list` - Display all stored accounts grouped by agent type
  - [x] `ah credentials remove` - Remove accounts with confirmation prompts
  - [x] `ah credentials verify` - Verify credential validity
  - [x] `ah credentials reauth` - Re-authenticate expired accounts
  - [x] `ah credentials reauth --method web` - Route subscription-provider login through an
        Agent Harbor browser profile (Codex, Claude Code, Cursor Agent, Gemini CLI; implemented
        2026-05-22)
  - [x] `ah credentials encrypt/decrypt/encrypt-status` - Encryption management
  - [x] Hierarchical storage layout: `keys/{account}/{agent}.json`
  - [x] Account uniqueness by (name, agent) pair - same name can be reused across agents
  - [x] Gemini CLI acquisition/import support for Google OAuth credential files
- **Verification:**
  - [x] Snapshot tests for help/usage output and list rendering (standard + `--compact`).
  - [x] Command integration tests covering happy paths and error handling (missing account, double-remove, expired).
  - [x] Encryption/decryption CLI tests with mocked passphrase input and status reporting.
  - [x] Reauth flow test asserting updated `last_used` and refreshed credentials after acquisition rerun.

**M5. Agent Start/TUI/Health Integration** _(Status: Complete – Feb 16, 2026)_

- **Deliverables:**
  - Account resolution engine per spec (explicit account, task metadata, config defaults, most-recent active, interactive prompt).
  - `ah agent start` integration: account implies agent type; passes credentials to agent HOME setup and sandbox isolation hooks.
  - TUI advanced launch options dropdown wired to registry with status colors and preferred-account handling.
  - `ah health` augmentation reporting counts, per-account usage/limits, and recommendations.
- **Completed:**
  - [x] Account resolution engine with priority chain (explicit flag > task metadata > config defaults > most-recent active > interactive prompt > env fallback)
  - [x] `ah agent start --account` flag for credential selection
  - [x] Account implies agent type derivation
  - [x] Credential copying to agent HOME with proper permissions
  - [x] Persistent AH-managed agent homes preserve same-account native token refreshes and re-import newer home credentials into the registry before launch
  - [x] Startup imports fresher real-home native credentials into the selected AH account when the
        candidate has compatible auth shape and can be safely attributed; ambiguous host candidates
        fail closed rather than overwriting the selected account
  - [x] Supervised launches prune known redundant native session artifacts from AH-managed homes
        while preserving credentials, selected-model state, skills, and minimal config
  - [x] `ah health` credential status reporting (per-agent counts, per-account status, recommendations)
- **Verification:**
  - [x] Integration tests for `ah agent start` selecting correct account across combinations of flags/config/defaults.
  - [x] TUI component tests (headless) ensuring dropdown lists filtered by agent and honors `preferred` rule.
  - [x] Health command snapshot tests verifying grouping, status colors, and recommendation generation.
  - [x] Sandbox/network policy test to confirm credentials only mounted/copied to intended session directories.

**M6. Auto-Verification & Monitoring** _(Status: Complete – Feb 16, 2026)_

- **Design:** No dedicated background thread or scheduler daemon. A shared `check_health_status` routine in `ah-credentials` probes credential validity and collects rate-limit/expiry metadata. Callers:
  - `ah health` invokes it **on demand** for all (or selected) accounts.
  - `ah tui dashboard` and `ah webui` call it **periodically via a timer** (interval from `auto-verify-interval` config) as part of their event loops.
  - On startup, if `auto-verify-on-start` is enabled, the launching process runs the routine before presenting results.
- **Deliverables:**
  - Shared `check_health_status` routine honoring config-driven intervals (`auto-verify-interval`, `auto-verify-on-start`) to refresh status/limits, with throttling/backoff on failures.
  - Rate-limit/expiry telemetry collection and storage in registry metadata for UI/CLI display.
  - Audit logging of credential access, verify attempts, and failures with redaction per Logging-Guidelines.
- **Completed:**
  - [x] `check_health_status` routine in ah-credentials with agent-specific probes (Claude, Codex, Cursor)
  - [x] Exponential backoff on failures (30s to 30min max)
  - [x] Config-driven intervals (auto-verify-interval, auto-verify-on-start)
  - [x] Health telemetry fields (last_verified, consecutive_failures, next_verify_after, rate_limits, expires_at, plan_tier)
  - [x] `sanitize_error_message()` for log redaction (API keys, JWTs, base64 tokens)
  - [x] Structured logging via tracing with secret field skipping
- **Verification:**
  - [x] Unit tests for `check_health_status` covering success, expiry detection, and backoff on repeated failures.
  - [x] Telemetry persistence tests (status and limits updated atomically; survives process restart).
  - [x] Log redaction tests asserting no secrets appear in structured logs.

**M8. Subscription Credential Proxying via llm-api-proxy** _(Status: Complete – Feb 16, 2026)_

This milestone adds HTTP-level subscription credential proxying to `llm-api-proxy`, enabling it to forward requests to Anthropic and OpenAI using OAuth/subscription tokens instead of API keys. This allows users to leverage their existing Claude Pro/Max or ChatGPT Plus/Pro subscriptions when running agents through Agent Harbor.

> **Warning – ToS & Detection Risk:** Both Anthropic and OpenAI prohibit using subscription credentials outside their official clients. Anthropic actively enforces this since January 2026 with server-side client fingerprinting and account bans. This feature operates in a gray area and may stop working at any time. Users should understand the risk before enabling it.

- **Deliverables:**

  **Anthropic (Claude Code OAuth) subscription proxying:**
  - Detect OAuth tokens (`sk-ant-oat01-...`) vs API keys (`sk-ant-api03-...`) in `ah-agents` credential retrieval and propagate an `auth_mode` field through `prepare-session` to the proxy.
  - When `auth_mode` is `oauth_subscription` for Anthropic, use `Authorization: Bearer <token>` instead of the `x-api-key` header used for API keys.
  - Inject required beta headers that Claude Code sends with OAuth requests:
    - `anthropic-beta: oauth-2025-04-20,claude-code-20250219,interleaved-thinking-2025-05-14,fine-grained-tool-streaming-2025-05-14`
    - `anthropic-version: 2023-06-01`
  - Spoof User-Agent to match Claude Code CLI: `claude-cli/<version> (external, cli)`.
  - Implement tool name transformation: Claude Code uses a specific tool naming convention. Third-party tools like [opencode-anthropic-auth](https://github.com/anomalyco/opencode-anthropic-auth) (MIT license) have documented that Anthropic validates tool names against an allowlist when OAuth tokens are used. Current bypass strategies include:
    - PascalCase + `_tool` suffix (e.g., `python-repl` → `PythonRepl_tool`) to match Claude Code conventions
    - Randomized 6-character suffix tool names as a fallback when pattern-based detection triggers (per [opencode-anthropic-auth PR #13](https://github.com/anomalyco/opencode-anthropic-auth/pull/13))
    - Prefixing tool names with `mcp_` to match Claude Code's MCP tool naming
  - System prompt rewriting: replace references to the actual agent name with "Claude Code" in the system prompt, as Anthropic may inspect system prompts for client identification.
  - Implement OAuth token refresh: tokens expire after ~8 hours. Refresh via `POST https://console.anthropic.com/v1/oauth/token` with `grant_type=refresh_token`, `client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e`, and the stored refresh token. Handle 401 responses by triggering refresh before retry.
  - Store refresh tokens alongside access tokens in `ah-credentials` with expiry tracking.

  **OpenAI (Codex ChatGPT subscription) proxying:**
  - The ChatGPT subscription uses an entirely different API surface from the standard OpenAI API. Requests go to `https://chatgpt.com/backend-api/codex/responses` (not `api.openai.com/v1`). The [Codex source code](https://github.com/openai/codex) (Apache 2.0 license, also available locally at `~/blocksense/codex`) is the authoritative reference for this protocol.
  - Required headers for ChatGPT subscription auth:
    - `Authorization: Bearer <JWT_access_token>` (the OAuth access token, not an API key)
    - `ChatGPT-Account-ID: <account_id>` (workspace/account ID from JWT claims or `auth.json`)
    - `User-Agent: codex_cli_rs/<version> (<OS> <version>; <arch>) <terminal>` (e.g., `codex_cli_rs/1.2.3 (Mac OS 15.3.0; arm64) iterm`)
    - `originator: codex_cli_rs`
    - `version: <cargo_pkg_version>`
    - `session_id: <conversation_uuid>`
  - Optional headers that may improve compatibility:
    - `x-codex-turn-metadata: <JSON>` containing `turn_id`, `sandbox`, and workspace info
    - `x-codex-turn-state: <opaque_token>` replayed from the server's prior response for sticky routing
  - The wire protocol is the **OpenAI Responses API** (not Chat Completions — the Chat Completions wire API has been removed from Codex). The proxy's existing `ApiFormat::OpenAIResponses` format and SSE streaming support apply here.
  - Backend management endpoints use `/wham/` paths instead of `/api/codex/` paths:
    - Rate limits: `https://chatgpt.com/backend-api/wham/usage`
    - Tasks: `https://chatgpt.com/backend-api/wham/tasks`
  - OAuth flow uses PKCE with client_id `app_EMoamEEZ73f0CkXaXp7hrann` and issuer `https://auth.openai.com`. Token refresh every 8 days via `POST https://auth.openai.com/oauth/token` with `grant_type=refresh_token`.
  - Token storage: `~/.codex/auth.json` contains `auth_mode`, `tokens.access_token`, `tokens.refresh_token`, `tokens.account_id`, and `last_refresh` timestamp. The `id_token` JWT contains claims under `https://api.openai.com/auth` including `chatgpt_plan_type` and `chatgpt_account_id`.

  **Proxy infrastructure changes (`llm-api-proxy`):**
  - Add `auth_mode: Option<String>` (values: `"api_key"` default, `"oauth_subscription"`) to `ProviderDefinition`, `ProviderConfig`, and `ProviderInfo` types. Backward-compatible (None defaults to API key behavior).
  - Modify `send_provider_request` to branch on `auth_mode`: when `oauth_subscription` + Anthropic format, use `Authorization: Bearer` instead of `x-api-key`.
  - Add User-Agent override support: when `auth_mode` is `oauth_subscription`, apply the provider-specific User-Agent instead of the default reqwest User-Agent.
  - Extend the `prepare-session` JSON API to accept the optional `auth_mode` field per provider.
  - For Codex ChatGPT subscription mode, route requests to `chatgpt.com/backend-api/codex/responses` instead of `api.openai.com/v1`.

  **CLI and credential integration (`ah-cli`, `ah-agents`):**
  - Extend `AgentExecutor` trait with a `get_credential_info()` method returning both the credential string and its type (API key vs OAuth subscription). Default implementation wraps `get_user_api_key()` as API key mode.
  - Claude adapter: detect OAuth credentials by checking for `sk-ant-oat01-` prefix or presence of `subscriptionType` in `ClaudeCredentials`. Return `AuthMode::OAuthSubscription` accordingly.
  - Codex adapter: detect ChatGPT auth by checking `auth_mode` field in `~/.codex/auth.json`. When ChatGPT mode, extract `access_token` and `account_id` from tokens. Return the ChatGPT backend base URL and required headers.
  - Update `prepare_proxy_session` in `start.rs` to set the appropriate `auth_mode` and provider-specific headers based on the credential type.

  **Reference implementations** (studied for compatibility measures):
  - [opencode-anthropic-auth](https://github.com/anomalyco/opencode-anthropic-auth) (MIT license) — Implements PKCE OAuth flow, User-Agent spoofing (`claude-cli/2.1.2`), tool name transformation (PascalCase + `_tool` suffix with randomized fallback), system prompt rewriting, and `anthropic-beta` header injection. Most detailed documentation of Anthropic's detection mechanisms and bypass strategies.
  - [claude-max-api-proxy](https://github.com/atalovesyou/claude-max-api-proxy) (MIT license) — Alternative approach: spawns the actual `claude` CLI binary as a subprocess and translates between OpenAI and Claude Code formats. More resilient to detection since the real CLI makes the API calls, but architecturally incompatible with HTTP proxy approach.
  - [OpenAI Codex](https://github.com/openai/codex) (Apache 2.0 license, local copy at `~/blocksense/codex`) — First-party reference for the ChatGPT backend protocol. Key files: `codex-rs/core/src/auth.rs` (auth flow), `codex-rs/core/src/model_provider_info.rs` (base URL selection), `codex-rs/backend-client/src/client.rs` (request construction), `codex-rs/core/src/default_client.rs` (User-Agent/headers).

- **Completed:**
  - [x] `auth_mode` field added to `ProviderDefinition`, `ProviderConfig`, and `ProviderInfo` types
  - [x] `prepare-session` API extended to accept `auth_mode` per provider
  - [x] Anthropic OAuth subscription mode: `Authorization: Bearer` header, beta headers, User-Agent spoofing
  - [x] OpenAI ChatGPT subscription mode: endpoint routing to `chatgpt.com/backend-api/codex/responses`, required headers
  - [x] Tool name transformation: PascalCase + `_tool` suffix, MCP prefix format
  - [x] Claude credential type detection (OAuth tokens vs API keys)
  - [x] Codex auth.json parsing for ChatGPT mode
- **Verification:**
  - [x] Unit tests for auth_mode propagation through prepare-session → ProviderInfo pipeline.
  - [x] Unit tests for Anthropic header injection: correct `Authorization: Bearer` (not `x-api-key`) when `auth_mode=oauth_subscription`.
  - [x] Unit tests for User-Agent override per provider when subscription mode is active.
  - [x] Unit tests for tool name transformation (PascalCase + `_tool` suffix).
  - [x] Integration test: proxy forwards a mocked Anthropic request with OAuth headers and receives a valid response from a mock upstream.
  - [x] Integration test: proxy forwards a mocked Codex ChatGPT request to the correct `chatgpt.com/backend-api/codex/responses` endpoint with required headers.
  - [x] Token refresh test: simulated 401 triggers refresh flow and retries the request.
  - [x] Credential type detection tests: Claude OAuth tokens vs API keys correctly identified.
  - [x] Codex auth.json parsing tests: ChatGPT mode correctly extracts access_token and account_id.

**M9. Automatic Credential Selection & Rotation** _(Status: Complete – Feb 16, 2026)_

When a user has multiple accounts for the same agent (e.g., two Claude Max subscriptions, or work + personal Codex), the system should automatically select which credentials to use and, optionally, rotate between them mid-session. This milestone introduces three complementary strategies operating at different layers.

> **Prerequisites:** Strategies 1 and 2 require M5 (Agent Start integration with `ah-credentials`) — the `--account` flag and basic account resolution must exist first. Strategy 2 additionally requires M6 (Auto-Verification & Monitoring) for cached usage/limit data. Strategy 3 requires M8 (Subscription Credential Proxying) — the proxy needs `auth_mode` awareness to construct requests with different credentials.

- **Deliverables:**

  **Strategy 1: Session Round-Robin**

  Select credentials at session start by rotating through available accounts, without any limit or usage awareness. This is the simplest strategy and works even when no usage data is available.
  - Implement a round-robin selector in `ah-cli` (or the session creation layer) that cycles through active accounts for the requested agent type.
  - Use `AccountRegistry::accounts_for_agent()` to retrieve the candidate pool, filtering to `AccountStatus::Active` accounts only.
  - Track rotation state per agent type using a persistent counter or index stored alongside the registry (e.g., in `accounts.toml` metadata or a separate `rotation-state.toml`).
  - Call `AccountRegistry::mark_used()` on the selected account to update `last_used` timestamps.
  - Add a config option: `[credentials] selection-strategy = "round-robin"` (alternatives: `"default"` for current behavior, `"highest-limit"` for Strategy 2).
  - When only one active account exists for an agent, skip rotation and use it directly (no-op path).

  **Strategy 2: Highest-Limit Credential Selection**

  Select credentials at session start by choosing the account with the largest remaining usage quota. This is a limit-aware variant of Strategy 1 that optimizes for maximum session headroom.
  - Operates at the same layer as Strategy 1 (session creation in `ah-cli`).
  - Query cached usage/limit data per account (populated by M6 auto-verification) before selecting.
  - Compare remaining quotas (e.g., `limit - used` or percentage remaining) across active accounts for the requested agent type.
  - If multiple accounts have equal remaining quota, break ties using `last_used` (prefer least-recently-used) to distribute wear evenly.
  - Fallback behavior when no limit data is available for any account: degrade gracefully to round-robin (Strategy 1) or most-recently-used, and log a warning suggesting the user run `ah credentials verify` to populate usage data.
  - Config: `[credentials] selection-strategy = "highest-limit"`.

  **Strategy 3: On-the-fly Proxy Switching**

  React to credential errors mid-session by automatically switching to a different account through the proxy. This strategy is orthogonal to Strategies 1 and 2 — it can be enabled alongside either of them for defense-in-depth.
  - Implemented in `llm-api-proxy`, not in the session creation layer.
  - Extend `prepare-session` to accept multiple credential sets per provider (not just one `ProviderDefinition` per name). The proxy session stores a prioritized list of credentials to try.
  - Extend account-backed `prepare-session` requests with a dynamic credential source that points
    at the resolved Agent Harbor credentials storage directory. On each credential fault, the proxy
    must reload active compatible accounts before deciding that credentials are exhausted, so
    accounts added, removed, disabled, or re-authenticated after launch affect the running session.
  - As of 2026-05-22, the dynamic source also points at the primary account's native credential
    file in AH's managed agent home. On a credential fault, the proxy reloads that file first so a
    third-party agent's in-session token refresh can be retried and re-imported before AH switches
    to another compatible account.
  - Add retry logic in `send_provider_request`: on receiving 401 (unauthorized), 403 (forbidden), or 429 (rate limited) responses that indicate credential-level exhaustion (not transient server errors), rotate to the next credential set in the list before retrying the request.
  - Define a clear error classification: distinguish between credential errors (switch account) vs. transient errors (backoff and retry with same credential) vs. permanent errors (propagate to caller).
  - Emit structured log events when credential switching occurs, including the account name switched from/to and the trigger error code.
  - Add a config option: `[credentials] proxy-auto-switch = true|false` (default: `false`).
  - Track per-session credential switch count and expose it in proxy session metadata for observability.
  - When all credential sets are exhausted, return the last error to the caller with a clear message indicating no more accounts are available.

  **Shared infrastructure:**
  - Extend `ah-credentials` config with `selection-strategy` and `proxy-auto-switch` keys.
  - Add `AccountRegistry::active_accounts_for_agent()` convenience method that filters by `AccountStatus::Active` (if not already available).
  - Document strategy interactions: round-robin or highest-limit selects the _primary_ credential at session start; proxy-auto-switch provides _failover_ if the primary hits limits mid-session.

- **Completed:**
  - [x] Round-robin selector in `ah-cli` credential_selection module cycling through active accounts
  - [x] Persistent rotation index stored in accounts.toml metadata
  - [x] Highest-limit selector querying cached usage/limit data per account
  - [x] Tie-breaking by least-recently-used when quotas are equal
  - [x] Fallback to round-robin when no limit data available
  - [x] `prepare-session` accepting multiple credential sets per provider (alternate_credentials)
  - [x] Runtime dynamic credential source for account-backed proxy sessions, reloading active
        compatible accounts from the registry before each credential switch (May 21, 2026)
  - [x] Proxy credential switching on 401/403/429 errors with structured logging
  - [x] Error classification: credential errors vs transient vs permanent
  - [x] Config options: `selection-strategy` and `proxy-auto-switch`
- **Verification:**
  - [x] Unit tests for round-robin selection: cycles through N accounts in order, wraps around, skips inactive accounts.
  - [x] Unit tests for round-robin persistence: rotation index survives process restart.
  - [x] Unit tests for highest-limit selection: picks account with most remaining quota, falls back to round-robin when no limit data available.
  - [x] Unit tests for tie-breaking in highest-limit: equal quotas resolved by least-recently-used.
  - [x] Unit tests for `prepare-session` accepting multiple credential sets per provider.
  - [x] Integration test for proxy credential switching: mock upstream returns 401 for first credential, proxy retries with second credential and succeeds.
  - [x] Integration tests for dynamic proxy credential refresh: account added after session
        preparation is used on the next credential fault; account removed after session preparation
        is not used even if it was seeded as a static alternate.
  - [x] Integration tests for startup host-credential reconciliation: a fresher externally refreshed
        Codex credential is imported even when the registry file mtime is newer, and an unattributed
        host credential is not applied over the selected account when multiple active Codex accounts
        exist.
  - [x] Unit tests for AH-managed home cleanup preserving Codex/OpenCode credentials and model
        state while pruning native transcript/session artifacts.
  - [x] Integration test for proxy 429 handling: mock upstream returns 429 with rate-limit headers, proxy switches to next credential.
  - [x] Integration test for all-credentials-exhausted: proxy returns clear error when no accounts remain.
  - [x] Config parsing tests for `selection-strategy` and `proxy-auto-switch` options.
  - [x] End-to-end test: `ah agent start` with round-robin selects different accounts on consecutive invocations.

### Cross-Spec Dependencies

- **Configuration.md**: config directory resolution, precedence, `AH_HOME` override, and credential-related keys.
- **CLI.md**: command formatting conventions and flag mapping.
- **TUI-PRD.md / Agent-Harbor-GUI.md**: account selectors in advanced launch options.
- **3rd-Party-Agents specs**: per-agent credential storage locations and login flows.
- **Logging-Guidelines.md & Sandboxing specs**: redaction rules and isolation requirements when handling credentials.

### Implementation Summary

All milestones (M1-M6, M8-M9) are now complete. The credentials management system provides:

- **Secure multi-account storage** with hierarchical layout and owner-only permissions
- **AES-256-GCM encryption** with Argon2id KDF and passphrase caching
- **Agent-specific acquisition** via isolated HOME environments
- **Full CLI surface** for add/import/list/remove/verify/reauth/encrypt/decrypt
- **Account resolution engine** for `ah agent start` with priority-based selection
- **Health monitoring** with auto-verification, backoff, and telemetry persistence
- **Log redaction** ensuring no secrets appear in structured logs
- **Subscription credential proxying** (M8) for Claude OAuth and Codex ChatGPT subscriptions via llm-api-proxy
- **Automatic credential selection** (M9) with round-robin, highest-limit, and on-the-fly proxy switching strategies

**M8 Subscription Proxying features:**

- OAuth subscription mode (`auth_mode: oauth_subscription`) for Anthropic and OpenAI
- Tool name transformation (PascalCase + `_tool` suffix) for Claude Code compatibility
- User-Agent spoofing and beta header injection
- ChatGPT backend endpoint routing (`chatgpt.com/backend-api/codex/responses`)

**M9 Credential Selection features:**

- Round-robin selection cycling through active accounts per agent type
- Highest-limit selection choosing accounts with most remaining quota
- Proxy-level credential switching on 401/403/429 errors
- Persistent rotation state and configurable strategies

**Future enhancements** (not blocking current release):

- TUI dropdown integration for account selection in launch options
- WebUI periodic verification timer integration
- OAuth token refresh automation for long-running sessions


---

Archived milestone status record. See the [Org successor](../../../milestones/Credential-Automation.milestones.org) and the [migration inventory](README.md).

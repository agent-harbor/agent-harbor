---
title: Third-Party Agent Fault Injection and Credential Switching
status: Draft
last_updated: 2026-05-22
---

<!-- cspell:ignore claudeai -->

# Third-Party Agent Fault Injection and Credential Switching

## Scope

Agent Harbor needs to know which upstream failures cause third-party agents to retry and which
failures permanently halt the agent. This document records the initial findings and the experiment
plan for validating them under transparent proxy injection.

Transparent injection is required for this work. Configuring an agent to use a custom LLM provider
can bypass its normal subscription, OAuth, API-key, and usage-limit code paths. Fault experiments
must therefore run through the same hostnames, TLS trust path, and authentication mechanisms the
agent normally uses in production.

The main anti-halting goal is credential switching:

- If an agent re-reads credentials before each retried request, Agent Harbor can switch the local
  credential selection and return a retry-triggering synthetic fault.
- If an agent does not re-read credentials, Agent Harbor should authenticate and retry inside the
  proxy, then stream the successful response back without exposing the credential switch to the
  agent.

Product implementation note (2026-05-21): account-backed proxy sessions now include a dynamic
credential source pointing at Agent Harbor's resolved credentials registry. The proxy reloads active
accounts immediately before each credential switch, so a running session can use compatible accounts
added after launch and will stop using accounts that have been removed or disabled. This does not
change the agent-specific capability model: the proxy still filters alternates to the same provider
and auth mode so subscription credentials are not silently replaced by metered API keys.

Product implementation note (2026-05-22): AH-managed agent homes are now part of the credential
freshness model. Subscription agents may refresh local cached tokens during a session, and that
refresh can invalidate the registry copy that was projected at launch. AH therefore keeps a
persistent AH-owned home per agent family, records which `(agent, account)` owns the projected
native credential file, re-imports a newer same-account home credential before launch, and passes
the primary native credential path to the proxy's dynamic credential source. On a production
credential fault, the proxy checks that home path first; a refreshed primary token is retried before
the proxy rotates to another account. The design keeps the user's real HOME untouched while
preserving third-party agents' own multi-session token-refresh behavior.

Product implementation note (2026-05-22): startup also checks the user's real-home native
credential files as import sources, because a user may have run Codex, Claude, Cursor, or another
agent outside Agent Harbor and refreshed local subscription tokens there. AH treats those files as
source material only: it does not mutate host credential files in place. When the candidate is
fresher by explicit credential timestamps or mtime fallback, has the same provider/auth/billing
shape, and can be attributed to the selected account, AH imports it into the selected AH account and
then projects the AH-owned copy into the managed agent home. Unattributed host credentials fail
closed when multiple active accounts exist until the credentials registry has a first-class
pending-candidate state.

Product implementation note (2026-05-22): persistent AH-managed homes do not imply retaining every
native session artifact indefinitely. After supervised launches where AH regains control, AH prunes
the native sessions no AH session can resume any more, while preserving credential and configuration
material needed for future token refreshes ([§ Agent HOME Projection](#agent-home-projection)). The
cleanup covers Claude Code `.claude/projects`, Codex `.codex/sessions` and prompt history, Goose
session/log directories, and OpenCode session/message/part storage. Pure exec launches cannot run
post-exit cleanup until a later supervised launch regains control.

Product implementation note (2026-05-22): provider web re-authentication is now a first-class
credential acquisition path for subscription agents. `ah credentials reauth <account> --method web`
runs the third-party agent's native login command while pointing `BROWSER` at an Agent
Harbor-owned browser-profile wrapper. This preserves provider subscription semantics while letting
AH control the browser profile used for ChatGPT/OpenAI, Claude.ai, Cursor, and Google OAuth login.
It also gives onboarding a path to ask the user for password, SSO, 2FA, CAPTCHA, or account
selection only when the provider requires it.

## Evidence Levels

This document uses five evidence levels:

| Evidence level              | Meaning                                                                                   |
| --------------------------- | ----------------------------------------------------------------------------------------- |
| Source-backed               | Behavior was read from a local clone of the open-source agent.                            |
| Documentation-backed        | Behavior was read from official public documentation.                                     |
| Installed-binary experiment | Behavior was observed from the installed agent binary under a local mock backend.         |
| Transparent MITM experiment | Behavior was observed while the agent used its production transport path through AH MITM. |
| Session-file scan           | Candidate fault records were found on disk, but user prompts and secrets were not copied. |

The source-backed findings below were checked against these local source snapshots:

| Agent      | Upstream repository                                | Commit    |
| ---------- | -------------------------------------------------- | --------- |
| Codex CLI  | `https://github.com/openai/codex`                  | `a52c91d` |
| Goose      | `https://github.com/block/goose`                   | `5f93990` |
| OpenCode   | `https://github.com/sst/opencode`                  | `17d66ee` |
| Gemini CLI | `https://github.com/google-gemini/gemini-cli`      | `124539b` |
| Crush      | `https://github.com/charmbracelet/crush`           | `3250fef` |
| Groq Code  | `https://github.com/build-with-groq/groq-code-cli` | `a303eb4` |
| OpenHands  | `https://github.com/All-Hands-AI/OpenHands`        | `e069646` |

The OpenCode source snapshot is the upstream `dev` branch and did not fully match the installed
OpenCode `1.14.35` retry behavior observed in the black-box experiment below. Treat source-backed
OpenCode conclusions as version-sensitive until the exact release source for the installed binary is
matched.

## Transparent Injection Coverage and Live Fault-Injection Result

Transparent proxy injection is covered by automated tests, including Codex cases:

- `transparent_request_capture_ahr_matrix_records_llm_requests` exercises the real
  `llm-api-proxy raw-tls-mitm-launch` path, command-trace connect redirection, process-scoped CA
  injection, provider-shaped local upstreams, custom backend routing, and AHR `LlmRequest`
  persistence for Claude, Codex, Cursor, Gemini, and OpenCode shaped requests. That test uses a
  synthetic HTTPS origin client, not the real third-party agent binaries.
- `snapshot_indicator_codex_transparent_request_capture` and
  `snapshot_indicator_codex_agent_start_transparent_request_capture` exercise the real Codex binary
  through transparent request capture. These tests keep provider bootstrap traffic local through a
  provider-shaped pass-through server and route inference traffic to the mock LLM backend. They are
  the strongest existing automated evidence that Codex transparent capture can redirect real-agent
  requests to a mock backend. `snapshot_indicator_codex_transparent_request_capture` was re-run
  locally on 2026-05-20 and passed.
- `just test-mitm-codex` is a developer-operated live-provider smoke test. It is useful for current
  credential, provider, and trust compatibility, but it can spend provider quota and is not the same
  as the no-cost mock-backend tests.

The first live fault-injection attempt for this research exposed a narrower capture-safety issue. On
2026-05-20, Codex CLI `0.130.0` was launched through the AH transparent MITM smoke harness with
`chatgpt.com` routed to a synthetic 429 backend. A first run failed locally because Codex selected a
model unsupported by the installed CLI. A second run with `AH_MITM_MODEL=gpt-5.5` completed
successfully against the real service, used 2,591 tokens, and produced no plaintext captures or
backend hits.

That observation should be treated as a specific live-route bypass or harness mismatch, not as a
claim that Codex transparent proxy injection is generally unproven. The likely investigation points
are the exact route set, `chatgpt.com` versus `api.openai.com`, WebSocket versus HTTPS transport,
model selection, and the current DNS origin list for the real provider.

The production fault-injection harness still must fail closed. Existing tests prove the intended
transparent path, but live providers can change transport details. Before any live credential or
fault experiment proceeds, the harness must prove positive capture and backend routing with a
sentinel request for the exact agent, hostname, binary, model, and transport mode. If the sentinel is
not captured, the experiment must abort before any real provider request is sent.

## Black-Box Fault Experiments (2026-05-20)

The following experiments used installed agent binaries, AH transparent request capture, local
provider-shaped pass-through servers for bootstrap traffic, and local fault backends for inference
traffic. They did not require real provider credentials.

| Agent and version   | Fault shape                         | Observed behavior                                                                                 | Classification                                    |
| ------------------- | ----------------------------------- | ------------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| Codex CLI `0.130.0` | Persistent HTTP 500                 | 37 backend hits: 7 WebSocket upgrade attempts followed by 30 HTTPS `POST /v1/responses` attempts. | Retries strongly, then halts after retry budget.  |
| OpenCode `1.14.35`  | Persistent HTTP 500                 | Timed out after 45s with 35 repeated `POST /v1/responses` attempts.                               | Continuous retry under this installed binary.     |
| OpenCode `1.14.35`  | Temporary 429 with `Retry-After: 1` | Timed out after 45s with 40 repeated attempts.                                                    | Continuous retry under this installed binary.     |
| OpenCode `1.14.35`  | Quota-shaped 429                    | Timed out after 45s with 40 repeated attempts.                                                    | Synthetic quota body was not terminal-recognized. |
| Gemini CLI `0.41.2` | Persistent HTTP 500                 | Timed out after five attempts with exponential backoff.                                           | Retry.                                            |
| Gemini CLI `0.41.2` | Temporary 429 with `Retry-After: 1` | Timed out after five attempts with exponential backoff.                                           | Retry.                                            |
| Gemini CLI `0.41.2` | Generic `QUOTA_EXHAUSTED` 429       | Timed out after five attempts because the payload lacked a terminal-recognized quota shape.       | Retry for generic quota-shaped 429.               |
| Gemini CLI `0.41.2` | Daily `QuotaFailure` 429            | Halted after one attempt with `TerminalQuotaError`.                                               | Permanent halt.                                   |
| Gemini CLI `0.41.2` | Cloud Code `QUOTA_EXHAUSTED` 429    | Halted after one attempt with `TerminalQuotaError`.                                               | Permanent halt.                                   |

These results are useful for AH translation policy. A status code alone is not enough: Gemini
distinguishes retryable and terminal quota by structured Google error details, and OpenCode's
installed binary did not match the bounded retry behavior seen in the upstream `dev` source snapshot.
AH should preserve the original provider fault in `LlmRequest` metadata, emit a normalized
credential-health update, and record the exact agent version and fault payload that drove each
retry-or-halt decision.

## Provider Web Re-auth Findings (2026-05-22)

The first productized re-auth path covers subscription login acquisition. These findings answer how
AH should open provider login without steering users into metered API-key setup:

| Agent        | Native command               | Subscription login path AH must preserve                                      | AH implementation status                                                                   |
| ------------ | ---------------------------- | ----------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| Codex CLI    | `codex login`                | ChatGPT/OpenAI plan login; Codex docs distinguish ChatGPT plan auth from keys | `--method web` routes browser opens through AH profile; runtime tokens remain cached.      |
| Claude Code  | `claude /login`              | Claude.ai subscription OAuth                                                  | AH writes temporary `forceLoginMethod = "claudeai"` and routes browser opens via profile.  |
| Cursor Agent | `cursor-agent login`         | Cursor browser login, separate from `CURSOR_API_KEY`                          | AH routes browser opens via profile; proxy auth remains fixed-version bearer emulation.    |
| Gemini CLI   | `gemini` with OAuth selected | Google `oauth-personal` login for AI Pro/Ultra subscriptions                  | AH preselects `oauth-personal`, extracts OAuth files, and keeps runtime OAuth fail-closed. |

The web re-auth path is acquisition only. It does not by itself prove that a running agent re-reads
fresh credentials after a proxy-induced retry. The credential-reread matrix above remains the
source of truth for whether AH can switch a local file/helper and rely on the client to reload it.
For Codex, Cursor, and Gemini, current evidence says the running process keeps using cached
credentials, so runtime recovery must happen in the proxy. Claude Code is now in the same position:
its `apiKeyHelper` cannot carry a subscription OAuth credential at all (see "Claude Code's
`apiKeyHelper` is API-key only" below), so runtime recovery happens in the proxy there too.

## Dynamic Credential Reread Experiments

> **Superseded for credential switching (2026-10-26).** The measurements below
> come from the legacy probe, which routes through `LD_PRELOAD` and feeds
> agents Agent Harbor's own credential inputs (API keys, Claude Code's
> `apiKeyHelper`). The vanilla measurement of every pinned agent version — the
> agent's own configuration and native login file, `HTTPS_PROXY` routing —
> and the strategy it selects per agent are in
> [Credential-Switching.md](Credential-Switching.md) and
> [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).
> The Claude Code rows of 2026-05-20 moved to
> [Claude-Code.md § Credential switching](Claude-Code.md#credential-switching),
> marked superseded because the AH `apiKeyHelper` made them measure the helper,
> not Claude Code.

`scripts/probe_agent_credential_reload.py` is a repeatable no-cost probe for this question. It runs a
real installed agent through `llm-api-proxy raw-tls-mitm-launch`, routes the production provider
hostname to a local backend, rewrites the agent's on-disk credential file after the first
intercepted request, returns a retry-inducing fault, and records only redacted auth fingerprints.

Future runs should use the `just` wrappers so the same Nix dev-shell path and default timeouts are
used consistently:

```bash
just probe-agent-credential-reload-list
just probe-agent-credential-reload <agent> [timeout] [extra probe args...]
just probe-agent-credential-reload codex 120 --auth-scenario chatgpt-subscription
just probe-agent-credential-reload-all [timeout] [extra probe args...]
just probe-agent-fault-matrix [timeout] [--agent <agent>] [--fault-status <status>]...
```

The implemented agent names are `codex`, `claude`, `qwen`, `gemini`, `opencode`, `goose`,
`cursor`, `copilot`, and `grok`.

The probe output now records `auth_scenario`, `billing_model`, and `subscription_protocol` so a
result cannot be mistaken for a different billing/auth path. The default Codex scenario remains
`api-key`; the ChatGPT subscription path is explicit:

```bash
just probe-agent-credential-reload codex 120 --auth-scenario chatgpt-subscription
```

This scenario seeds `$CODEX_HOME/auth.json` with Codex's native `auth_mode=chatgpt`, JWT-shaped
ChatGPT tokens, and an account id in `tokens.account_id`, then routes both `chatgpt.com` and
`api.openai.com` through transparent MITM. It is intentionally separate from
`probe-agent-credential-reload-all` until it has repeated passing evidence on the currently pinned
Codex version. A first 2026-05-21 attempt using AH's old internal
`auth_mode=oauth_subscription` spelling failed before any backend request; Codex `0.130.0` expects
`apikey`, `chatgpt`, `chatgptAuthTokens`, or `agentIdentity`, so AH now accepts the native ChatGPT
spellings when extracting stored Codex subscription credentials.

The default Grok scenario seeds `$GROK_HOME/auth.json` with an xAI OAuth bearer in Grok's native
`auth.json` map shape and routes `cli-chat-proxy.grok.com` plus `api.x.ai` through the local
transparent backend. The installed Grok binary is static-pie linked, so the probe also uses the same
proxy environment and HTTP/1.1-only raw MITM path as production transparent capture. Run it with:

```bash
just probe-agent-credential-reload grok 90
```

The probe records `auth_scenario=xai-auth-json-bearer`,
`billing_model=subscription-or-api-key`, and `subscription_protocol=xai-oauth-bearer`. xAI
OAuth/session credentials are a separate bearer shape in AH storage and must not be mixed with
API-key alternates when proxy-side auth switching is choosing a replacement.

`amp`, `crush`, `groq`, `openhands`, and `windsurf` are accepted by the probe script only as
fail-closed targets. `just probe-agent-credential-reload-list` prints both the active set and the
fail-closed reasons so future probe runs do not have to rediscover which targets are safe to include
in aggregate execution. On 2026-05-20:

- The installed Crush Go binary reached the real OpenAI endpoint with the fake probe key while AH's
  current LD_PRELOAD raw TLS MITM captured no backend attempts. Do not include Crush in aggregate
  probe runs until AH has network-level transparent capture for Go binaries.
- Amp Code package inspection found the current `@ampcode/cli` executable, but the installed `amp`
  on the dev shell is still the unrelated `amp.rs` editor. Amp needs a pinned launcher wrapper and
  capture sentinel before no-cost transparent fault experiments.
- Groq Code CLI is source-backed, but no `groq` binary is installed in the current development
  environment. It needs a pinned local package or binary wrapper before transparent validation.
- OpenHands is source-backed only for now because the relevant runtime spans `openhands-ai`,
  `openhands-agent-server`, and `openhands-sdk`, and no safe no-cost installed-binary harness has
  been created yet.
- Windsurf is installed as the GUI editor/Cascade extension host, not a headless no-cost agent
  prompt harness. It needs UI or extension-host automation and a capture sentinel before transparent
  credential-switch experiments.

`scripts/probe_agent_fault_matrix.py` is a thin runner over the same transparent credential-reload
probe. It defaults to the active agent set and HTTP 429, 500, and 505, then emits JSON rows with
`client_inference_retry_detected`, `inference_attempts_after_fault`, and credential-reread fields.
Pass `--output <path>` to persist the JSON summary. Use it for broad smoke coverage, then rerun
individual rows with provider-specific fault payloads when a status is payload-sensitive. The
lower-level probe now marks every captured backend attempt with `is_inference` so future summaries
can separate true model-call retries from telemetry or setup requests that happen after the injected
fault. The named profile set currently includes `openai_rate_limit`,
`openai_usage_limit_reached`, `openai_usage_not_included`, `openai_insufficient_quota`,
`anthropic_rate_limit`, `anthropic_overloaded`, and `gemini_quota_exhausted`.

Current results:

| Date       | Agent and version                 | Credential path                              | Retry-inducing fault | Observed auth fingerprints                                                                                                                              | Classification                          |
| ---------- | --------------------------------- | -------------------------------------------- | -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| 2026-05-20 | Codex CLI `0.130.0`               | `$CODEX_HOME/auth.json`                      | HTTP 500             | 14 backend hits; every retry after the rewrite reused the primary bearer fingerprint.                                                                   | Cached in memory.                       |
| 2026-05-21 | Codex CLI `0.130.0`               | `$CODEX_HOME/auth.json`, `auth_mode=chatgpt` | HTTP 500             | 21 backend hits on `chatgpt.com/backend-api/codex`; 12 post-fault inference retries reused the primary ChatGPT bearer fingerprint.                      | Cached in memory for subscription auth. |
| 2026-05-20 | Qwen Code `0.15.6`                | `~/.qwen/settings.json`                      | HTTP 500             | Four intercepted `POST /v1/chat/completions` attempts after rewrite; every attempt reused the primary bearer fingerprint.                               | Cached in memory.                       |
| 2026-05-20 | Gemini CLI `0.41.2`               | `GEMINI_API_KEY` process environment         | HTTP 500             | Two intercepted `:streamGenerateContent` attempts; the retry reused the primary `x-goog-api-key` fingerprint.                                           | Static process credential.              |
| 2026-05-20 | OpenCode `1.14.35`                | `~/.local/share/opencode/auth.json`          | HTTP 500             | Two intercepted `POST /v1/responses` attempts after rewrite; the retry reused the primary bearer fingerprint.                                           | Cached in memory.                       |
| 2026-05-20 | Goose `1.28.0`                    | `~/.config/goose/secrets.yaml`               | HTTP 500             | Four intercepted `POST /v1/chat/completions` attempts after rewrite; every retry reused the primary bearer fingerprint.                                 | Cached in memory.                       |
| 2026-05-20 | Cursor Agent `2026.04.08-a41fba1` | `~/.config/cursor/auth.json`                 | HTTP 500             | 24 backend hits; after the `RunSSE` fault and auth-file rewrite, the retry and follow-up requests reused the primary bearer fingerprint.                | Cached in memory.                       |
| 2026-05-20 | GitHub Copilot CLI `1.0.40`       | `GITHUB_ASKPASS` helper backing file         | HTTP 500             | After a GitHub-like `/models` fault and token-file rewrite, the `/models` retry reused the primary bearer fingerprint.                                  | Cached in memory.                       |
| 2026-07-02 | Grok Build `0.2.73`               | `$GROK_HOME/auth.json`, xAI OAuth bearer     | HTTP 500             | 17 backend hits; after the first `/v1/responses` fault and auth-file rewrite, seven post-fault inference retries reused the primary bearer fingerprint. | Cached in memory.                       |

Generic HTTP 505 matrix results:

| Date       | Command                                               | Agent        | Post-fault inference retry | Credential reread result                           |
| ---------- | ----------------------------------------------------- | ------------ | -------------------------- | -------------------------------------------------- |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | Codex CLI    | Yes, 12 attempts           | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | Qwen Code    | Yes, 3 attempts            | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | Gemini CLI   | Yes, 1 attempt             | Static process credential; primary key reused.     |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | OpenCode     | Yes, 1 attempt             | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | Goose        | Yes, 3 attempts            | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | Cursor Agent | Yes, 1 attempt             | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505` | Copilot CLI  | Yes, 1 attempt             | No reread; primary bearer reused; child timed out. |

Generic HTTP 429 matrix results:

| Date       | Command                                               | Agent        | Post-fault inference retry | Credential reread result                           |
| ---------- | ----------------------------------------------------- | ------------ | -------------------------- | -------------------------------------------------- |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | Codex CLI    | Yes, 12 attempts           | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | Qwen Code    | Yes, 3 attempts            | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | Gemini CLI   | Yes, 1 attempt             | Static process credential; primary key reused.     |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | OpenCode     | Yes, 1 attempt             | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | Goose        | Yes, 3 attempts            | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | Cursor Agent | Yes, 1 attempt             | No reread; primary bearer reused.                  |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429` | Copilot CLI  | Yes, 1 attempt             | No reread; primary bearer reused; child timed out. |

The 429 table is a generic temporary-rate-limit baseline, not a subscription or quota-limit result.
Provider-specific payloads such as OpenAI `usage_limit_reached`, Anthropic weekly-limit messages,
Gemini `QUOTA_EXHAUSTED`, or Copilot quota snapshots still need targeted payload tests because many
agents branch on error body shape rather than status alone.

Named fault-profile spot checks:

| Date       | Command                                                                                       | Agent      | Retry result             | Credential and harness notes                                                                                           |
| ---------- | --------------------------------------------------------------------------------------------- | ---------- | ------------------------ | ---------------------------------------------------------------------------------------------------------------------- |
| 2026-05-20 | `just probe-agent-fault-matrix 60 --agent gemini --fault-profile gemini_quota_exhausted`      | Gemini CLI | Yes, 1 inference retry   | No reread; this fixture is not yet strong enough to reproduce the documented terminal Cloud Code quota path.           |
| 2026-05-20 | `just probe-agent-fault-matrix 60 --agent qwen --fault-profile openai_usage_limit_reached`    | Qwen Code  | Yes, 3 inference retries | No reread; Qwen treated this OpenAI-compatible body like a retryable 429 in the transparent run.                       |
| 2026-05-20 | `just probe-agent-fault-matrix 60 --agent opencode --fault-profile openai_insufficient_quota` | OpenCode   | Yes, 1 inference retry   | No reread; the installed release did not halt on this first-pass insufficient-quota fixture.                           |
| 2026-05-20 | `just probe-agent-fault-matrix 60 --agent codex --fault-profile openai_usage_limit_reached`   | Codex CLI  | Harness-limited retry    | The fault landed on Codex's `GET /v1/responses` websocket probe, so this does not validate parsed POST error handling. |

## Subscription Authentication Inventory (2026-05-21)

The API-key probes above are not sufficient evidence for subscription-limit recovery. Subscription
requests often use different endpoints, headers, token lifecycles, and quota semantics. Current
classification:

| Agent family        | Subscription auth path                                                                                                                                         | Current clarity                                                                                                                                                                                                                                    | AH consequence                                                                                                                                                        |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code         | Claude Code OAuth bearer on Anthropic with Claude Code beta/version headers.                                                                                   | Clear enough to use: AH can refresh/project Claude OAuth credentials and pass them as a bearer (`ANTHROPIC_AUTH_TOKEN`). The managed `apiKeyHelper` is NOT usable for them — it supplies an API key.                                               | Use the bearer projection for launch; credential switching goes through proxy-side auth.                                                                              |
| Codex CLI           | ChatGPT login bearer to `https://chatgpt.com/backend-api/codex/responses` with optional account header.                                                        | Clear enough for proxy-side switching when stored credentials carry native `auth_mode=chatgpt` / `chatgptAuthTokens` tokens.                                                                                                                       | Do not switch to OpenAI API keys for subscription faults. Use another ChatGPT subscription credential or the ChatGPT-backend proxy-auth path.                         |
| Gemini CLI          | Sign in with Google / Gemini Code Assist OAuth, using `cloudcode-pa.googleapis.com/v1internal` Code Assist methods; some users require a Google Cloud project. | Clear enough to identify the installed-source path, but not clear enough for proxy exchange in AH. The current implementation intentionally extracts only API keys.                                                                                | Treat Gemini subscription/OAuth faults as fail-closed for switching until AH can parse/exchange the cached OAuth/ADC credential and verify the Code Assist wire path. |
| Cursor Agent        | Browser login or OAuth token exchange against `api2.cursor.sh`; API key is a separate mode.                                                                    | Closed source; the bearer shape is known only from fixed-version transparent capture and sandbox documentation. AH now extracts stored `accessToken` values as opaque `BearerToken` credentials, not API keys or Claude/Codex `OAuthSubscription`. | Use fixed-version proxy impersonation only after version/capture checks. Do not rely on rewriting `auth.json` during a running request.                               |
| GitHub Copilot CLI  | GitHub OAuth/PAT bearer used for GitHub-hosted Copilot endpoints; bring-your-own-key provider vars bypass this path.                                           | Public auth order is documented, but model-service wire behavior is fixed-version reverse engineered. AH extracts `copilot_tokens` from stored Copilot config as opaque `BearerToken` credentials.                                                 | Keep subscription recovery on GitHub/Copilot bearer accounts. Never use `COPILOT_PROVIDER_*` to validate subscription-limit behavior.                                 |
| Qwen Code           | No AH-supported subscription path in the studied OpenAI-compatible mode.                                                                                       | API-key/provider path only.                                                                                                                                                                                                                        | Proxy-side API-key switching is useful for bring-your-own-key provider mode, not subscription-limit recovery.                                                         |
| OpenCode and Goose  | No AH-supported subscription path in the currently implemented provider-native modes.                                                                          | API-key/provider path only. Some providers may have OAuth, but AH has not implemented those provider-specific exchanges.                                                                                                                           | Filter alternates by provider/auth/billing shape and keep subscription-looking faults fail-closed unless a provider OAuth protocol is implemented.                    |
| Amp, Windsurf, etc. | Unknown or not safely harnessed.                                                                                                                               | Unclassified.                                                                                                                                                                                                                                      | Fail closed until a pinned launcher, transparent capture sentinel, and auth-path probe exist.                                                                         |

OpenAI's current Codex documentation says Codex is included with ChatGPT plans and can authenticate
with a ChatGPT account or API key. OpenAI's Codex agent-loop article distinguishes the endpoints:
ChatGPT login uses `chatgpt.com/backend-api/codex/responses`, while API-key auth uses
`api.openai.com/v1/responses`. Gemini's current docs recommend Sign in with Google for individual
Google accounts and paid Google AI Pro/Ultra users, while API keys are a separate AI Studio path.
GitHub's Copilot CLI docs state that `COPILOT_PROVIDER_BASE_URL` / `COPILOT_PROVIDER_API_KEY`
force bring-your-own-key model routing regardless of GitHub authentication status. These official
docs are the reason AH treats subscription and API-key probes as separate evidence classes.

2026-05-21 product translation:

- Codex ChatGPT and Claude Code OAuth credentials can be represented as AH subscription credentials
  today. Codex must be handled in the proxy because the running process caches the ChatGPT bearer.
  Claude can use the helper path, but the proxy must still tolerate one stale helper retry.
- Cursor and Copilot are closed-source bearer protocols. AH can switch stored subscription bearer
  accounts in the proxy only when the installed version still matches the fixed-version
  impersonation profile. Cursor API keys and Cursor access tokens are deliberately separate auth
  modes so subscription-limit recovery cannot drift into metered API-key usage. These credentials
  use AH's opaque `BearerToken` auth mode: they keep Cursor/GitHub routes and do not enter the
  Codex/Claude `OAuthSubscription` endpoint-transform path.
- Gemini Code Assist OAuth is source-identified but fail-closed. The installed `0.41.2` bundle
  uses Google OAuth and Code Assist endpoints, while AH's proxy currently only knows the metered
  Gemini API-key header path. Returning a synthetic retry-inducing fault after rewriting
  `~/.gemini/oauth_creds.json` is not expected to switch accounts in an active process.

Codex command:

```bash
just probe-agent-credential-reload codex 60
```

Claude command:

```bash
just probe-agent-credential-reload claude 80
```

Qwen command:

```bash
just probe-agent-credential-reload qwen 60
```

Gemini command:

```bash
just probe-agent-credential-reload gemini 80
```

OpenCode command:

```bash
just probe-agent-credential-reload opencode 90
```

Goose command:

```bash
just probe-agent-credential-reload goose 90
```

Cursor command:

```bash
just probe-agent-credential-reload cursor 90
```

GitHub Copilot CLI command:

```bash
just probe-agent-credential-reload copilot 60
```

The Codex result means AH should not rely on rewriting `CODEX_HOME/auth.json` and returning a
synthetic retryable fault for in-flight account switching. For Codex API-key mode, proxy-side auth
switching is the reliable path.

### Claude Code's `apiKeyHelper` is API-key only

Claude's result looked more nuanced and was re-examined on 2026-09-25. Official settings do support
`apiKeyHelper`, and `CLAUDE_CODE_API_KEY_HELPER_TTL_MS` controls how often the helper is re-run. With
the TTL forced to zero, Claude Code `2.1.137` did eventually pick up a rewritten helper backing file
during a retry sequence, though it sent one retry with the stale value first.

That experiment measured the wrong thing. `apiKeyHelper` supplies an Anthropic **API key**, which
Claude Code sends as `x-api-key`. Agent Harbor only ever projects claude.ai subscription OAuth
credentials, so the helper was being fed a bearer token; the observation that the file was re-read
says nothing about whether the resulting request authenticated. On Claude Code `2.1.272` it plainly
does not: the request is rejected with `401 API key is invalid`, and the launch warns that "another
auth source is set and takes precedence over your claude.ai login".

So this is not a version regression to re-validate — it is a category error, and the dynamic-helper
strategy is withdrawn for AH-projected credentials. Subscription credentials are passed as
`ANTHROPIC_AUTH_TOKEN` (bearer), and credential switching for Claude uses proxy-side auth like the
other closed-source agents.

Any future dynamic-reread claim, for any agent, must be evidenced by a request that **authenticates**
after the switch. A probe showing only that the agent re-read a file is insufficient.

Qwen's result means AH should not rely on rewriting `~/.qwen/settings.json` during a running OpenAI
compatible request. The installed `0.15.6` binary appears to materialize the API key before the retry
loop. Proxy-side auth switching is the reliable path for Qwen API-key mode.

Gemini API-key mode is environment-backed, not file-backed. The probe cannot make a running process
re-read an environment variable by rewriting a file; it instead proves the production Gemini
transport path and shows that the retry used the same process credential. AH should treat Gemini
API-key credentials as proxy-auth-only for in-flight switching.

OpenCode `1.14.35` accepted an isolated native `auth.json` file once the model/provider fixture was
release-matched. Rewriting that file after the first intercepted request did not affect the retry.
This confirms that even though OpenCode source can read auth JSON during provider setup, an in-flight
request retry is already using materialized provider auth.

Goose `1.28.0` accepted an isolated file-backed secret store with `GOOSE_DISABLE_KEYRING=1`.
Rewriting `secrets.yaml` after the first intercepted OpenAI request did not affect the retries.
Treat the provider secret as materialized for the active Goose run.

Cursor Agent `2026.04.08-a41fba1` accepted an isolated native auth file at
`~/.config/cursor/auth.json` when seeded with JWT-shaped access and refresh tokens. On 2026-05-20,
the transparent MITM probe routed `api2.cursor.sh` through the Node connect shim, rewrote
`auth.json` after the first intercepted `POST /agent.v1.AgentService/RunSSE`, returned HTTP 500,
and observed a retry to `RunSSE`. The retry still carried the original bearer fingerprint. Treat
Cursor's file-backed access token as materialized for the active run.

GitHub Copilot CLI `1.0.40` was probed with a fake GitHub token exposed through a
`GITHUB_ASKPASS` helper reading an isolated file under `~/.copilot`. GitHub's current Copilot CLI
authentication docs say environment tokens are preferred over stored OAuth/keychain credentials,
and that bring-your-own-key provider variables bypass GitHub-hosted model routing. The probe
therefore used the normal GitHub/Copilot hostnames rather than `COPILOT_PROVIDER_BASE_URL`. On
2026-05-20, the
transparent MITM probe routed `api.github.com`, `api.individual.githubcopilot.com`, and
`telemetry.individual.githubcopilot.com`, rewrote the helper backing file after the first
intercepted `GET /models`, and returned HTTP 500 with a GitHub-like `x-github-request-id` header.
Copilot retried `GET /models`, but the retry still carried the original bearer fingerprint. Treat
the askpass/env token as materialized for the active run.

The same experiment also found a fault-shape guardrail: when the synthetic HTTP 500 lacked a
GitHub-like request ID, Copilot halted with a proxy/firewall-origin error instead of retrying.
Full model-request fault injection is still pending because the installed binary's LLM POST path
uses a transport/body pattern the current transparent probe did not complete before timeout.

## Current AH Credential-Switching Implementation Findings

The current AH codebase has three credential layers that matter for a real production fault.

### Productization Update (2026-05-21)

The first productized slice has landed:

- Claude stored-account launches now project the selected stored credential path through
  `AH_CLAUDE_CREDENTIALS_JSON_FILE`.
- `ah-agents` passes the projected Claude subscription credential as an `ANTHROPIC_AUTH_TOKEN` bearer (the managed `apiKeyHelper` was removed on 2026-09-25: it supplies an API key, not a bearer),
  writes the current token to `.claude/agent-harbor-auth-token`, points `settings.json` at
  `.claude/agent-harbor-auth-helper.sh`, and sets `CLAUDE_CODE_API_KEY_HELPER_TTL_MS=0` unless the
  operator explicitly overrides it. `AH_CLAUDE_DYNAMIC_CREDENTIAL_HELPER=0` disables this dynamic
  helper path and falls back to the one-shot `ANTHROPIC_AUTH_TOKEN` projection.
- `AgentSoftware::credential_switching_capability()` now records the runtime switching strategy,
  proxy auth scheme, reload behavior, verified version, evidence date, and whether fixed-version
  impersonation is required.
- `ah-cli` proxy-session preparation now has stored-credential extraction for Goose and routes
  Qwen through the studied OpenAI-compatible bearer path instead of the generic OpenRouter fallback.
- As of 2026-05-21, OpenCode and Goose proxy-session preparation derives the provider from stored
  credential shape and supports OpenAI/OpenRouter bearer, Anthropic `x-api-key`, and Google
  `x-goog-api-key` API-key switching. Alternates whose provider/auth shape differs from the primary
  credential are skipped instead of mixed into the same retry pool.
- As of 2026-05-21, proxy-session alternate selection also requires the same credential auth mode.
  This prevents a subscription-backed Claude/Codex session from silently falling back to a metered
  API key when recovering from a subscription-limit or auth fault.
- As of 2026-05-21, AH split opaque bearer credentials from `OAuthSubscription`. Cursor login
  tokens and Copilot stored tokens now use `BearerToken` so proxy-side switching preserves the
  provider-native Cursor/GitHub route instead of accidentally selecting Codex ChatGPT or Claude Code
  subscription handling.
- As of 2026-05-21, Codex stored-account extraction accepts Codex's native `auth_mode=chatgpt` and
  `auth_mode=chatgptAuthTokens` subscription records as well as AH's older internal
  `oauth_subscription` spelling.
- Regression tests cover Claude helper projection, settings merge behavior, stored Claude account
  projection, provider-specific proxy header construction for Qwen, OpenCode, Goose, and Gemini,
  subscription-vs-API-key alternate filtering, and proxy-side transient retry for HTTP 505.
- As of 2026-05-22, stored-account projection is no longer a blind registry-to-home overwrite.
  AH-managed native credential files are preserved and re-imported when they are newer than the
  registry copy for the same projected account and still match the same provider/auth shape. The
  proxy also reloads the primary account's AH-managed native credential path before switching to
  alternates, so agent-side token refreshes can recover a credential fault without waiting for a
  separate background import.

This does not yet mean transparent MITM can handle every real production credential fault entirely
inside the raw TLS proxy. The new Claude helper gives the running Claude process a documented
dynamic credential source, and the explicit LLM API proxy path already has proxy-side retry/switch
logic. The remaining product work is to connect transparent-MITM production fault classification to
the same account-health and retry/switch policy.

### Session-Start Selection

`ah-cli` resolves stored accounts before launching an agent. Resolution uses explicit `--account`,
task/config defaults, active accounts for the agent, and then the configured selection strategy.
Round-robin and highest-limit selection are implemented at session start, using cached
`ah-credentials` telemetry.

This means AH can already choose a good initial account for a session. It does not yet mean AH can
switch a running process after a production quota fault.

### Agent HOME Projection

`build_agent_config()` materializes a selected stored account into the AH-managed agent HOME before
launch. The home is persistent AH state, not a per-session throwaway directory. This is deliberate:
subscription token refreshes happen through the third-party agent's native credential file, and
discarding that file at session end can resurrect an expired registry token on the next launch.

| Agent/account path                     | Current projection behavior                                                                                                                                                                                                                                                                                             | On-the-fly implication                                                                                                                              |
| -------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude stored account                  | Imports fresher attributable host credentials, projects the selected account to `$HOME/.claude/.credentials.json`, records a projection marker, and preserves newer same-account home credentials. The credential is served as an `ANTHROPIC_AUTH_TOKEN` bearer (the AH-managed `apiKeyHelper` was removed 2026-09-25). | Switching goes through proxy-side auth: the withdrawn helper served an API key, which a projected OAuth credential can never satisfy.               |
| Codex stored account                   | Imports fresher attributable host credentials, projects the selected account to `$HOME/.codex/auth.json`, records a projection marker, and re-imports newer same-account home credentials before launch.                                                                                                                | Static for the running process, but native token refreshes survive into the next session and are visible to the proxy on credential faults.         |
| Cursor stored account                  | Imports fresher attributable host credentials, projects the selected account to `$HOME/.cursor/credentials.json`, records a projection marker, and re-imports newer same-account home credentials before launch.                                                                                                        | Static for the running process; fixed-version proxy impersonation should read refreshed home credentials before rotating.                           |
| Grok stored account                    | Imports fresher attributable host credentials from `$GROK_HOME/auth.json` or `~/.grok/auth.json`, projects selected OAuth/session accounts to `$HOME/.grok/auth.json`, launches stored API-key accounts with `XAI_API_KEY`, and records a projection marker.                                                            | Active-run file reread is cached in Grok `0.2.73`; proxy-side auth switching reads stored API-key/OAuth shapes and preserves billing compatibility. |
| Other stored accounts                  | Projects registry JSON under `$HOME/.credentials/<agent>.json`, with the same marker and freshness rules.                                                                                                                                                                                                               | Only useful if that agent actually reads this generic path; proxy-side auth remains the reliable active-run path.                                   |
| Claude ambient fallback                | Symlinks/copies real-home Claude credential files into session HOME and refreshes expired OAuth before launch.                                                                                                                                                                                                          | Better for token refresh, but not a general registry-account switch.                                                                                |
| Codex/OpenCode/Gemini ambient fallback | Copies current real-home files into session HOME.                                                                                                                                                                                                                                                                       | Static copy for the running process.                                                                                                                |

Therefore dynamic credential-file switching needs a session credential projector per supported
agent. Claude's projector passes a bearer token from the projected credential file; other agents still
require proxy-side auth unless a future probe proves safe reread behavior. Updating
`ah-credentials` registry files alone is not enough because running agents generally do not watch
the registry.

Projection markers matter for multi-account safety. If a persistent home was last projected for a
different account, the next launch projects the requested registry credential instead of treating
that home credential as fresh data for the wrong account. If the marker is missing and multiple
active accounts exist for the agent, AH prefers the registry copy until the home has been marked by
a launch under the new projection scheme.

Host-home imports use the same safety principle. A host credential refreshed outside AH is imported
into the selected AH account only when explicit account identity, aliases, or lack of multi-account
ambiguity make the attribution safe. Otherwise it must not replace the selected account; future work
should persist those payloads as pending candidate credentials that can be verified or explicitly
enabled without losing the original host credential material.

Native session cleanup is deliberately allowlisted by agent/version evidence. Claude Code, Codex,
Goose, and OpenCode have documented session artifact locations in AH's session watchers, so those
locations are where cleanup looks after supervised runs. Agents without a known redundant transcript
path keep their managed-home state until a future probe identifies which files are safe to remove.

The managed home is shared by every session of the agent family, so cleanup removes one native
session at a time, never a whole tree. A native session is removed only when no AH session can
resume it: the AH session it belongs to has a status that ends its work (`completed`, `failed`,
`cancelled`, `finished`, `reclaimed`; [Glossary § Terminal Status](../Glossary.md)), and no runner
replacement or rollback of that session holds it. The native session of a `Dormant` session
(`stopped`, `interrupted`, parked) is kept, whichever session's run triggered the cleanup.

### LLM API Proxy Switching

Implemented in this branch:

- `ExtendedProviderDefinition` and `CredentialSet` model alternate credentials.
- `SessionConfig` stores `alternate_credentials`, `credential_state`, and `auto_switch_enabled`.
- `classify_error()` classifies 401/403/429 as credential-switch candidates and 500/502/503/504/505
  and Anthropic-style 529 as transient.
- `/prepare-session` accepts `ExtendedProviderDefinition`, including `alternate_credentials`, and
  stores `auto_switch_enabled`.
- `handle_live_request()` sends credential-switch-enabled sessions through a retry loop. On a
  transient provider error, the proxy performs bounded same-credential retries before involving the
  local agent. On a credential-classified provider error, the proxy advances the session credential
  state, updates the active provider headers for subsequent requests, and retries upstream without
  returning the terminal credential fault to the local agent.
- `AgentStartArgs::prepare_proxy_session()` uses the launch's `ResolvedCredentials` account as the
  primary proxy credential and sends compatible active accounts for the same agent as alternates.
  Compatible means the same provider/auth shape and the same billing mode; subscription credentials
  must not be mixed with metered API-key alternates unless an explicit product policy opts into that
  cost change. Ambient fallback still uses the agent's normal credential discovery and does not add
  registry alternates.
- Regression tests cover session preparation, live primary-429-to-alternate-success switching,
  persistence of the switched credential on the next request, same-credential retry for HTTP 505,
  exhausted-alternate error reporting, provider-specific stored-credential header extraction, and
  subscription-vs-metered alternate filtering.

Current limitations:

- Fault classification is still mostly status/body substring based. Production handling should add
  provider-specific structured parsers before using this as the sole policy engine.
- Alternate extraction is reliable for the stored formats currently handled in `ah-cli` (notably
  Claude OAuth/API keys, Codex API/subscription tokens, Gemini API keys, Qwen OpenAI-compatible API
  keys, and provider-native OpenCode/Goose API-key records for OpenAI/OpenRouter, Anthropic, and
  Google). OAuth formats that require provider token exchange are not yet proxy-exchange-capable.
- API-key switching is not a substitute for subscription-limit recovery. For Claude, Codex, Cursor,
  and Copilot subscription paths, AH should prefer another subscription credential or the
  fixed-version subscription impersonation path. Metered API-key fallback requires explicit user or
  operator policy.
- Dynamic credential-file rewriting is implemented only for Claude's AH-managed helper. Other
  closed-source agents still require proxy-side auth or fixed-version impersonation.

## Handling a Real Production Credential Fault

When the transparent MITM observes a real production server fault, AH should not immediately forward
terminal credential faults to the local agent. The safe handling path is:

1. Buffer the upstream response until AH can classify the status, headers, and provider error body.
2. Convert the provider-specific fault into a normalized runtime credential event:
   `temporary_rate_limit`, `subscription_limit`, `auth_failed`, `server_error`,
   `context_or_request_error`, or `policy_error`.
3. Record the raw provider status, request ID, reset time, and redacted account fingerprint in the
   `LlmRequest`/AHR metadata.
4. Update the selected account's credential health. Temporary account exhaustion should make that
   account ineligible until the provider reset timestamp; permanent auth failure should mark it
   expired or errored.
5. Reload the selected account's native credential file from AH's managed agent home. If it is a
   refreshed same-account credential with the same provider/auth/billing shape, re-import it and
   retry with that credential before rotating accounts.
6. Select a healthy alternate account for the same agent/provider/model entitlement.
7. Choose the recovery mechanism:
   - Proxy-auth path: rebuild auth in the proxy and retry upstream before any response reaches the
     local agent.
   - Dynamic reread path: atomically update the running session credential file, then return an
     agent-specific retry-triggering synthetic fault.
8. Emit a credential-switch event with from/to account labels, redacted credential fingerprints,
   trigger status/code, retry count, and final outcome.

The proxy-auth path is the more reliable default because it does not depend on whether the agent
rereads credentials between retries. The dynamic reread path should be enabled only for an
agent/version after fault experiments prove that the next retry reads the updated session credential
file rather than reusing an in-memory token or environment variable.

### Required AH Implementation Work

To make real production faults recoverable, AH still needs:

- Runtime fault classification shared by transparent MITM and explicit proxy modes. It should use
  provider-specific structured error parsers, not status codes alone.
- A credential-health update API in `ah-credentials` for runtime faults, separate from on-demand
  health checks.
- Additional session credential projectors only for agent/version pairs that prove dynamic reread
  behavior. Claude has the first helper-backed projector; the remaining active agents should stay
  proxy-auth-first.
- Transparent-MITM integration that converts captured production faults into the same retry/switch
  policy used by explicit proxy sessions, including account health updates and redacted telemetry.
- Agent/version-specific dynamic-reread experiments to decide when a synthetic retry-triggering
  fault can safely be used after rewriting local credentials.

## Fault Taxonomy

| Fault class                     | Typical wire shape                                                        | AH policy                                                                  |
| ------------------------------- | ------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| Temporary rate limit            | 429 with short `Retry-After`, provider retry info, or transient throttle  | Prefer retry-triggering translation or proxy-side retry.                   |
| Subscription or quota exhausted | `usage_limit_reached`, weekly/monthly/session limit, daily quota, credits | Mark credential unhealthy until reset; do not ask the same agent to retry. |
| Server or transport failure     | 500, 502, 503, 504, 505, 529, timeout, reset, dropped SSE                 | Retry with bounded backoff; may translate halting server shapes.           |
| Authentication failure          | 401, 403, revoked token, expired API key, disabled organization           | Switch credentials if available; otherwise halt with a typed error.        |
| Request, context, policy error  | 400, 413, context length, safety refusal, invalid model/tool schema       | Do not convert to retry; these require prompt, model, or config changes.   |

## Agent Matrix

| Agent              | Evidence                                                                       | Faults that trigger retry                                                                                                                                                                                  | Faults that halt                                                                                                                                                                      | Credential behavior                                                                                                                                                                                                                                                                                                                 | Recommended AH strategy                                                                                                                                                                |
| ------------------ | ------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Amp Code           | Documentation-backed; package-inspected; local package blocker                 | Not classified. The package contains generic fetch/SSE retry helpers, but no transparent fault run has verified the Amp model path.                                                                        | Not classified. Usage, credit, subscription, and auth faults should be treated as terminal until black-box proof says otherwise.                                                      | Official docs describe `AMP_API_KEY`, `AMP_SETTINGS_FILE`, and settings storage; package inspection shows env-key ingestion, but the installed `amp` is wrong.                                                                                                                                                                      | Fail closed until a pinned `@ampcode/cli` launcher exists. Prefer proxy-side auth unless a transparent run proves dynamic reread before retry.                                         |
| Claude Code        | Documentation-backed; transparent MITM experiment; source closed               | Server errors, overload, timeouts, temporary 429 throttles, dropped connections are documented as retried up to 10 times.                                                                                  | Usage/session/weekly limits, credit balance, auth errors, request/context errors.                                                                                                     | AH launches stored/projected Claude credentials as an `ANTHROPIC_AUTH_TOKEN` bearer. The earlier managed `apiKeyHelper` (zero TTL) was removed on 2026-09-25: it served an Anthropic API key, so a projected OAuth credential could not authenticate through it; the `2.1.137` probe had only shown the backing file being re-read. | Use the helper-backed dynamic path for Claude, with proxy-side auth as fallback. The proxy should tolerate one stale retry or retry upstream until a fresh-helper request is observed. |
| Codex CLI          | Source-backed; installed-binary experiment                                     | Stream/network errors, HTTP 500, most unexpected statuses including 505, selected retryable SSE failures.                                                                                                  | 429 `usage_limit_reached`, 429 `usage_not_included`, unknown HTTP 429 after lower retries, quota/context/policy errors, `server_is_overloaded`.                                       | Installed `0.130.0` cached both API-key auth and ChatGPT subscription bearer auth across transparent-MITM retries after `$CODEX_HOME/auth.json` was rewritten.                                                                                                                                                                      | Prefer proxy-side auth and retry. If a synthetic client retry is needed, avoid Codex `server_is_overloaded`; use a known retryable transport/server shape.                             |
| Goose              | Source-backed; transparent MITM experiment                                     | 429, 5xx including 505, network errors, and provider-specific request failures under the default retry config.                                                                                             | 402 credits exhausted, context length, auth after one failed refresh attempt, unsupported operation.                                                                                  | Installed `1.28.0` cached the OpenAI API key loaded from `secrets.yaml` across retries. AH now treats stored OpenAI/OpenRouter, Anthropic, and Google API keys as provider-native proxy credentials.                                                                                                                                | Proxy-side auth switching for API-key providers, filtered to the active provider shape. Let provider token refresh run for supported OAuth providers, but track failures.              |
| Groq Code CLI      | Source-backed; documentation-backed; fail-closed probe target                  | The Groq TypeScript SDK retries connection errors, 408, 409, 429, and >=500 twice by default before surfacing an error.                                                                                    | 401 is terminal in the agent wrapper; other surfaced errors block on an interactive retry prompt or are added to context if no callback exists.                                       | Source initializes one `Groq` client from `GROQ_API_KEY` or `~/.groq/local-settings.json`; rewrites are not reread during active retries.                                                                                                                                                                                           | Proxy-side auth switching. Do not rely on rewriting `.groq/local-settings.json` or environment variables after the first request.                                                      |
| Grok Build         | Agent spec-backed; transparent MITM integration; active reload probe completed | Generic OpenAI-compatible 429/5xx faults on `/v1/responses` or `/v1/chat/completions` are retry/fault matrix inputs; `just probe-agent-credential-reload grok 90` verified credential reuse after rewrite. | Auth failures, invalid model/tool schema, and subscription/quota terminal bodies should halt unless an installed-binary probe proves retry behavior for that exact body shape.        | AH imports and projects `$GROK_HOME/auth.json`. `api_key`, `XAI_API_KEY`, and `GROK_CODE_XAI_API_KEY` are metered xAI API-key mode; `key`/`access_token` from `auth.x.ai` entries are OAuth/subscription bearer mode. Installed Grok `0.2.73` cached the OAuth bearer across post-fault retries after `auth.json` rewrite.          | Use proxy-side auth switching for in-flight failures. Route both `cli-chat-proxy.grok.com` and `api.x.ai`; do not rely on file rewrites during an active retry.                        |
| OpenHands          | Source-backed; documentation-backed; binary/probe unavailable locally          | `openhands-sdk` retries LiteLLM connection errors, rate-limit errors, service-unavailable errors, timeouts, internal server errors, and empty responses.                                                   | Auth/permission errors, bad requests, terminal context errors without condenser recovery, and exhausted retry budget propagate as conversation errors.                                | The active `LLM` object holds a `SecretStr` API key; settings-file rewrites do not mutate active retries. Native `switch_llm` can install a new LLM by `usage_id`.                                                                                                                                                                  | Use proxy-side auth for transparent production faults. For OpenHands-aware integration, call the native profile/`switch_llm` control path rather than rewriting files.                 |
| OpenCode           | Source-backed; installed-binary experiment; transparent MITM                   | Upstream `dev` source says non-quota 429, 500+, 503, 504, 529, and retryable provider-internal failures retry; installed `1.14.35` continuously retried 500 and tested 429 shapes.                         | Upstream `dev` source says 401, 403, quota/insufficient-quota 429, common invalid-request 4xx, content policy, and transport errors halt; not fully verified for installed `1.14.35`. | Installed `1.14.35` cached the OpenAI bearer loaded from `auth.json` across an in-flight retry. AH now recognizes stored OpenAI, Anthropic, and Google API-key shapes for proxy-side auth.                                                                                                                                          | Treat OpenCode as release-specific, but use provider-native proxy-side auth for in-flight credential failures and do not mix alternates across provider shapes.                        |
| Gemini CLI         | Source-backed; installed-binary experiment; transparent MITM                   | 429, 499, 5xx including 505, retryable quota errors, short retry-info delays, selected network errors; generic quota-shaped 429 retried in the installed binary.                                           | Daily quota `QuotaFailure`, Cloud Code `QUOTA_EXHAUSTED`, insufficient credits, long retry delays, validation required, 400, model-not-found without fallback, auth failures.         | API-key mode uses process environment credentials; the installed binary retried with the same `x-goog-api-key` fingerprint.                                                                                                                                                                                                         | Proxy-side auth switching for API-key mode. For OAuth/ADC, prefer proxy-side account selection unless a dynamic reread test proves otherwise.                                          |
| Cursor Agent       | Transparent MITM experiment; installed bundle inspection; source closed        | HTTP 500 on `RunSSE`, generic HTTP 429, and generic HTTP 505 triggered retries in installed `2026.04.08-a41fba1`.                                                                                          | Subscription/quota-shaped 429s and 401/403 auth failures are not yet classified.                                                                                                      | Installed `2026.04.08-a41fba1` cached the bearer token loaded from `~/.config/cursor/auth.json` across the retry.                                                                                                                                                                                                                   | Use proxy-side auth switching for in-flight credential faults. Do not rely on rewriting Cursor auth files during an active request.                                                    |
| GitHub Copilot CLI | Documentation-backed; installed-bundle inspection; transparent MITM experiment | GitHub-originated HTTP 500 on `GET /models` triggered a retry in installed `1.0.40`; generic HTTP 429 and 505 baseline rows also retried once before timeout.                                              | Synthetic 500 responses that do not look GitHub-originated halt as proxy/firewall errors. Auth, quota, and model POST fault paths are still pending.                                  | Installed `1.0.40` cached the token loaded through `GITHUB_ASKPASS` across the `/models` retry.                                                                                                                                                                                                                                     | Use proxy-side auth switching for active runs. If AH must ask Copilot to retry, synthesize GitHub-like server faults only after capture validation.                                    |
| Crush              | Source-backed; transparent capture blocker                                     | The `fantasy` provider layer reports 408, 409, 429, and 5xx as retryable; Crush wires provider retry callbacks.                                                                                            | 401 triggers one credential refresh/re-resolve path and rerun; terminal auth after that, payment/credit failures, and non-retryable provider errors halt.                             | Source re-resolves `$` API-key templates only after 401, not for ordinary 429/5xx retries. Transparent experiment is blocked.                                                                                                                                                                                                       | Do not run transparent Crush probes through the current LD_PRELOAD raw TLS path. Use proxy-side auth once network-level capture exists for Go binaries.                                |
| Windsurf           | Documentation-backed; installed-bundle inspection; fail-closed probe target    | Not classified for Cascade/model faults. The local bundle includes generic SSE reconnect and selected fetch retry helpers, but they are not proven on the model path.                                      | Not classified. Auth/login failures and quota/plan limits should be treated as terminal until a UI or extension-host experiment proves otherwise.                                     | The extension stores sessions in VS Code secret storage and caches an API key for the bundled agent; secret-change handlers exist, but in-flight reread is unproven.                                                                                                                                                                | Use proxy-side auth for local production traffic. Do not assume on-disk or secret-store rewrites affect active Cascade requests until an automated harness proves it.                  |
| Qwen Code          | Documentation-backed; transparent MITM experiment                              | The installed binary retried HTTP 500 four times in OpenAI-compatible mode. Public settings docs describe indefinite retries for transient 429/529 when enabled.                                           | Auth failures such as the default DashScope 401 halt. Other terminal classes need a broader fault matrix.                                                                             | Installed `0.15.6` cached the API key materialized from `~/.qwen/settings.json` across HTTP 500 retries.                                                                                                                                                                                                                            | Proxy-side auth switching for API-key mode. Do not rely on rewriting Qwen settings during a running request.                                                                           |

## Agent Details

### Amp Code

The AH adapter in `crates/ah-agents/src/amp.rs` targets Sourcegraph/Amp Code, not the unrelated
`amp.rs` terminal editor. Official Amp Code documentation checked on 2026-05-20 says execute mode is
`amp -x`/`amp --execute`, `--stream-json`, non-interactive environments can set `AMP_API_KEY`, user
settings default to `~/.config/amp/settings.json`, and credentials are stored at
`~/.local/share/amp/secrets.json` on Linux/macOS:
<https://ampcode.com/manual> and <https://ampcode.com/security>. The CLI also exposes
`AMP_SETTINGS_FILE` for custom settings-file selection.

The installed package is currently wrong for this research. On 2026-05-20, `command -v amp` resolved to
`/nix/store/6j71sp54r4bmh0ix4yvan2ka7v7jn2h9-amp-0.7.1/bin/amp`, `nix eval` reported the package
homepage as <https://amp.rs>, and launching it showed `Amp v0.7.1` with the amp.rs editor TUI. That
binary does not expose Amp Code's documented `--execute` or `AMP_API_KEY` behavior, so any fault
experiment against it would answer the wrong product.

Package inspection on 2026-05-20 found that Amp is now distributed as `@ampcode/cli`, while the
old `@sourcegraph/amp` npm package is a temporary alias. The Amp npm migration notice says the CLI
package now contains a Bun-compiled single-file executable instead of JavaScript sources, and the
old package names are scheduled for removal on 2026-06-15:
<https://ampcode.com/news/npm-package-changes>. The inspected `@ampcode/cli-linux-x64`
`0.0.1779313683-gf89f27` package contained a 113 MB ELF executable. Running that binary under
`steam-run` printed:

```text
0.0.1779313683-gf89f27 (released 2026-05-20T21:48:03.000Z, 27m ago)
```

The packaged executable help confirmed `login`, `usage`, `threads`, `-x`/`--execute`,
`--stream-json`, `AMP_API_KEY`, `AMP_URL`, `AMP_SETTINGS_FILE`, `AMP_LOG_LEVEL`, and
`AMP_LOG_FILE`. String inspection found `Authorization: Bearer`, `API key found in environment
variable, storing...`, settings/secrets paths, and generic fetch/SSE retry helper names. Because the
distribution is a compiled closed binary, those strings do not prove that Amp's model-request path
retries a given 429, quota, subscription, or 5xx response, and they do not prove that credentials
are reread before an in-flight retry.

Required next step: replace the `pkgs.amp` entry in the development tools set with a pinned Amp
Code CLI package or wrapper, then add a transparent credential-reload probe using the documented
execute mode and normal Amp authentication path. Until then, `just probe-agent-credential-reload
amp` fails closed, and Amp Code fault and credential-switching behavior is unclassified.

### Claude Code

Claude Code is closed-source, so its exact retry and credential-loading implementation must be
treated as unknown until black-box tests pass through verified transparent capture.

The official Claude Code error reference says transient server failures, overloads, request
timeouts, temporary 429 throttles, and dropped connections are retried before an error is shown, with
`CLAUDE_CODE_MAX_RETRIES` defaulting to 10. The same page classifies session/weekly limits, credit
balance, authentication failures, request-too-large, prompt-too-long, and policy/request failures as
operator-visible errors rather than transparent retry conditions.

Claude Code session files can contain API error entries and request IDs. A safe scanner should
extract only error envelopes, status codes, request IDs, retry delays, and byte offsets. It must not
copy prompt text, tool output, credentials, or full session content into specs or telemetry by
default.

Required experiment:

1. Verify capture with a sentinel request.
2. Run a temporary 429, 500, 505, and 529 sequence with short retry delays.
3. Swap the selected credential between attempts and check whether the next request uses a different
   redacted auth fingerprint.
4. If the fingerprint is unchanged, classify Claude Code as proxy-auth required for on-the-fly
   account switching.

### Codex CLI

Codex has multiple layers of failure handling. The turn layer retries only `CodexErr` values whose
`is_retryable()` method returns true. `UsageLimitReached`, `UsageNotIncluded`, `QuotaExceeded`,
`RetryLimit`, `ContextWindowExceeded`, `ServerOverloaded`, and policy failures are non-retryable at
that layer.

Important mappings:

- HTTP 500 maps to an internal server error that is retryable at the turn layer.
- HTTP 505 and most other unexpected statuses map to an unexpected-status error that is retryable at
  the turn layer.
- HTTP 429 with `usage_limit_reached` maps to `UsageLimitReached` and halts.
- HTTP 429 with `usage_not_included` maps to `UsageNotIncluded` and halts.
- Other HTTP 429 responses become `RetryLimit` after lower transport handling and halt at the turn
  layer.
- HTTP 503 with `server_is_overloaded` or `slow_down` maps to `ServerOverloaded` and halts at the
  turn layer once surfaced.
- SSE `response.failed` errors can be retryable when they are not one of the explicit quota,
  context, policy, or overloaded categories. Codex can parse short retry delays from selected
  rate-limit messages.

For AH this means Codex should generally be handled through proxy-side authentication and retry.
When AH intentionally needs Codex to retry, it should use a known retryable transport shape such as
connection reset, timeout, HTTP 500, HTTP 505, or a retryable SSE failure. It should not synthesize
Codex `server_is_overloaded` for anti-halting because the surfaced turn error is non-retryable.

The installed-binary credential-reread probe on Codex `0.130.0` first rewrote
`$CODEX_HOME/auth.json` from a primary API key to an alternate API key before returning HTTP 500.
Codex retried repeatedly through both WebSocket-upgrade attempts and HTTP `POST /v1/responses`, but
all attempts used the primary bearer fingerprint.

On 2026-05-21, the same probe was extended to Codex's native ChatGPT subscription mode. The first
attempt used AH's old internal `auth_mode=oauth_subscription` spelling and exited before any
backend request because Codex accepts `apikey`, `chatgpt`, `chatgptAuthTokens`, and
`agentIdentity`. After switching the fixture to native `auth_mode=chatgpt` with `tokens.access_token`
and `tokens.account_id`, the transparent MITM captured 21 requests to `chatgpt.com/backend-api/*`.
The injected HTTP 500 landed on `GET /backend-api/codex/responses`; Codex made 12 post-fault
inference retries, including WebSocket probes and `POST /backend-api/codex/responses`, and all used
the primary ChatGPT bearer fingerprint after the auth file was rewritten. Treat both Codex API-key
credentials and ChatGPT subscription credentials as cached for the running process.

On 2026-05-20, the reusable fault-matrix runner was smoke-tested with
`just probe-agent-fault-matrix 40 --agent codex --fault-status 505`. Codex captured 14 backend
attempts, injected the fault at attempt 2, and made 12 inference attempts after the 505. The retry
signal was therefore positive, while credential switching remained negative: every post-fault
request used the primary bearer fingerprint.

### Goose

Goose has a shared provider retry wrapper. The default retry config allows three retries with
exponential backoff. It retries rate limits, server errors, network errors, and, unless a provider
sets transient-only behavior, generic request failures. Goose extracts retry delays from the
`Retry-After` header and from provider JSON metadata such as `retry_after_seconds`.

Goose also gives providers one credential refresh attempt on authentication errors. The default
provider implementation does not refresh credentials, but some OAuth-backed providers override this.

Important mappings:

- 429 maps to `RateLimitExceeded` and is retryable.
- 500 through 599, including 505, map to `ServerError` and are retryable.
- 402 maps to `CreditsExhausted` and is non-retryable.
- 400 context phrases and 413 map to context-length errors and are non-retryable.
- 401 and 403 map to authentication errors; a provider may get one refresh attempt.

For AH, API-key Goose providers should be classified as proxy-auth switching candidates because the
secret is typically loaded when the provider is constructed. OAuth providers can keep their normal
token refresh behavior, but AH should still own account failover when a quota or subscription limit
is detected.

The installed-binary credential-reread probe on Goose `1.28.0` seeded
`~/.config/goose/secrets.yaml` with an OpenAI API key under an isolated HOME, launched
`goose run --provider openai`, rewrote the secrets file after the first intercepted
`POST /v1/chat/completions`, and returned HTTP 500. Goose retried four times, and every request
carried the primary bearer fingerprint. Treat file-backed Goose API-key credentials as cached for an
active run.

### Groq Code CLI

Groq Code CLI is open-source. The source snapshot studied on 2026-05-20 was
`build-with-groq/groq-code-cli` commit `a303eb4`, package version `1.0.2`. No `groq` binary was
installed in the current development environment, so this finding is source-backed and
documentation-backed but not yet validated through transparent MITM.

The package declares `groq-sdk` `^0.27.0` and exposes the `groq` binary. The official Groq
TypeScript SDK documentation checked on 2026-05-20 says connection errors, 408, 409, 429, and HTTP
500+ responses are automatically retried twice by default. This means HTTP 505 and temporary rate
limits should get SDK-level retry behavior before Groq Code's own error callback sees a failure.

Important mappings:

- 401 is terminal in Groq Code's wrapper. The agent throws an API-key error and tells the user to
  use `/login`; it does not retry or re-read credentials.
- Connection errors, 408, 409, 429, and 5xx including 505 are retried by the Groq SDK before the
  wrapper receives a surfaced exception.
- After the SDK retry budget is exhausted, non-401 failures call Groq Code's `onError` callback.
  An interactive approval can retry the outer loop, but it reuses the already-created Groq client.
- If no `onError` callback is installed, the wrapper appends the failure to the model context and
  continues the loop, again using the same client and API key.

Credential loading is not dynamic for active retries. On the first `chat()` call, Groq Code creates
a client if one is not already present. It checks `GROQ_API_KEY` first, then
`~/.groq/local-settings.json`, and stores the selected key in `this.apiKey` and `new Groq(...)`.
Rewriting `~/.groq/local-settings.json` or changing the parent environment after that point will
not affect in-flight SDK retries or outer-loop retries in the running process.

For AH, Groq Code should use proxy-side authentication switching. A synthetic retryable fault may
make the agent send another request, but that request should be expected to carry the original
materialized API key unless AH rewrites authentication in the proxy. The next practical step is to
add a local Groq Code binary to the dev shell or run a pinned package copy, then add it to
`scripts/probe_agent_credential_reload.py` for black-box transparent validation.

### OpenHands

OpenHands is open-source. The source snapshot studied on 2026-05-20 was
`All-Hands-AI/OpenHands` commit `e069646`, version `1.7.0`. That repository pins
`openhands-sdk==1.22.1` and `openhands-agent-server==1.22.1`; both wheels were installed into
temporary local directories for this source audit. No `openhands` binary was installed in the
development environment, so this finding is source-backed and documentation-backed but not yet
validated through transparent MITM.

Official OpenHands LLM documentation checked on 2026-05-20 says OpenHands uses LiteLLM, exposes
`LLM_API_KEY`, `LLM_NUM_RETRIES`, `LLM_RETRY_MIN_WAIT`, `LLM_RETRY_MAX_WAIT`, and
`LLM_RETRY_MULTIPLIER`, and automatically retries provider rate-limit errors. The pinned SDK source
has broader retry coverage than the docs headline: `LLM_RETRY_EXCEPTIONS` includes LiteLLM
`APIConnectionError`, `RateLimitError`, `ServiceUnavailableError`, timeout, `InternalServerError`,
and `LLMNoResponseError`.

Important mappings:

- Temporary rate limits normally surface as LiteLLM `RateLimitError` and are retried.
- Server failures normally surface as `ServiceUnavailableError`, `InternalServerError`, timeout, or
  connection errors and are retried. HTTP 505 should be treated as retryable when LiteLLM maps it to
  one of those internal/server exception classes, but still needs black-box confirmation.
- Empty or malformed no-choice responses are retried as `LLMNoResponseError`.
- 401/403 errors map to auth/permission failures and are not in the retry exception list.
- Context-window and malformed-history failures route to condenser recovery when the active
  condenser can handle them; otherwise they propagate and halt the conversation.
- After the retry budget is exhausted, provider exceptions are mapped into SDK-typed errors such as
  `LLMRateLimitError`, `LLMServiceUnavailableError`, `LLMAuthenticationError`, or
  `LLMBadRequestError`. The agent catches only function-call validation, malformed history, and
  context-window recovery paths, so ordinary provider failures bubble up as conversation errors.
- If a `FallbackStrategy` is configured, OpenHands can try alternate LLM profiles after transient
  retry exhaustion. That is an explicit profile fallback, not an on-disk credential reread.

Credential loading is not dynamic for transparent file rewrites. The active SDK `LLM` object stores
`api_key` as a `SecretStr`, and each retry pulls from that in-memory object. In OSS app-server mode,
settings persist to `settings.json` under the OpenHands persistence directory, which defaults to
`~/.openhands` unless `OH_PERSISTENCE_DIR` or `FILE_STORE_PATH` is set. Rewriting that file after a
request starts does not mutate the already-running `LLM`.

OpenHands does have a native control-plane switch. The app-server resolves a saved profile, computes
a `usage_id` hash from the full LLM payload including API key, and calls the agent-server
`/api/conversations/{conversation_id}/switch_llm` endpoint. The agent-server then calls
`conversation.switch_llm(llm)`, whose registry is first-write-wins by `usage_id`: if the key is new,
it adds and installs the new `LLM`; if the key already exists, it reuses the cached object. This is
usable for an OpenHands-aware AH integration, but it is not the transparent retry path requested for
production provider faults.

For AH transparent MITM, OpenHands should be treated as proxy-auth switching by default. To switch
OpenHands credentials without proxy-side auth, AH should use the native profile or `switch_llm`
control path and verify a new `usage_id` before allowing the next model request. The next practical
step is a pinned `uvx --from openhands-ai openhands` or Nix-packaged harness with a mandatory
capture sentinel; until that exists, `just probe-agent-credential-reload openhands` fails closed and
is excluded from `probe-agent-credential-reload-all`.

### OpenCode

OpenCode's upstream `dev` LLM request executor retries retryable provider status failures with two
retries after the initial request. It treats non-quota 429 responses and provider-internal errors as
retryable, and it honors `retry-after-ms` and `Retry-After` headers.

Important mappings:

- 429 is retryable unless the response body is classified as quota or insufficient quota.
- 500 and higher, including 505, are retryable.
- 503, 504, and 529 are explicitly retryable.
- 401 and 403 are authentication failures and halt.
- 400, 404, 409, and 422 are invalid-request failures and halt.
- Quota-exceeded 429 responses halt.
- Transport errors are non-retryable in the executor classification.

The installed OpenCode `1.14.35` binary behaved differently from the upstream `dev` source snapshot:
in transparent local-backend experiments it kept retrying HTTP 500, temporary 429, and a first
quota-shaped 429 for the full 45s timeout window. This may mean the installed release has a
different retry layer, the local clone does not match the packaged source, or the synthetic quota
payload did not match OpenCode's installed provider classifier. AH should therefore make OpenCode
fault policy versioned and payload-specific rather than assuming a single global retry budget.

The upstream source reads its auth JSON through `Auth.all()`/`Auth.get()` for each logical LLM run.
That makes OpenCode a candidate for AH's dynamic credential-file switching strategy between logical
runs. However, an internal HTTP retry may reuse a materialized request with already-resolved auth,
and the installed binary now confirms that behavior for an in-flight retry.

The installed-binary credential-reread probe on OpenCode `1.14.35` seeded
`~/.local/share/opencode/auth.json` with an OpenAI API credential, supplied a release-matched
OpenAI model fixture, routed `api.openai.com` through transparent MITM, rewrote `auth.json` after the
first intercepted `POST /v1/responses`, and returned HTTP 500. The retry still carried the primary
bearer fingerprint. AH can use OpenCode auth-file rewrites for later logical runs, but in-flight
credential faults should use proxy-side auth switching.

### Gemini CLI

Gemini CLI wraps Gemini API calls in `retryWithBackoff`, whose default maximum is 10 attempts. It
classifies 429, 499, and 5xx responses as retryable unless quota classification proves the error is
terminal. It also has quota-specific logic for Google error details and retry-info delays.

Important mappings:

- 429 and 499 are retryable when classified as per-minute, short-delay, or generic retryable quota
  errors.
- 500 through 599, including 505, are retryable.
- Cloud Code `RATE_LIMIT_EXCEEDED` is retryable.
- Daily quota `QuotaFailure`, Cloud Code `QUOTA_EXHAUSTED`, insufficient credits, and retry delays
  above the terminal threshold are terminal quota errors.
- A generic Google API 429 carrying `QUOTA_EXHAUSTED` but no terminal-recognized detail can still
  be retried. The installed Gemini CLI `0.41.2` retried such a synthetic payload until the test
  timeout.
- 400 is not retryable.
- Model-not-found and validation-required errors halt unless an explicit fallback handler applies.

Gemini API-key mode loads the API key when the content generator is created or refreshed; it should
not be treated as a guaranteed per-request credential reread. OAuth and ADC flows can refresh tokens
through Google libraries, but token refresh is not the same as switching to another AH-managed
account. AH should therefore prefer proxy-side authentication for arbitrary credential failover.

The installed-binary credential-reread probe on Gemini CLI `0.41.2` ran API-key mode through the
Node connect shim and transparent MITM, returning HTTP 500 for the first
`:streamGenerateContent` request. The retry carried the same `x-goog-api-key` fingerprint. Because
API-key mode is process-environment-backed, AH has no meaningful credential file to rewrite for a
running process; use proxy-side auth switching.

The 2026-05-21 installed-source audit of Gemini CLI `0.41.2` resolved the subscription path enough
to rule out API-key equivalence. `oauth-personal` and ADC auth create a Code Assist content
generator, not the ordinary Gemini API-key client. The bundle posts JSON to
`https://cloudcode-pa.googleapis.com/v1internal:<method>` for `loadCodeAssist`,
`generateContent`, and `streamGenerateContent`, with streaming calls using `alt=sse`.
`CodeAssistServer.requestPost` retries 429, 499, and 5xx responses, while
`requestStreamingPost` disables the local retry wrapper for the SSE generation call. OAuth tokens
are loaded through Gemini's hybrid credential storage / `~/.gemini/oauth_creds.json` fallback and
installed into a memoized Google OAuth client. That is account-token refresh, not AH-managed
account switching: a running process should be expected to reuse the already initialized OAuth
client and Code Assist project/user setup cache until restart or an explicit Gemini auth reset.

AH therefore needs a separate Gemini Code Assist implementation before enabling subscription
failover. That implementation must understand the cached Google credential shape, token refresh,
`oauth2.googleapis.com` / `www.googleapis.com` validation calls, `loadCodeAssist` setup, optional
project selection, and Code Assist quota/error details. Until then, Gemini subscription faults must
surface as a typed fail-closed halt even though Gemini API-key mode can use proxy-side API-key
switching.

### Cursor Agent

Cursor Agent is closed-source, but the installed `2026.04.08-a41fba1` bundle exposes enough local
behavior to guide the first credential-switching decision. The bundled CLI accepts hidden endpoint
flags and an `--http-version 1.1` mode; the probe uses those flags only to keep the native Cursor
production hostname and transport path routed through AH's transparent MITM rather than configuring
a custom LLM provider.

Installed-bundle inspection found a file credential manager that caches loaded access, refresh, and
API-key values in process memory. API-key mode exchanges `CURSOR_API_KEY` for access and refresh
tokens through Cursor's auth endpoint before ordinary requests, so an in-flight credential switch
should not rely on rewriting the original API-key input either.

On 2026-05-20, `just probe-agent-credential-reload cursor 90` seeded
`~/.config/cursor/auth.json` with JWT-shaped access and refresh tokens, routed `api2.cursor.sh`
through the Node connect shim and AH transparent MITM, rewrote `auth.json` after the first
intercepted `POST /agent.v1.AgentService/RunSSE`, and returned HTTP 500. Cursor retried `RunSSE`,
but the retry and later telemetry still carried the original bearer fingerprint. Treat Cursor as
proxy-auth-only for active-run account switching.

On 2026-05-21, AH's stored-account extraction was tightened to match that conclusion: Cursor
`accessToken`, `access_token`, `cursorAuth/accessToken`, and `cursorAuth.accessToken` are treated as
fixed-version Cursor `BearerToken` credentials for proxy impersonation. Cursor `apiKey` remains a
separate API-key auth mode. Alternate accounts are filtered by both provider and auth mode, so a
subscription-limit recovery cannot silently switch from a Cursor login token to a Cursor API key. The
split also prevents Cursor bearer tokens from entering AH's Claude/Codex `OAuthSubscription`
transport, which would rewrite the endpoint instead of preserving Cursor's Connect/SSE route.

Remaining Cursor fault work:

1. Run quota/subscription-shaped 429 payloads once production examples are identified.
2. Run 401/403 auth failure cases and verify whether Cursor refreshes, halts, or retries.
3. Expand beyond the generic 429/505 baseline to Cursor-native error bodies captured from real
   production failures.

### GitHub Copilot CLI

GitHub Copilot CLI is distributed as a packaged binary. The public `github/copilot-cli` repository
contains installation and user-facing documentation, but the installed `1.0.40` implementation was
studied through local help output, the extracted local bundle under `~/.cache/copilot`, and
transparent MITM behavior.

Documentation checked on 2026-05-20:

- GitHub's authentication docs list `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, and `GITHUB_TOKEN` as
  preferred non-interactive token inputs before stored OAuth/keychain credentials:
  <https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/authenticate-copilot-cli>.
- The same page says bring-your-own-key provider variables such as `COPILOT_PROVIDER_BASE_URL` and
  `COPILOT_PROVIDER_API_KEY` route AI model requests to a configured provider regardless of GitHub
  authentication status. Fault experiments for subscription handling should avoid that mode.
- GitHub's Copilot allowlist includes `api.github.com/copilot_internal/*`,
  `*.individual.githubcopilot.com`, and related Copilot service domains:
  <https://docs.github.com/en/copilot/reference/copilot-allowlist-reference>.

Installed-bundle inspection found that non-interactive token login uses the environment-token
precedence above and an askpass fallback. The active auth information is then held in a promise-like
cached auth object used by later Copilot API requests. Some request helpers include retry status
sets containing 500, 502, 503, 504, and 429, but those helpers are not enough to classify every
model, quota, and auth failure path without black-box experiments.

On 2026-05-20, `just probe-agent-credential-reload copilot 60` seeded a fake GitHub token file and
exposed it through `GITHUB_ASKPASS`. The transparent MITM probe used production GitHub/Copilot
hostnames, returned successful bootstrap fixtures, rewrote the askpass backing file when
`GET /models` first arrived, and then returned HTTP 500 with `x-github-request-id: AH-PROBE`.
Copilot retried `GET /models`, but the retry used the original bearer fingerprint. Treat Copilot's
GitHub token as cached for an active run and use proxy-side auth switching for production
credential faults.

On 2026-05-21, AH's proxy credential extraction was extended to accept the native Copilot
`config.json` shape: `last_logged_in_user`, `logged_in_users`, and `copilot_tokens`. Extracted
tokens are opaque `BearerToken` credentials. This is intentionally distinct from
`COPILOT_PROVIDER_API_KEY`, which GitHub documents as bring-your-own-key model routing and is not
evidence for GitHub-hosted subscription-limit behavior.

The probe also showed that Copilot rejects some synthetic faults before retry policy runs: an HTTP
500 without a GitHub-like request ID halted with a proxy/firewall-origin diagnostic. AH should
therefore preserve or synthesize provider-identifying headers when intentionally asking Copilot to
retry. Generic 429 and 505 baseline rows now exist, but broader coverage still needs
subscription/quota 429, 401/403, and the full model POST path once the transparent probe handles
Copilot's current POST transport reliably.

### Crush

Crush is open-source, so its retry and credential-reload paths can be answered partly from source.
The source snapshot studied on 2026-05-20 was `charmbracelet/crush` commit `3250fef354eb`.

Source findings checked on 2026-05-20:

- `ProviderConfig` stores both the resolved API key and an `APIKeyTemplate` field for later
  re-resolution:
  <https://github.com/charmbracelet/crush/blob/3250fef354eb/internal/config/config.go#L90-L103>.
- The config resolver supports `$VAR`, `${VAR}`, defaults, and `$(command)` substitutions:
  <https://github.com/charmbracelet/crush/blob/3250fef354eb/internal/config/resolve.go#L76-L96>.
- Known-provider loading preserves the original API-key template before resolution:
  <https://github.com/charmbracelet/crush/blob/3250fef354eb/internal/config/load.go#L245-L250>.
- The coordinator reruns the model call after an unauthorized error if credential refresh succeeds:
  <https://github.com/charmbracelet/crush/blob/3250fef354eb/internal/agent/coordinator.go#L225-L233>.
- The 401 recovery path refreshes OAuth tokens or re-resolves API-key templates containing `$`:
  <https://github.com/charmbracelet/crush/blob/3250fef354eb/internal/agent/coordinator.go#L1016-L1058>.
- The provider callback logs retries with status code and delay:
  <https://github.com/charmbracelet/crush/blob/3250fef354eb/internal/agent/agent.go#L384-L394>.

The `fantasy` provider package used by Crush documents `ProviderError.IsRetryable()` as true for
unexpected EOF, an explicit `x-should-retry` response header, HTTP 408, HTTP 409, HTTP 429, and any
5xx response: <https://pkg.go.dev/charm.land/fantasy#ProviderError.IsRetryable>. That source shape
means generic server errors, 505, and temporary 429s should be retryable by the provider layer.
Subscription/quota-shaped 429s remain payload-sensitive until black-box experiments prove whether
Crush or the provider SDK maps them to terminal errors before the generic retry predicate runs.

Credential switching has a narrow source-backed dynamic path: if the provider API key is configured
as a shell-expanded template such as `$(cat /path/to/key)`, a 401 can cause Crush to re-resolve that
template, update the in-memory provider config, rebuild models, and rerun the request once. The
same source path is not invoked for ordinary 429 or 5xx retries, so AH should not expect a
server-error retry to pick up rewritten credentials.

The installed binary experiment is currently blocked for safety. On 2026-05-20, installed Crush
`0.65.3` was launched with an isolated `crush.json` using an OpenAI API-key template and
`CRUSH_DISABLE_PROVIDER_AUTO_UPDATE=1`. The current AH raw TLS launcher injected its LD_PRELOAD
connect redirection and CA bundle, but captured zero backend attempts; Crush reached the real
OpenAI endpoint with the fake probe key and halted on a real 401. The `crush` probe target now
fails closed with this explanation, and `just probe-agent-credential-reload-all` intentionally
excludes Crush until AH has network-level transparent capture that works for Go binaries.

For AH, treat Crush as proxy-auth required for server, rate-limit, quota, and subscription faults.
Only consider dynamic credential-file switching for 401/auth-refresh scenarios, only with
shell-template credentials, and only after transparent capture is proven for the exact Crush binary
and provider path.

### Windsurf

Windsurf is source-closed at the agent layer available in the installed editor bundle. Official
Cascade documentation checked on 2026-05-20 describes Cascade as Windsurf's agentic assistant and
documents model selection, code/chat modes, tool calling, queued messages, and plan features:
<https://docs.windsurf.com/windsurf/cascade/cascade>. It does not document a headless
no-cost prompt harness comparable to `codex exec`, `claude -p`, or `amp --execute`.

The installed binary checked on 2026-05-20 was the
`/nix/store/<hash>-windsurf-2.2.17/bin/windsurf` wrapper.
`windsurf --version` reported editor version `1.110.1`, commit
`a65d6c4e1fd335336d7a0b601099811667e184ca`, and `x64`. The command-line help is the VS
Code-family editor interface, not a direct agent prompt interface.

Installed bundle inspection found the relevant local files under
`/nix/store/<hash>-windsurf-2.2.17/lib/windsurf/resources/app`.
`product.json` reports `windsurfVersion` `2.2.17`, `codeiumVersion` `1.48.2`, and the same
`codeiumCommit` as the executable. The bundled extension
`extensions/windsurf/dist/extension.js` contains an `AuthProvider` that stores sessions in VS Code
secret storage keys named `windsurf_auth.sessions` and `windsurf_auth.apiServerUrl`, initializes
cached sessions, listens for secret changes, and restarts the language server when a new session is
observed. The same bundle updates a `MetadataProvider` API key and authenticates the bundled agent
with `_meta` fields containing `api_key` and `api_server_url`.

Those secret-change handlers are useful for AH design, but they do not prove in-flight credential
reread on an active Cascade model request. The bundled code also includes generic SSE reconnect and
selected fetch retry helpers, including retry handling for some 408, 420, 429, and 5xx paths, but
the inspected bundle does not prove that those helpers wrap Cascade model calls or subscription
limit responses.

For AH, Windsurf should be treated as proxy-auth required for local production traffic until a
specific UI or extension-host harness can generate a no-cost captured Cascade request. The reusable
probe target `just probe-agent-credential-reload windsurf` fails closed with this explanation.
Future validation should automate an isolated `--user-data-dir`, install or enable only the
Windsurf extension under test, seed a VS Code secret-store credential, prove capture with a sentinel
request, then switch the secret and return a retry-inducing response.

### Qwen Code

Qwen Code is open-source and supports an OpenAI-compatible mode through `--auth-type openai`,
`--openai-base-url`, and settings under `~/.qwen/settings.json`. Public docs describe
`security.auth.selectedType`, `security.auth.apiKey`, and `security.auth.baseUrl` as settings-file
inputs, and also document transient-capacity retry behavior for selected 429/529 conditions.

The installed Qwen Code `0.15.6` credential-reread probe seeded `~/.qwen/settings.json` with an
OpenAI-compatible API key, routed `api.openai.com` through transparent MITM, rewrote the settings
file after the first `POST /v1/chat/completions`, and returned HTTP 500. Qwen retried the request
four times, but every retry carried the primary bearer fingerprint. This strongly suggests the API
key is materialized before the retry loop and is not reloaded from settings for in-flight retries.

The same probe initially failed to capture when only `--auth-type openai` was supplied because Qwen
used its default DashScope/Alibaba Cloud-compatible base URL and halted with a DashScope 401. The working
probe therefore also passes `--openai-base-url https://api.openai.com/v1`, which keeps the transport
path on a production OpenAI-compatible hostname while still using transparent MITM routing.

For AH, Qwen should use proxy-side auth switching for production credential faults. Rewriting
`~/.qwen/settings.json` may affect a later process or later logical session, but it is not a reliable
anti-halting mechanism for the active request.

## Credential Switching Design

AH should classify upstream provider failures before deciding what to show the local agent:

```text
upstream response -> fault classifier -> credential health update -> retry strategy
```

The classifier should emit at least these normalized classes:

- `temporary_rate_limit`
- `subscription_limit`
- `server_error`
- `transport_error`
- `auth_failed`
- `context_or_request_error`
- `policy_error`

### Dynamic Reread Path

Use this path only when experiments prove the agent re-reads credentials before the retry AH wants to
trigger. Which agents and versions do, measured with their vanilla configuration, and the shim that
performs the switch, are specified in [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1);
it supersedes the per-agent guesses in the table below.

1. Detect an expired credential, quota limit, or subscription limit.
2. Mark the current credential unhealthy with a reset timestamp when available.
3. Atomically switch the selected local credential.
4. Return a synthetic fault known to trigger retry for that agent.
5. Verify the next request carries a different redacted credential fingerprint.
6. If the fingerprint does not change, disable dynamic reread for that agent/version and fall back to
   proxy-auth.

Examples of retry-triggering synthetic faults:

| Agent       | Safer retry-triggering shapes                                                                                     | Shapes to avoid for retry translation                                                                  |
| ----------- | ----------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| Amp Code    | Not classified. Package inspection found generic retry helpers, but the model path still needs transparent proof. | Usage, credit, subscription, and auth shapes until a pinned Amp Code harness proves otherwise.         |
| Claude Code | Temporary 429, 500, 529, timeout, dropped connection, after capture validation.                                   | Usage/session/weekly limit, credit balance, auth/request errors.                                       |
| Codex CLI   | HTTP 500, HTTP 505, timeout/reset, retryable SSE failure.                                                         | `usage_limit_reached`, unknown surfaced HTTP 429, `server_is_overloaded`.                              |
| Cursor      | HTTP 500 on `RunSSE`, generic HTTP 429, and generic HTTP 505 are proven retryable for `2026.04.08-a41fba1`.       | Subscription/quota/auth shapes are not yet classified.                                                 |
| Copilot CLI | GitHub-like HTTP 500 on `GET /models`; generic HTTP 429 and generic HTTP 505 baseline rows.                       | Faults missing GitHub-like headers; custom-provider paths; auth/quota shapes are not yet classified.   |
| Crush       | Source says 408, 409, 429, 5xx including 505, and `x-should-retry` can retry once capture exists.                 | Do not synthesize through current raw TLS launcher; quota-shaped 429 and post-refresh auth need tests. |
| Goose       | 429 with short `Retry-After`, 500, 505, timeout/reset.                                                            | 402 credits, context length, unsupported operation.                                                    |
| Groq Code   | Connection error, 408, 409, 429, 500, 505, and other >=500 errors before the SDK retry budget is exhausted.       | 401 auth errors; credential-file rewrites after client init; surfaced errors may block on UI.          |
| OpenHands   | LiteLLM rate-limit, service-unavailable, internal-server, timeout, connection, and no-response errors.            | 401/403 auth, bad request, unrecoverable context/history, exhausted retry budget.                      |
| OpenCode    | Non-quota 429, 500, 503, 504, 505, 529.                                                                           | 401, 403, quota 429, invalid-request 4xx.                                                              |
| Gemini CLI  | 429 with short retry info, 500, 505, retryable quota detail.                                                      | Daily quota, Cloud Code `QUOTA_EXHAUSTED`, insufficient credits, 400.                                  |
| Windsurf    | Not classified for Cascade/model faults; local bundle has generic SSE/fetch retry helpers on selected paths.      | Auth/login failures and quota/plan limits until UI or extension-host validation proves otherwise.      |

### Proxy-Auth Path

Use this path when the agent does not dynamically re-read credentials, when auth has already been
materialized into an in-flight request, or when the agent is closed-source and unproven.

The proxy-auth path holds the local agent response open while AH either waits out a short
5-hour session limit reset or retries upstream with another policy-permitted credential:

1. Buffer the request body and compute a request fingerprint.
2. Detect the upstream fault before any response bytes are streamed back to the agent.
3. **Evaluate the 5-hour session limit wait-out policy (`wait-out-session-limit-up-to = N` minutes)**:
   - Extract the rate/usage limit reset timestamp $t_{\text{reset}}$ from upstream response headers
     (`anthropic-ratelimit-*-reset`, `x-ratelimit-reset-*`, `Retry-After`), structured error body
     fields (`resets_at`, `reset_at`, `resets_in_seconds`), or `HealthTelemetry::rate_limits.reset_at`.
   - If the limit carries a reset time (a 5-hour or a weekly limit,
     [RAR-AREQ8](../Credentials-Management.md#authoritative-requirements-rar-areq1rar-areq8)) and
     $\Delta t = t_{\text{reset}} - t_{\text{now}} \le N$ minutes, **hold the request and wait out
     the limit** on the current `associated_account`
     (emitting `SessionWaitingForRateLimitReset` so anti-halting and slow-session watchdogs pause
     during the wait), then replay the request with the **same** credential to preserve per-account
     prompt-cache locality
     ([Prompt Caching Across Providers and Agents](Prompt-Caching.md#per-account-prompt-cache-isolation-and-empirical-mitm-research-protocol)).
   - The request is held in flight only up to the agent's hold limit for the transport the request
     uses ([§ F8/F9 findings](#f8f9-prompt-cache-account-affinity-findings-2026-10-16)); a longer
     wait, or a transport with no measured limit, parks the session `Dormant` instead.
   - Before the replay, the proxy checks again that the agent still waits for this request on its
     connection (it did not cancel, disconnect or send the request again), that no other attempt of
     the request was answered, and that the account may still serve the session (in the pool,
     active, permitted by its repository policy). Otherwise it drops the held request, and where the
     account no longer serves the session it goes on as step 4.
4. **Select a policy-permitted alternate credential (when $\Delta t > N$ minutes, $N = 0$, the
   limit has no reset time, or the fault is an auth failure)**:
   - Reload dynamic alternates from `DynamicCredentialSource` and filter candidates by:
     (a) same provider, auth mode, and billing model; **and**
     (b) the session's **effective repository LLM policy**
     ($\text{EffectiveProviders}(S) \cap \text{EffectiveAccounts}(S)$, computed as the intersection
     over the remaining repositories in the session's workspace view; see
     [Credentials Management → Repository-Scoped Provider and Account Routing & Restrictions](../Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions)).
   - Never select an account excluded by the session's repository policy; if no policy-permitted
     alternate exists, fail closed naming the restricting repositories.
5. Rebuild provider auth headers, cookies, SigV4 signatures, OAuth bearer tokens, or subscription
   tokens in the proxy.
6. **Update the session's durable `associated_account`** (in `SessionManager`, `SessionRecord`, and
   `.ahr` via `SessionAccountSwitched`) so subsequent turns, forks, crash recoveries, and
   `switch-os` executor migrations stay bound to the new account.
7. Replay the exact same inference request upstream with the new credential.
8. Stream the successful response to the local agent as if no credential switch occurred.

This path needs strict guardrails:

- Only replay idempotent inference requests whose body has not changed.
- Do not replay after a partial upstream response has already been sent to the agent.
- Enforce the session's effective repository `allowed_providers` and `allowed_accounts` on both
  static and dynamically reloaded alternates.
- Use a per-request retry budget, `wait-out-session-limit-up-to` deadline, and account health delay
  periods.
- Preserve provider request IDs, status codes, reset timestamps, and retry metadata in AH events.
- Hash or redact all credential material before logging.

## Experiment Matrix

Every experiment must run under transparent proxy injection and must record:

- Agent name, version, binary path, platform, and transport mode.
- Provider hostname, model, and route rule.
- Redacted auth fingerprint per request.
- Request count, retry delay, and final terminal status.
- Synthetic fault payload and headers.
- AH `LlmRequest`/capture events (including `CacheObservation` token counts for cache-affinity
  runs).
- Session-file error marker path and byte offset, not raw session content.

Required scenarios:

| ID  | Scenario                                                                             | Backend behavior                                                                                                            | Expected classification                                                                                                                                                                                                        |
| --- | ------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| F0  | Capture sentinel                                                                     | Return a known success from backend                                                                                         | Abort if no capture or if real upstream is reached.                                                                                                                                                                            |
| F1  | One transient 500 then success                                                       | First request 500, second request success                                                                                   | Retry count and delay measured.                                                                                                                                                                                                |
| F2  | Persistent 505                                                                       | Always return 505                                                                                                           | Retry budget exhausted or permanent halt classified.                                                                                                                                                                           |
| F3  | Temporary 429                                                                        | 429 with short retry header/info, then success                                                                              | Retry and delay handling measured.                                                                                                                                                                                             |
| F4  | Subscription or quota exhausted                                                      | Provider-shaped usage/quota/weekly/monthly limit                                                                            | Credential marked unhealthy; agent should not loop forever.                                                                                                                                                                    |
| F5  | Expired auth with credential swap                                                    | First request 401/403, AH switches local selected credential                                                                | Determines whether the agent dynamically re-reads auth.                                                                                                                                                                        |
| F6  | Proxy-side credential switch ✓                                                       | First upstream credential fails, proxy retries with another permitted account                                               | Agent receives success; `associated_account` updated; unauthorized accounts skipped (`RAR4`, `RAR5`).                                                                                                                          |
| F7  | Mid-stream failure                                                                   | SSE starts, then emits provider error or drops connection                                                                   | Measures stream retry versus halt behavior.                                                                                                                                                                                    |
| F8  | Rate/usage-limit wait-out ($\Delta t \le N$) vs switch ($\Delta t > N$) ✓            | 429 with `5h` or `7d` reset headers ($\Delta t \in \{60\text{s}, 180\text{s}, 600\text{s}, 900\text{s}, 3600\text{s}\}$)    | Measures client HTTP timeout survival $T_{\text{client\_max}}(\text{agent})$, in-flight hold vs `Dormant` park + resume, and unified $\Delta t \le N$ wait-out vs $\Delta t > N$ switch across both session and weekly limits. |
| F9  | Two-account prompt-cache affinity ($A \to A$ vs $A \to B$, same-org & cross-account) | Replay ≥4,096-token prefix on same account $A$ vs alternate account $B$ (both native agent resume and proxy header rewrite) | Measures per-account `cache_read_input_tokens` / `cached_tokens` isolation and post-429 cache survival via MITM (`RAR1`; harness landed, findings below).                                                                      |

Every run that must not reach a real provider runs inside a network boundary the kernel enforces,
for the whole run: the agent, the proxy and every process they start see only loopback, and the
proxy's own outbound connections are loopback-only, as
[Credential-Switching-Measurement.md § Protocol](Credential-Switching-Measurement.md#protocol) sets
up its runs. F0 runs first, inside that boundary, and asserts that the agent's requests reach the
mock: it checks routing, and the boundary is what contains the run. A run against a real provider is
a separate, explicit run with its own allowlist of hosts, a disposable account and a spending
limit.

### F8/F9 Prompt-Cache Account Affinity Findings (2026-10-16)

`just probe-account-cache-affinity` (`scripts/probe_account_cache_affinity.py`, `RAR1`) runs F9 and
the cache side of F8 through `raw-tls-mitm-launch` with account-bound header rewriting
(`--account-credential`, `--active-account-file`) and the account-attributed ledger
(`--cache-affinity-ledger`); the protocol and the full result table are in
[Prompt Caching → Empirical Findings](Prompt-Caching.md#empirical-findings-2026-10-16).

- **Real accounts: not measured.** The `m3` workstation had no provider API keys and one subscription
  login per provider (Claude Code, Codex ChatGPT) on 2026-10-16, so no two-account pair existed;
  subscription OAuth tokens were not replayed outside their own agents.
- **Simulator (CI mode, run `20261015T231317Z`)**, every outcome as modelled:
  - F9 cross-account switch with every account-bound header rewritten: served, `cache_read = 0`,
    `cache_write = 4096`, ledger `cross_account_cache_cold_reset = true`.
  - F9 switch that rewrites only `Authorization` on a Codex-style credential: `403 AccountMismatch`
    (account $A$'s `chatgpt-account-id` on $B$'s bearer). The proxy-side switch must therefore rewrite
    the full header set, which `AccountCredentialRewriter` does by default.
  - F9 same-organization keys: shared (`cache_read = 4096`), switch without cold reset.
  - F8 cache side, 5-minute model: replay after a 429 plus 120 s reads the prefix, after 360 s rewrites
    it; a 60 s / 180 s in-flight hold is survived by a 300 s client timeout and the next turn reads,
    600 s / 900 s holds time the client out and the next turn rewrites.
- The simulator rows validate the harness, not a provider.
- **Real agents, F8 (`RAR5`, 2026-10-16, `m3`)** — `just probe-account-cache-affinity agent-hold`
  held each real agent's first inference request for $\Delta t \in \{60, 180, 600, 900\}$ s through
  `raw-tls-mitm-launch` before forwarding it to the real provider (full table in
  [Prompt Caching → Real-agent F8 calibration](Prompt-Caching.md#real-agent-f8-calibration-rar5-2026-10-16-host-m3)):
  - **Claude Code `2.1.300`** (subscription OAuth): waited through 60 s and 180 s holds; in all six
    holds of 600 s and 900 s it abandoned the held request and retried after 358.5–360.3 s, then
    completed on the retry. $T_{\text{client\_max}} \approx 360$ s; the proxy holds a Claude request
    in flight for at most **328 s** (shortest abandonment minus a 30 s margin) and parks the session
    `Dormant` for a longer wait-out.
  - **Codex CLI `0.162.1`** (ChatGPT sign-in, HTTPS/SSE transport): waited through every hold up to
    900 s with no retry; $T_{\text{client\_max}} \ge 900$ s and the proxy's hold limit is **900 s**.
    Its preferred WebSocket transport was refused by the probe backend (no WebSocket relay), so the
    WebSocket timeout is **not measured**.
  - Same-account warm prefix across the hold: Claude Code's stable 28,168-token prefix was read after
    60 s and 180 s holds, and requests released after 600 s / 900 s holds read the full 38,916-token
    prefix (refreshed by the client's own retry ~240 s / ~540 s earlier). Codex read its stable
    11,264-token prefix after every hold and its conversation-specific remainder after 60 s and 600 s
    but not 180 s or 900 s (best-effort routing, no monotone expiry within 900 s).
  - These limits are the hold limits per agent and transport in code
    (`llm_api_proxy::rate_limit_wait::CLIENT_TIMEOUT_CALIBRATION`): Codex's 900 s applies to its
    HTTPS/SSE transport. An agent or transport without a row is never held (always parked).
- **Not measured (2026-10-16, `m3`):** whether a **real provider's 429** preserves the account's warm
  entry (inducing one would exhaust the host's only subscription per provider); every **real
  two-account F9 row** (one account per provider); and Gemini CLI, Grok, OpenCode and Cursor Agent,
  which had no provider login on `m3`.

## Session-File Scanning

Session and log files are useful for discovering real provider fault shapes, but they may contain
prompts, command output, repository data, and credentials. AH should treat them as sensitive input.

A safe scanner should:

- Search only for known error-key patterns and provider request IDs.
- Parse JSON/JSONL structurally where possible.
- Emit provider, agent, status code, normalized error code, retry-after/reset timestamp, request ID,
  file path, and byte offset.
- Hash credential-like fields and omit message text by default.
- Store enough context to reproduce the classifier without copying full user content.

Candidate patterns include:

- `usage_limit_reached`, `UsageLimitReached`, `usage_not_included`
- `quota_exceeded`, `insufficient_quota`, `RESOURCE_EXHAUSTED`, `QUOTA_EXHAUSTED`
- `rate_limit_error`, `rate_limit_exceeded`, `RATE_LIMIT_EXCEEDED`
- `server_is_overloaded`, `overloaded_error`, `529`
- `Retry-After`, `retry_after`, `retryDelay`, `retryInfo`
- `session limit`, `weekly limit`, `monthly limit`, `credit balance`
- `isApiErrorMessage`, `request_id`, `request-id`

## Source and Documentation References

- Claude Code error reference: <https://code.claude.com/docs/en/errors>
- Claude API error reference: <https://platform.claude.com/docs/en/api/errors>
- Claude Code settings reference: <https://docs.anthropic.com/en/docs/claude-code/settings>
- Amp manual and security reference: <https://ampcode.com/manual>, <https://ampcode.com/security>
- Amp npm package migration notice and packages:
  <https://ampcode.com/news/npm-package-changes>,
  <https://www.npmjs.com/package/@ampcode/cli>,
  <https://www.npmjs.com/package/@sourcegraph/amp>
- Google Vertex AI 429 guidance: <https://docs.cloud.google.com/vertex-ai/generative-ai/docs/provisioned-throughput/error-code-429>
- OpenAI Codex CLI documentation: <https://developers.openai.com/codex/cli>
- OpenAI Codex agent-loop endpoint documentation:
  <https://openai.com/index/unrolling-the-codex-agent-loop/>
- Codex CLI source: <https://github.com/openai/codex>
- Codex retry/error files: <https://github.com/openai/codex/blob/main/codex-rs/protocol/src/error.rs>,
  <https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/api_bridge.rs>,
  <https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/sse/responses.rs>,
  <https://github.com/openai/codex/blob/main/codex-rs/core/src/session/turn.rs>
- Goose source: <https://github.com/block/goose>
- Goose retry/status files: <https://github.com/block/goose/blob/main/crates/goose/src/providers/retry.rs>,
  <https://github.com/block/goose/blob/main/crates/goose/src/providers/http_status.rs>,
  <https://github.com/block/goose/blob/main/crates/goose/src/providers/base.rs>
- Groq Code CLI source: <https://github.com/build-with-groq/groq-code-cli>
- Groq Code CLI retry/auth files:
  <https://github.com/build-with-groq/groq-code-cli/blob/a303eb4/package.json>,
  <https://github.com/build-with-groq/groq-code-cli/blob/a303eb4/src/core/agent.ts>,
  <https://github.com/build-with-groq/groq-code-cli/blob/a303eb4/src/utils/local-settings.ts>
- Groq TypeScript SDK retry documentation: <https://github.com/groq/groq-typescript#retries>
- OpenHands source: <https://github.com/All-Hands-AI/OpenHands>
- OpenHands LLM documentation: <https://docs.all-hands.dev/usage/llms/llms>,
  <https://docs.all-hands.dev/openhands/usage/configuration-options>
- OpenHands source and pinned package files:
  <https://github.com/All-Hands-AI/OpenHands/blob/e069646/pyproject.toml>,
  <https://github.com/All-Hands-AI/OpenHands/blob/e069646/openhands/app_server/config.py>,
  <https://github.com/All-Hands-AI/OpenHands/blob/e069646/openhands/app_server/settings/file_settings_store.py>,
  <https://github.com/All-Hands-AI/OpenHands/blob/e069646/openhands/app_server/app_conversation/app_conversation_router.py>,
  PyPI package `openhands-sdk==1.22.1`,
  PyPI package `openhands-agent-server==1.22.1`
- OpenCode source: <https://github.com/sst/opencode>
- OpenCode retry/auth files: <https://github.com/sst/opencode/blob/dev/packages/llm/src/route/executor.ts>,
  <https://github.com/sst/opencode/blob/dev/packages/llm/src/schema/errors.ts>,
  <https://github.com/sst/opencode/blob/dev/packages/opencode/src/auth/index.ts>,
  <https://github.com/sst/opencode/blob/dev/packages/opencode/src/session/llm.ts>
- Gemini CLI source: <https://github.com/google-gemini/gemini-cli>
- Gemini CLI authentication documentation:
  <https://github.com/google-gemini/gemini-cli/blob/main/docs/get-started/authentication.md>
- Gemini Code Assist CLI documentation:
  <https://developers.google.com/gemini-code-assist/docs/gemini-cli>
- Gemini Code Assist setup/API documentation:
  <https://cloud.google.com/gemini/docs/codeassist/set-up-gemini>
- Gemini retry/quota files: <https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/utils/retry.ts>,
  <https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/utils/googleQuotaErrors.ts>,
  <https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/core/geminiChat.ts>,
  <https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/core/contentGenerator.ts>
- Qwen Code source and settings docs: <https://github.com/QwenLM/qwen-code>,
  <https://github.com/QwenLM/qwen-code/blob/main/docs/users/configuration/settings.md>,
  <https://github.com/QwenLM/qwen-code/blob/main/docs/users/configuration/model-providers.md>
- Cursor CLI authentication documentation: <https://docs.cursor.com/en/cli/reference/authentication>
- Docker Cursor sandbox OAuth note: <https://docs.docker.com/ai/sandboxes/agents/cursor/>
- GitHub Copilot CLI authentication documentation:
  <https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/authenticate-copilot-cli>
- GitHub Copilot CLI bring-your-own-key documentation:
  <https://docs.github.com/copilot/how-tos/copilot-cli/customize-copilot/use-byok-models>
- GitHub Copilot CLI command reference:
  <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>
- Windsurf Cascade documentation: <https://docs.windsurf.com/windsurf/cascade/cascade>
- Windsurf installed bundle files checked locally:
  `/nix/store/<hash>-windsurf-2.2.17/lib/windsurf/resources/app/product.json`,
  `/nix/store/<hash>-windsurf-2.2.17/lib/windsurf/resources/app/extensions/windsurf/package.json`,
  `/nix/store/<hash>-windsurf-2.2.17/lib/windsurf/resources/app/extensions/windsurf/dist/extension.js`

<!-- cspell:ignore cliproxyapi cliproxy utls siwc -->

# CLIProxyAPI Comparison

> Reference study for
> [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1). Studied
> revision `307803510bce87f986fcf7b1a84190f105c7b4aa` (2026-10-25) of
> <https://github.com/router-for-me/CLIProxyAPI>, MIT-licensed. The workspace
> declares it read-only in the `reference-projects` repo-set
> (`repos/cliproxyapi.toml`, checked out at `third-party/cliproxyapi`); no code
> is copied from it, and a reuse would need its own license check first.

## What it is

A Go (gin) server that exposes OpenAI (Chat Completions and Responses),
Gemini and Claude Messages APIs to any client and serves them from a pool of
subscription logins and API keys: Claude Code's claude.ai login, Codex's
ChatGPT login, Antigravity's Google login, grok's xAI login, Kimi Code, Meta
Muse, Devin, and API keys (Anthropic, OpenAI-compatible, Gemini, Vertex).
`internal/translator` converts any client protocol into any upstream one, and
per-provider executors (`internal/runtime/executor`) make the call **as the
official client would**. A credential manager (`sdk/cliproxy/auth`) pools the
accounts and selects, cools down, refreshes and persists them. Qwen, iFlow,
Copilot, Kiro, Cursor and Amp are absent at this revision, and Gemini CLI's
own login was removed (`internal/watcher/synthesizer/file.go`).

It is the opposite end of ACS-AREQ1: the agent never runs; CLIProxyAPI is
the agent on the wire.

## Per agent

| Agent's login                    | How CLIProxyAPI obtains it                                                                                                                                                                                                                             | Refresh                                                                                                                                                                      | How it impersonates the client                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code (claude.ai OAuth)    | Its own PKCE login with Claude Code's public client id, authorize at `claude.ai/oauth/authorize`, localhost callback, token at `platform.claude.com/v1/oauth/token`; then `/api/oauth/profile` and `/roles` (`internal/auth/claude/anthropic_auth.go`) | Single-flight per refresh token, adopts the rotated refresh token, blocks a token on a refresh `429` (`refreshTokensSingleFlight`)                                           | Builds Claude Code's billing system line (`x-anthropic-billing-header: cc_version=…; cch=…`) and the 5-digit `cch` body signature (`claude_signing.go`), injects the "You are Claude Code…" system identity, a fake `metadata.user_id`, Claude Code's beta set (`oauth-2025-04-20`, …), `claude-cli/2.1.x` user agent and `X-Stainless-*` headers; for its OAuth calls a uTLS ClientHello reproducing Claude Code's own Node/OpenSSL handshake (`utls_transport.go`; a stale comment in `anthropic_auth.go` still calls it Firefox) |
| Codex (ChatGPT OAuth)            | PKCE with the Codex client id (`localhost:1455/auth/callback`), the device flow at `auth.openai.com/api/accounts/deviceauth/*`, and a second client (`siwc_auth.go`)                                                                                   | Rotation-aware: under a file lock it re-reads the stored file and adopts a token another process already rotated instead of spending the old refresh token (`refreshLocked`) | `Originator: codex-tui`, `codex-tui/<version>` user agent, `ChatGPT-Account-Id`, `OpenAI-Beta`, `Session-Id` derived from the prompt cache key; normalizes `instructions` (`codex_executor_request.go`)                                                                                                                                                                                                                                                                                                                             |
| Antigravity / agy (Google OAuth) | Google installed-app client embedded in the binary, localhost callback, then `loadCodeAssist` / `onboardUser` at `cloudcode-pa.googleapis.com/v1internal`                                                                                              | Google refresh tokens do not rotate; single-flight refresh                                                                                                                   | The Antigravity version in the user agent, polled every 6 h from Google's updater manifest; the Cloud Code request envelope (`userAgent: "antigravity"`, `requestType`, `project`, `sessionId`)                                                                                                                                                                                                                                                                                                                                     |
| grok (xAI OAuth)                 | The device flow with grok's public client id at `auth.x.ai`                                                                                                                                                                                            | Refresh at `auth.x.ai`                                                                                                                                                       | `xai-grok-workspace/<version>` user agent and `x-grok-conv-id` to `cli-chat-proxy.grok.com` or `api.x.ai`                                                                                                                                                                                                                                                                                                                                                                                                                           |

Kimi Code identifies itself as CLIProxyAPI rather than impersonating the
client. Every login lives as a JSON file in CLIProxyAPI's own `auth-dir`
(`~/.cli-proxy-api`, mode `0600`); it never reads or writes an agent's native
login file.

## Rotation

- **Selection:** round robin, weighted round robin or fill-first
  (`selector.go`), over the credentials not cooling down.
- **Cooldown per status** (`conductor_cooldown.go`): `401`, `402`/`403` and
  `invalid_grant` make an account unavailable for 30 minutes, `404` for 12
  hours, a `429` until `Retry-After` (else exponential back-off up to 30
  minutes), a `408`/`5xx` for about a minute; the state survives restarts.
- **Failover inside one client request:** on a `401` it refreshes and retries
  the same credential once, then moves to the next account; a stream fails
  over only before its first chunk (`readStreamBootstrap`).
- **Session affinity** is opt-in (`routing.session-affinity`): it keys a
  session by explicit ids (Claude Code's session id header, `metadata.user_id`,
  `prompt_cache_key`) or by a hash of the conversation's prefix, and rebinds on
  any error or only on quota and auth errors. A failover starts the new
  account's prompt cache cold; nothing tells the client which account served
  it.

## Which versions it trusts

_Studied at revision `6e6afab99a1939525ecb6bb1f0873c8e7a9df877`
(2026-11-03), for ACS-AREQ1's blessed versions._

CLIProxyAPI gates on versions, in the opposite direction from ACS-AREQ1:
rewriting is its default, and leaving a request untouched is what needs
verification.

- **Cloaking** disguises a request as the official Claude Code CLI: the
  billing header and its `cch` signature, the "You are Claude Code…" system
  identity, a `metadata.user_id`, Claude Code's beta set and a
  `claude-cli/2.1.280` user agent (`defaultClaudeFingerprintUserAgent` in
  `internal/runtime/executor/helps/claude_device_profile.go`). Its modes are
  `auto` (the default), `always` and `never`/`uncloak`
  (`CloakConfig` in `internal/config/config_types.go`).
- **Pass-through** is for "confirmed" native Claude Code only
  (`DetectClaudeCodeRequest` in `helps/claude_client_detection.go`). A
  request is confirmed when it carries all four strong signals, comes from
  an entrypoint whose wire behaviour was verified (`cli`, `sdk-cli`,
  `sdk-ts`, `claude-vscode`: "Other first-party-looking entrypoints are
  cloaked until their CPA-reachable request shape has been captured and
  reviewed"), and, for the Haiku helper requests that carry no Claude Code beta marker, matches beta
  sequences captured from named versions (2.1.220, 2.1.280) exactly.
- **The version window** is the measured baseline as a floor: the same
  major and minor version, and a patch at or above the baseline's
  (`plausibleClaudeCLIVersion`). A request outside it is not refused: the
  device-profile pipeline replaces its software tuple with the baseline's
  (`normalizeClaudeDeviceProfile`).

What ACS-AREQ1 takes from it is the bar for a blessing: a version's
requests are captured and reviewed before the proxy may touch them. What it
does not take is the default. A version CLIProxyAPI has not reviewed is
rewritten to look like one it has; a version ACS-AREQ1 has not blessed is
left alone, and switched by stopping and resuming the session.

## Compared with this design

| Concern                     | CLIProxyAPI                                                                                  | Agent Harbor (ACS)                                                                                                                                                                     |
| --------------------------- | -------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Who produces the request    | CLIProxyAPI, reproducing each client's wire signature per release                            | The real agent; the proxy substitutes only where the measurements leave no other way (ACS-AREQ1, M6)                                                                                   |
| Who holds the login         | CLIProxyAPI's `auth-dir`, one file per account                                               | The vault and the proxy's held logins; the device's agent holds a placeholder in remote mode                                                                                           |
| Switching a running session | Transparent failover inside a request; the client never learns of it                         | The agent is made to adopt the new account's login (shim, [Credential-Switching-Shim.md](Credential-Switching-Shim.md)) so its own identity fields match; substitution is the fallback |
| Refresh-token rotation      | Rotation-aware for Codex (re-reads the file under a lock); single-flight per token elsewhere | One holder per rotating login ([Remote-LLM-Proxy-Held-Logins.md](../Remote-LLM-Proxy-Held-Logins.md)); the agent's own refresh never reaches the provider                              |
| Cost of an agent release    | Each release can change the signature it must reproduce (`cch`, betas, user agent)           | A release is re-measured (`just probe-agent-credential-switch-versions`); its strategy follows the records                                                                             |

Two of its ideas are worth keeping in mind for M6, the fallback that remains:
the rotation-aware refresh that adopts a token another holder already rotated
(Agent Harbor's held logins avoid the race by having one holder), and the
cooldown per status, which the fleet's wait-out policy covers
([Remote-LLM-Proxy-Account-Selection.md](../Remote-LLM-Proxy-Account-Selection.md)).

---
title: LLM Request Capture Design Rationale
status: Draft
last_updated: 2026-05-14
---

# LLM Request Capture Design Rationale

## Overview

The LLM request-capture subsystem observes the HTTP traffic between hosted
third-party agents and their LLM/provider backends. It captures plaintext
request/response metadata, extracts provider token usage, detects tool-use and
tool-result boundaries, and emits semantic notifications that the AHR event
fusion layer can correlate with terminal output, command traces, snapshots, and
native session files.

This document is the request-capture counterpart to
`specs/Public/Command-Execution-Tracing.md`. Command execution tracing explains
how Agent Harbor observes local processes and tool execution. This document
explains how Agent Harbor observes the network requests that caused those tool
executions.

## Goals

- Capture LLM request/response metadata without changing the third-party
  agent's production provider configuration by default.
- Preserve normal client behavior for authentication, entitlement checks,
  model discovery, account bootstrap, telemetry, and other non-inference
  provider traffic.
- Emit the same semantic notification stream from transparent MITM capture that
  the explicit mock/proxy path emits today.
- Populate AHR `LlmRequest` events with exhaustive provider token-usage data
  where the provider exposes it.
- Support deterministic, no-cost automated tests using local provider-shaped
  TLS upstreams and local custom LLM backends.
- Keep live-provider checks manual because they depend on user credentials,
  provider availability, current client behavior, and paid LLM budget.

## Non-goals

- Install a global CA root by default.
- Require provider base URL override flags as the production monitoring path.
- Route all provider-host traffic to a custom backend.
- Make live OpenAI/Anthropic/Gemini/etc. calls part of ordinary CI.
- Capture arbitrary unrelated processes outside the launched Agent Harbor
  session.

## Architecture

Request capture has two supported paths.

### Explicit proxy/configuration override path

The existing deterministic test path configures the agent to use a local mock
or proxy backend through official or agent-specific configuration knobs, such
as `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`,
`CURSOR_API_ENDPOINT`, or equivalent flags.

This path remains useful because it is simple, deterministic, and easy to run
without provider credentials. It is not the preferred production monitoring
path because official configuration overrides can alter the agent's behavior.
Some clients skip auth/bootstrap flows, switch provider modes, or disable
normal service traffic when pointed at a custom endpoint.

### Transparent interpose/MITM path

The production-grade path is transparent capture:

1. The command-trace/interpose shim runs only inside the launched agent process
   tree.
2. The shim redirects selected outbound `connect()` calls for provider socket
   addresses to an Agent Harbor TLS MITM listener on loopback.
3. The agent trusts the MITM leaf certificate through process-scoped trust
   injection when supported by the runtime.
4. The MITM terminates TLS, observes plaintext HTTP/1.1 or HTTP/2 traffic, and
   classifies each request.
5. Known LLM inference requests may be routed to a local custom backend during
   tests.
6. Unknown and non-LLM provider requests are forwarded to the original upstream
   provider host by default.
7. Provider parsers emit semantic request, token, tool-use, and tool-result
   notifications over the recorder notification socket.

The public launcher contract should stay boolean:

```text
ah claude              # monitoring enabled by default
ah claude --no-monitoring
ah agent start ...     # monitoring enabled by default
ah agent start ... --no-monitoring
```

Users should not need to select `mitm` as a separate mode. The implementation
can choose the appropriate monitoring transport for each agent and platform.

## Process-Scoped Trust Injection

Agent Harbor should prefer per-process trust configuration over global trust
store modification.

Supported mechanisms are runtime- and agent-specific:

| Runtime / client family | Preferred process-scoped mechanism                        |
| ----------------------- | --------------------------------------------------------- |
| Node.js clients         | `NODE_EXTRA_CA_CERTS`                                     |
| Go/Rust/curl-like paths | `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, or client-specific env |
| Python clients          | `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, or client settings |
| Agent-specific clients  | Documented enterprise/proxy CA settings where available   |

Trust injection must be scoped to the launched agent process tree. Agent
Harbor should not install a global root CA as part of normal monitoring setup.
If a client cannot be made to trust a local CA safely, that agent/platform
combination should expose a degraded monitoring capability instead of silently
disabling TLS verification.

## Selective Routing Policy

<!-- cspell:words generativelanguage -->

Transparent capture observes broadly but substitutes narrowly.

The route classifier must decide per HTTP request, not per provider host. A
custom backend is selected only when the request is positively identified as an
LLM inference endpoint that the local backend can emulate. The safe default is
to forward the request to the original upstream.

```text
known inference endpoint      -> capture, parse, optionally route to custom backend
known non-inference endpoint  -> capture or pass through according to policy, forward original
unknown endpoint              -> forward original by default
```

Provider-host examples:

| Provider host                         | Endpoint class                                       | Route when custom backend is configured |
| ------------------------------------- | ---------------------------------------------------- | --------------------------------------- |
| `api.anthropic.com`                   | `POST /v1/messages`                                  | Custom backend                          |
| `api.anthropic.com`                   | Auth, model discovery, account, telemetry, unknown   | Original upstream                       |
| `api.openai.com`                      | `POST /v1/responses`, `POST /v1/chat/completions`    | Custom backend                          |
| `api.openai.com`                      | Auth, organization/project metadata, unknown         | Original upstream                       |
| `chatgpt.com`                         | Codex subscription responses endpoint                | Custom backend                          |
| `chatgpt.com`                         | Auth, account, entitlement, unknown                  | Original upstream                       |
| `cloudcode-pa.googleapis.com`         | Gemini/Code Assist generation endpoints              | Custom backend                          |
| `cloudcode-pa.googleapis.com`         | OAuth/bootstrap/config/unknown                       | Original upstream                       |
| `generativelanguage.googleapis.com`   | Generate content / stream generate content           | Custom backend                          |
| `generativelanguage.googleapis.com`   | OAuth/bootstrap/config/unknown                       | Original upstream                       |
| Cursor/OpenCode/Copilot service hosts | Proven LLM inference RPCs only                       | Custom backend                          |
| Cursor/OpenCode/Copilot service hosts | Login, entitlement, startup, config, unknown traffic | Original upstream                       |

This policy is required because real agents can make many provider requests
for one prompt. Those requests may include startup probes, auth refreshes,
account checks, model capability discovery, telemetry, or update/config
traffic. Replacing the whole provider host with a mock backend can break the
client before the actual LLM request is issued.

## Captured Data Model

For every observed LLM inference exchange, request capture should produce an
AHR-facing event with at least:

- Provider and normalized provider endpoint.
- Original host, method, path, protocol, and status code.
- Request timestamp and response timestamp.
- Model, when present.
- Sanitized request metadata needed for replay, debugging, and event fusion.
- Sanitized response metadata needed for event fusion.
- Tool-use blocks discovered in the response.
- Tool-result blocks discovered in subsequent requests or responses.
- Exhaustive token usage fields observed in the provider response.
- Raw provider usage JSON so newly introduced provider counters are not lost.

Payload capture must be policy-controlled. The event fusion layer needs enough
semantic structure to correlate events, but raw prompts/responses may contain
secrets or user data. Redaction and retention policy should be applied before
writing long-lived AHR records.

## Outbound Secret Shielding

The proxy already terminates TLS and parses each provider's request and response
bodies (above). That makes it the natural place to keep **local project secrets**
out of LLM traffic. Outbound Secret Shielding is a reversible transform stage on
the parsed payloads:

- **Request path:** before the request is relayed upstream, occurrences of known
  (and pattern-detected) secret values in the system prompt, messages,
  tool-result content, and tool-call inputs are replaced with stable placeholder
  tokens, so the provider never receives the real value.
- **Response path — trusted-session vs. untrusted-session behavior differs, because a
  reversible un-shield + an LLM is a de-obfuscation oracle.** For a **fully trusted local
  session** (no third-party grant, the agent and its outputs are trusted), placeholder
  tokens may be replaced back with the real value before the response reaches the agent,
  so a tool call that writes a shielded key writes the _real_ key. **This reversible
  un-shielding is UNSAFE for any session reachable by a third party and MUST NOT be
  used there** — no content scan at the egress boundary can save it, because the agent
  is an **obfuscation oracle**: prompt-injected to `echo '<SECRET_1>' | base64`, the MITM
  un-shields the placeholder, the agent base64-encodes the _real_ secret, and the LLM
  hands the encoded string to a site-writeback tool; a relay scanner looking for the
  plaintext finds nothing and forwards it. Chunking, hex, ROT13, chunk-splitting, etc.
  generalize the bypass. Content scanning at a boundary cannot defeat an oracle.
- **Untrusted/third-party sessions: the agent NEVER receives plaintext.** Placeholders
  stay placeholders in every agent-readable surface — shell env, files, memory, model
  I/O, tool results, and the site-facing event stream. A secret is resolved to its real
  value **only inside a trusted, out-of-process egress broker at the moment of use** for
  a **vetted destination** (e.g. an authenticated-HTTP-request broker tool that consumes
  `<SECRET_1>`, substitutes the real value into the outbound request it makes itself, and
  **never returns the plaintext or the raw response body to the agent's readable
  state**). The agent orchestrates _by placeholder_; it never holds the cleartext, so
  there is nothing for it to launder. This is the standard secret-broker pattern and it
  is the only design that survives an LLM-controlled agent.
- **Defense-in-depth at the MCP-relay boundary (still required).** The MITM never makes
  the "is this a site-writeback tool call?" judgement (a network-layer parser-differential
  an attacker could exploit). Independently, before **anything** crosses the AH boundary
  to a third party — the **arguments of any `site-writeback`/`cross-connector` tool call**
  and the **site-facing session event stream** (`/tp/{cid}/relay`) — the relay runs an
  **irreversible** placeholder/secret scan using a **stateful streaming matcher**
  (streaming Aho-Corasick / rolling buffer of at least the longest secret+pattern), so a
  secret **split across stream chunks** (`sk-ant-12` ‖ `3456789`) cannot slip through a
  stateless per-chunk check; emission is delayed until no partial-match state is pending.
  With placeholders-only for untrusted sessions there is normally no plaintext to catch
  here, but the scan stays as a backstop against any residual real value.

This is distinct from credential brokering (which protects the provider auth
credential and is handled by proxy-side credential management) and from
irreversible DLP redaction (which would break the agent). The shielding detector
is shared with the payload-redaction step above, so AHR records persist only the
shielded form and never the real secret value. Full design — manifest, detection
(known values + pattern backstop), placeholder protocol, streaming handling,
modes, and limitations — is in
[Outbound-Secret-Shielding](Outbound-Secret-Shielding.md). The session's
`secret_shielding` capability (`full|degraded|off`) is reported in the monitoring
summary alongside the other capabilities.

## Notification Semantics

The transparent MITM path must emit the same semantic notification stream as
the explicit proxy path:

- Expected tool-use events.
- Tool-result completion events.
- `LlmRequest` / `LlmApiCall` metadata.
- Token usage data.
- Sub-agent boundary hints when provider traffic exposes them.

Capturing plaintext files alone is not sufficient. The recorder and AHR fusion
layer operate on semantic notifications, not only on decoded HTTP artifacts.

The request-capture layer is responsible for provider-specific parsing:

- Anthropic Messages API tool-use blocks and usage.
- OpenAI Responses API function calls, custom tool calls, tool outputs, and
  usage.
- OpenAI Chat Completions tool calls and usage.
- Gemini generate-content function calls and `usageMetadata`.
- Cursor/OpenCode/Copilot/Qwen/Goose protocol-specific inference traffic where
  supported.

## Monitoring Capability Model

Launchers should expose monitoring as a capability, not as an incidental side
effect of proxy setup.

Monitoring enabled:

```json
{
  "monitoring": {
    "enabled": true,
    "transport": "transparent-mitm-or-proxy",
    "llm_request_capture": true,
    "token_usage_source": "provider-response",
    "tool_boundary_source": "llm-proxy+session-file",
    "snapshot_indicators": true,
    "event_fusion": "full",
    "secret_shielding": "full"
  }
}
```

The `secret_shielding` field reports Outbound Secret Shielding posture: `full`
(active; all configured known values loaded and every request scanned),
`degraded` (`on` mode forwarded a body it could not fully scan, or the pattern
backstop was off), or `off`. See
[Outbound-Secret-Shielding](Outbound-Secret-Shielding.md).

Monitoring disabled:

```json
{
  "monitoring": {
    "enabled": false,
    "transport": "none",
    "llm_request_capture": false,
    "token_usage_source": "none",
    "tool_boundary_source": "session-file-if-available",
    "snapshot_indicators": false,
    "event_fusion": "session-files-only",
    "secret_shielding": "off"
  }
}
```

Outbound Secret Shielding depends on the proxy being in the traffic path, so it
is unavailable when monitoring is disabled; `--secret-shield strict` together
with `--no-monitoring` is rejected rather than forwarding secrets unshielded.

`--no-monitoring` is therefore not only an escape hatch. It is a way to test
and document graceful degradation: agents should still launch, but the UI and
AHR metadata must not claim unavailable request-capture-dependent features.

## Current Implementation Status

The first production integration is in place:

- `llm-api-proxy raw-tls-mitm-launch` accepts routes of the form
  `HOST=UPSTREAM[,backend=CUSTOM_BACKEND]`.
- The MITM classifies each HTTP request and routes only known inference
  endpoints to `backend`; non-LLM and unknown endpoints continue to the
  original upstream.
- The MITM emits expected tool-use, tool-result, and `LlmApiCall`
  notifications over the same notification socket protocol used by the
  explicit proxy path.
- `ah claude`, `ah codex`, `ah gemini`, `ah cursor`, `ah opencode`, `ah grok`,
  `ah qwen`, and similar launchers enable monitoring by default and expose
  `--no-monitoring` for the degraded profile.
- CA injection is agent-specific: Node-oriented clients receive
  `NODE_EXTRA_CA_CERTS`, curl/OpenSSL-oriented clients receive
  `SSL_CERT_FILE`/`CURL_CA_BUNDLE`, and Gemini currently avoids curl/OpenSSL
  CA env because it interfered with OAuth refresh in local probing.
- Gemini uses the Node connect-redirection shim when the bundled
  `scripts/ah_node_connect_redirect.cjs` shim can be found; other agents use
  native command-trace connect redirection by default.
- Grok Build is a Rust/native client: it uses native connect redirection,
  curl/OpenSSL-style CA env, HTTP/1.1-only raw MITM mode, and forward-only
  OAuth routing for `auth.x.ai`. Its capture routes cover
  `cli-chat-proxy.grok.com` and `api.x.ai`.
- `ah agent record` creates and advertises a notification socket for supported
  `ah agent start --agent <agent> ...` recordings when the local proxy and
  redirect shims are available, allowing `ah agent start` to wrap the final
  third-party process with transparent request capture when monitoring is
  enabled.
- Launch wrapping is fail-open: if the proxy binary, redirect shim, routes, or
  connect origins cannot be resolved, the agent still launches and the AHR
  capability profile records the degraded monitoring mode.
- AHR recordings include a monitoring capability event and write
  `LlmRequest` events for captured `LlmApiCall` notifications, including the
  provider usage JSON and normalized token-usage fields.

Useful developer overrides:

- `AH_REQUEST_CAPTURE=0` disables transparent request capture even when
  monitoring is otherwise enabled.
- `AH_REQUEST_CAPTURE_ROUTES` supplies semicolon-separated
  `HOST=UPSTREAM[,backend=CUSTOM_BACKEND]` routes.
- `AH_REQUEST_CAPTURE_ROUTE` supplies one route.
- `AH_REQUEST_CAPTURE_BACKEND` appends the same custom inference backend to
  the default routes for the selected agent.
- `AH_REQUEST_CAPTURE_ORIGINS` supplies comma-separated `IP:PORT` connect
  origins when DNS auto-discovery is not sufficient.
- `AH_LLM_API_PROXY_BIN` / `LLM_API_PROXY` select the `llm-api-proxy` binary.
- `AH_NODE_CONNECT_SHIM_PATH` selects the Node connect-redirection shim for
  agents that need host-level Node interception instead of native preload.

The implementation still keeps live-provider verification outside CI. The
`just test-mitm-*` commands remain the developer-operated smoke tests for
current real client versions, credentials, and provider behavior.

## Automated Test Strategy

Automated tests should exercise transparent capture without contacting live
providers:

```text
real agent process
  -> production-looking provider host/SNI
  -> command-trace connect redirection
  -> local AH TLS MITM
  -> endpoint route classifier
     -> custom local LLM backend for known inference endpoints
     -> local provider-shaped upstream for non-LLM endpoints
  -> recorder notification socket
  -> AHR event fusion and snapshot indicators
```

Required automated coverage:

- Per-agent config-override mock backend tests remain as compatibility
  coverage.
- Per-agent transparent-MITM mock backend tests prove the production-style path
  does not depend on official provider override flags.
- Non-LLM passthrough tests prove startup/auth/config/unknown traffic is not
  routed to the custom LLM backend.
- AHR/session-file agreement tests prove captured LLM events, native session
  files, and terminal/snapshot records agree where native session files exist.
- Snapshot-indicator tests prove expected events are sourced from request
  capture and are correlated to visible terminal state.
- `--no-monitoring` tests prove degraded capabilities are explicit and stable.

Current E2E coverage includes
`transparent_request_capture_ahr_matrix_records_llm_requests`, which runs a
Claude/Codex/Cursor/Gemini/OpenCode/Grok-shaped request matrix through the real
`ah agent record` recorder, `llm-api-proxy raw-tls-mitm-launch`, command-trace
connect redirection, process-scoped CA injection, a provider-shaped local TLS
upstream, and a local custom backend. Each case proves that non-LLM provider
traffic is forwarded to the provider-shaped upstream, only recognized
inference traffic is routed to the custom backend, and the resulting AHR file
contains exactly one `LlmRequest` with provider token usage. The companion
`no_monitoring_ahr_records_degraded_capability_without_llm_events` regression
proves `--no-monitoring` records an explicit degraded capability profile and
does not claim request-capture-derived `LlmRequest` events.

The real-agent snapshot/AHR E2E harness also includes transparent
request-capture variants for Claude, Codex, Cursor, Gemini, OpenCode, and Grok. These
variants intentionally leave the official provider base URL override unset,
configure request capture with `AH_REQUEST_CAPTURE_ROUTES` and a local
provider-shaped pass-through upstream, and require the recorded AHR file to
contain full monitoring capabilities plus at least one token-usage-bearing
`LlmRequest`. This keeps the older explicit configuration-override tests as a
compatibility baseline while proving the production-style request-capture path
feeds AHR event fusion and snapshot indicators for each supported local agent.
The same five-agent matrix is also exercised through
`ah agent record -- ah agent start --agent <agent> ...`, proving the legacy
`ah agent start` surface enables the final third-party process wrapper when the
recorder notification socket is present.

Live-provider smoke tests are manual and developer-operated:

```text
just test-mitm-claude
just test-mitm-codex
just test-mitm-cursor
just test-mitm-gemini
just test-mitm-opencode
just test-mitm-grok
```

Those targets validate current real clients, credentials, provider behavior,
and local CA/trust compatibility, but they should not gate normal CI.

## Relationship to AHR Event Fusion

Request capture produces observed LLM events. AHR event fusion consumes those
events and correlates them with:

- PTY byte stream offsets.
- Command execution traces.
- Snapshot creation events.
- Native agent session files.
- Sub-agent boundaries.

The request-capture layer should avoid embedding recorder-specific ordering
logic. It should emit complete, timestamped, provider-normalized events. The
fusion layer decides how those events are ordered, correlated, displayed, and
written into AHR.

## References

- `specs/Public/Command-Execution-Tracing.md`
- `specs/Public/AHR-Event-Fusion.md`
- `specs/Public/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md`
- `crates/llm-api-proxy/src/mitm.rs`
- `crates/llm-api-proxy/src/notification_socket.rs`
- `crates/ah-command-trace-shim/`
- `crates/ah-tui/src/record.rs`

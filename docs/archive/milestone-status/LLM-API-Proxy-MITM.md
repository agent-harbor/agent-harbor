# LLM API Proxy Raw TLS MITM Status

**Status**: Integrated transparent request-capture path implemented
**Date**: 2026-05-14

## Implemented

- `llm-api-proxy` now has an AH-owned raw TLS MITM library component for redirected HTTPS TCP connections.
- The listener accepts local TCP, terminates TLS with local CA material, negotiates ALPN for `h2` and `http/1.1`, routes HTTP/1.1 by `Host` and HTTP/2 by `:authority`, forwards to an explicit upstream base URL, and returns the upstream response.
- Routes now support `HOST=UPSTREAM[,backend=CUSTOM_BACKEND]`. When a custom backend is configured, known LLM inference endpoints and provider bootstrap calls needed to reach inference are routed to it; only inference is recorded, while unrelated and unknown provider traffic is forwarded to the original upstream.
- Static clients can use the listener as an explicit HTTP CONNECT proxy. Configured provider targets are intercepted; unconfigured targets are relayed as opaque TCP tunnels so unrelated client traffic remains functional without being represented as captured LLM traffic.
- The raw MITM path accepts HTTP/2 TLS client requests and can forward them to the configured local upstream using the MITM's upstream HTTP client. The focused tests prove client-to-MITM HTTP/2 while the local upstream remains a minimal HTTPS HTTP/1.1 server.
- Upstream response bodies are relayed as streams for HTTP/1.1 and HTTP/2 downstream clients. HTTP/1.1 downstream responses use chunked transfer encoding; HTTP/2 downstream responses are emitted as data frames.
- Trust is process-scoped: clients must explicitly trust the configured MITM CA, and the MITM upstream client can be given a separate upstream CA bundle.
- The MITM emits in-process capture metadata plus semantic `ExpectedEventRequest::Event`, `ToolResult`, and `LlmApiCall` notifications for known inference exchanges.
- CLI surface: `llm-api-proxy raw-tls-mitm --ca-cert <PEM> --ca-key <PEM> --route <HOST=UPSTREAM_BASE_URL[,backend=CUSTOM_BACKEND]> [--notification-socket <SOCK>]`.
- Launcher surface: `llm-api-proxy raw-tls-mitm-launch --origin <IP:PORT> --out-dir <DIR> --route <HOST=UPSTREAM_BASE_URL[,backend=CUSTOM_BACKEND]> [--notification-socket <SOCK>] [--upstream-ca-cert <PEM>] [--shim <PATH>] [--inject-node-extra-ca] [--inject-curl-ca] [--inherit-child-stdio] -- <child> ...`.
- `raw-tls-mitm-launch` generates per-session CA material in `--out-dir`, starts the raw TLS MITM through the library path, injects the command-trace shim into the child, sets `AH_CMDTRACE_CONNECT_REDIRECTS=<origin>=<local-mitm-listener>`, optionally injects Node/curl-style CA env, writes `launcher.json`, `captures.ndjson`, `child.stdout.log`, `child.stderr.log`, and full plaintext request/response artifacts under `plaintext/`, and stops the local MITM task after the child exits.
- Plaintext launcher artifacts use stable numbered files under `--out-dir/plaintext/`: `0001.request.txt` contains the decoded request line and headers, `0001.request.body` contains exact request body bytes, `0001.response.txt` contains upstream response status and headers, and `0001.response.body` contains exact response body bytes. Streaming/SSE responses append body chunks as they are relayed, so the `.response.body` file is complete by the end of the exchange.
- `ah` direct launchers expose `--no-monitoring`; monitoring is enabled by default and uses transparent request capture when the required wrapper/shim/origin data are available.
- `ah agent record` can create and advertise a recorder-visible notification socket for supported `ah agent start --agent <agent> ...` runs, and `ah agent start` can wrap the final third-party agent process with `raw-tls-mitm-launch` when that socket is present.
- AHR recordings now include a monitoring capability event plus `LlmRequest` events converted from MITM `LlmApiCall` notifications, with normalized token usage and raw provider usage JSON.
- `ah-command-trace-e2e-tests::shim_redirects_https_child_to_raw_tls_mitm_and_local_upstream`
  proves the production-intended path end to end without real providers:
  a child helper process is launched under the real command-trace shim, its
  TCP `connect()` to an origin IP/port is redirected with
  `AH_CMDTRACE_CONNECT_REDIRECTS`, the child trusts only a process-local MITM CA
  PEM, `llm-api-proxy::mitm::TlsMitmProxy` forwards to a local HTTPS upstream,
  and both MITM capture metadata and `ExpectedEventRequest::LlmApiCall` are
  observed.
- `ah-command-trace-e2e-tests::raw_tls_mitm_launcher_runs_child_under_shim_redirect_and_writes_artifacts`
  proves the operator-facing launcher path end to end against a local fake
  HTTPS upstream. The child receives CA trust through injected curl-style env,
  connects to the original origin socket, is redirected by the real shim to the
  launcher-managed MITM listener, receives the fake upstream response, and the
  launcher writes capture/output artifacts under `--out-dir`, including
  plaintext request/response files that contain the fake local request and
  response payloads.
- `ah-command-trace-e2e-tests::transparent_request_capture_ahr_matrix_records_llm_requests`
  proves the AHR production path against a local, no-provider matrix shaped
  like Claude, Codex, Cursor, Gemini, OpenCode, and Grok traffic. Each case runs
  through `ah agent record`, `raw-tls-mitm-launch`, command-trace connect
  redirection, scoped CA injection, provider-shaped local TLS upstream
  pass-through for non-LLM traffic, custom-backend routing for inference
  traffic, and AHR `LlmRequest` persistence with normalized token usage.
- `ah-command-trace-e2e-tests::no_monitoring_ahr_records_degraded_capability_without_llm_events`
  proves the degraded `--no-monitoring` AHR capability profile does not emit
  request-capture-derived `LlmRequest` records.
- `ah-tui::snapshot_indicator_{claude_print,codex,cursor,gemini,opencode}_transparent_request_capture`
  extends the real third-party client snapshot/AHR matrix so the agents are
  exercised without their official provider base URL override. The tests use
  transparent request capture with local provider-shaped pass-through, assert
  snapshot/event-fusion behavior through the existing per-agent structural
  validators, and require the AHR recording to contain full monitoring
  capabilities plus token-usage-bearing `LlmRequest` records.
- `ah-tui::test_grok_monitoring_capability_full` covers Grok Build through the
  direct `ah grok` launcher with transparent request capture, xAI/Grok routes,
  full monitoring capability metadata, and token-bearing `LlmRequest` records.
- AntiGravity coverage uses its real Cloud Code wire shape, including bootstrap,
  model catalog, OAuth/user-info, Unleash initialization, wrapped Gemini SSE,
  and native `write_to_file` execution. Hermetic routes keep synthetic
  credentials local while the production provider model keeps auth and feature
  hosts forward-only.
- `ah-tui::snapshot_indicator_{claude,codex,cursor,gemini,opencode}_agent_start_transparent_request_capture`
  runs the same transparent-capture checks through
  `ah agent record -- ah agent start --agent <agent> ...`, covering the
  non-direct-launcher surface and proving the recorder notification socket
  activates the final process wrapper there as well.
- `ah-tui::snapshot_indicator_grok_agent_start_transparent_request_capture`
  covers the same Grok transparent-capture path through
  `ah agent record -- ah agent start --agent grok ...`.

Example local/fake usage:

```bash
llm-api-proxy raw-tls-mitm-launch \
  --origin 127.0.0.1:443 \
  --out-dir /tmp/ah-raw-mitm-session \
  --route api.test.local=https://localhost:9443 \
  --upstream-ca-cert /tmp/fake-upstream-ca.pem \
  --inject-curl-ca \
  -- curl --resolve api.test.local:443:127.0.0.1 https://api.test.local/v1/messages
```

Manual third-party agent smoke tests:

```bash
# Default: AH raw TLS MITM launcher through the command-trace connect shim.
just test-mitm-claude
just test-mitm-agent claude ah

# mitmproxy local mode, scoped to the exact launched process PID.
just test-mitm-claude mitmproxy-local

# mitmproxy reverse listener reached through the command-trace connect shim.
just test-mitm-claude mitmproxy-connect
```

The helper runs a tiny prompt (`Say hi.` by default), writes artifacts under
`.mitmproxy/agent-smoke/<agent>/<timestamp>-<mode>/`, and prints that directory
at the end even if the agent or MITM setup fails. The prompt can be overridden
with `AH_MITM_PROMPT`.
In default `ah` mode, readable plaintext request/response logs are printed as
`<capture-output-directory>/plaintext`.

Supported live smoke agents are `claude`, `codex`, `cursor`, `gemini`,
`opencode`, and `grok`. Node-family clients use `NODE_EXTRA_CA_CERTS`;
Rust/native clients such as Grok use native connect redirection plus
curl/OpenSSL-style CA environment where supported. All live smokes remain
best-effort because effective provider hosts, CA trust behavior, auth mode,
and model availability depend on the installed agent and local configuration.

Connect-shim modes route a literal origin socket address. By default the helper
resolves the configured provider host to one IPv4 address and redirects
`<resolved-ip>:443`. Override this when DNS or provider selection differs:

```bash
ORIGIN=93.184.216.34:443 \
ROUTE=api.anthropic.com=https://api.anthropic.com \
just test-mitm-claude ah
```

Useful environment variables:

- `ORIGIN` / `AH_MITM_ORIGIN`: exact `IP:PORT` socket address for shim redirection.
- `ROUTE` / `AH_MITM_ROUTE`: `host=https://upstream` route for raw MITM and mitmproxy-connect.
- `AH_MITM_HOST`: provider hostname to resolve when `ROUTE` is not supplied.
- `AH_MITM_UPSTREAM`: upstream base URL used to synthesize `ROUTE`.
- `AH_MITM_AGENT_BIN`: agent binary override.
- `AH_MITM_AGENT_CMD`: full child command override, shell-split by the helper.
- `LLM_API_PROXY` / `AH_LLM_API_PROXY_BIN`: `llm-api-proxy` binary override.
- `AH_COMMAND_TRACE_SHIM` / `AH_MITM_SHIM`: command-trace shim library override.
- `AH_MITM_OUT_BASE`: base directory for smoke-test artifacts.
- `AH_MITM_TIMEOUT`: child timeout in seconds; `0` disables the timeout.

## Limitations

- HTTP/2 support covers request acceptance, authority-based routing, bounded request-body collection, upstream forwarding, and streamed response relay. It does not yet implement provider-specific event fusion or advanced HTTP/2 tuning.
- HTTP/1.1 still handles one request per TLS connection; HTTP/1.1 keep-alive reuse is not supported yet.
- Request bodies require `Content-Length`; chunked request bodies are rejected.
- HTTP/2 request bodies are currently collected up to the same bounded body limit before upstream forwarding; streaming request upload remains follow-up work.
- **Unsupported-protocol observations downgrade capture capability, and fail closed for third-party grants.** The protocol gaps above (HTTP/1.1 keep-alive not reused, chunked request bodies rejected, HTTP/2 request bodies bounded rather than streamed, no streaming request upload, no upstream HTTP/2) are not silent: when the MITM observes a request that exercises an unsupported protocol feature — so the body cannot be fully collected and scanned/parsed — it downgrades the session's `event_fusion` and `llm_request_capture` to `degraded` for that exchange rather than reporting `full` over an unobserved body. Under a `third_party_no_store` trust class the same observation is **fail-closed**: the offending request is **blocked** (and the grant fails if the gap is structural) rather than forwarded with degraded capture, because a body the proxy cannot fully scan could carry an unshielded secret or bypass the residency/budget gates. See [AHR-Event-Fusion → Monitoring Modes and Capabilities](../../../specs/AHR-Event-Fusion.md#monitoring-modes-and-capabilities) and [LLM-Request-Capture → Monitoring Capability Model](../../../specs/LLM-Request-Capture.md#monitoring-capability-model).
- Response bodies are streamed to clients and capture metadata records byte counts. `ExpectedEventRequest::LlmApiCall` includes model, message count, tool-call detection, token counts, raw usage JSON, and a bounded response summary.
- Routing is an explicit host-to-upstream table. Provider auto-discovery and full SNI-driven certificate selection are not implemented yet.
- This path does not yet reuse the existing provider conversion pipeline for OpenAI/Anthropic request/response translation.
- The end-to-end test uses a small Rust TLS client helper and a local HTTPS
  upstream. It proves shim redirection, scoped CA trust, MITM forwarding, and
  event emission. Focused raw MITM tests now additionally exercise HTTP/2
  client-to-MITM forwarding and SSE-style multi-chunk response observation.
- The command-trace shim redirects literal socket addresses seen by
  `connect(2)`. Hostname policy, DNS-aware routing, and macOS `extended connect syscall`
  interception remain follow-up work.
- `raw-tls-mitm-launch` remains the underlying wrapper implementation. It does
  not install a global CA. Provider IP discovery is still launcher-side
  best-effort and depends on local DNS matching the agent's resolution.
- The manual `test-mitm-*` commands are not part of CI and may spend provider
  budget. They are intended for authenticated local smoke tests only.
- The mitmproxy modes use `scripts/mitm_dump_addon.py` and write plaintext
  request/response bodies when mitmproxy successfully intercepts the agent
  traffic. Default `ah` mode writes its plaintext artifacts under
  `<capture-output-directory>/plaintext`.
- **The `plaintext/` artifact writer is a local-debugging capability only and MUST be
  structurally unreachable for third-party BYOS sessions (round-3 N8).** The plaintext
  request/response artifacts under `--out-dir/plaintext/` (and the mitmproxy-mode plaintext
  dumps) are intended for local debugging. They are **dangerous if a smoke/test preset is
  reused in a third-party grant session**, where sensitive MCP/provider payloads would be
  written to disk and could be picked up by AHR, crash reports, support bundles, or repo
  artifacts. The plaintext writer is therefore gated behind a **session-trust-class check**,
  not merely a runtime flag: for a `third_party_no_store` session the writer is
  **rejected at config/type-validation time** (a config or preset that selects a plaintext
  `--out-dir/plaintext/` path fails before launch), **asserted absent at boot** (a
  registered plaintext writer aborts a `third_party_no_store` launch, fail-closed), and
  covered by **sentinel scans** over the filesystem, support bundle, logs, traces, and crash
  dumps. See [Third-Party-Web-Integration.md → Data handling, no-store, and redaction](../../../platform/specs/Third-Party-Web-Integration.md#data-handling-no-store-and-redaction).
  A conformance test that reuses a plaintext-writing smoke preset under a third-party grant
  MUST fail at config-validation or boot and MUST NOT write any `plaintext/` artifact.
- **Plaintext writer byte semantics: export-safe (post-policy, post-shielding) bytes by
  default.** For every session where the writer is permitted at all, its inputs are the
  **post-policy, post-shielding export-safe** request/response bytes — i.e. the bytes after
  Outbound Secret Shielding tokenization and payload-redaction policy have been applied, the
  same shielded form persisted to AHR — **not** the raw pre-shielding bytes. Writing the raw
  pre-shielding cleartext is available **only** under an explicit **owner-local
  unsafe-debug mode** (a deliberate opt-in that is unavailable to any third-party trust class
  and never selectable by a shared/exported preset). Regardless of mode, the `plaintext/`
  directory is **excluded from support bundles and crash dumps by default for all sessions**:
  bundle/crash-dump collection MUST skip `plaintext/` unless the owner explicitly opts a
  local bundle into including it, so sensitive payloads do not leak through diagnostics even
  for trusted local sessions. Sentinel scans over support bundles, logs, traces, and crash
  dumps assert no `plaintext/` bytes are present by default.
- Auto-resolved connect-shim origins are best-effort because real provider DNS
  can return multiple IPs and agents may resolve a different address. Use
  `ORIGIN=IP:PORT` for deterministic manual runs.
- `mitmproxy-connect` currently supports one explicit upstream route and is
  intended as a manual compatibility path, not a production supervisor.

## Follow-up for provider-grade use

- Add upstream HTTP/2 coverage with a real local HTTP/2 upstream, not only HTTP/2 client-to-MITM.
- Stream request bodies and expand provider-specific request parsing beyond the currently supported inference endpoint classifiers.
- Add dynamic per-SNI certificate issuance/cache once multiple real provider hosts are routed through one listener.
- Improve agent/provider route discovery, DNS/origin discovery, lifecycle
  supervision, and compatibility probes for each supported agent runtime.
- Associate MITM-captured calls with Agent Harbor sessions instead of using origin host as the interim session identifier.

## See also

- [SC8-In-VM-Recording.md](../../../specs/SC8-In-VM-Recording.md) — the in-VM recorder milestone. SC17 ships the image bake (`/usr/local/share/ah-mitm/ca.pem`) + the recorder env-var injection skeleton (`mitm_proxy_listen` / `mitm_proxy_env`); the actual in-VM `TlsMitmProxy` startup is gated behind `AH_IN_VM_MITM_ENABLE=1` while the local proxy crate stabilizes.
- [AHR-Event-Fusion.md](../../../specs/AHR-Event-Fusion.md) — the contract for `LlmRequest` events the MITM emits into the AHR stream.
- [Command-Execution-Tracing.md](../../../specs/Command-Execution-Tracing.md) — the command-trace shim the MITM launcher injects into the child to redirect TCP connects.


---

Archived milestone status record. See the [Org successor](../../../milestones/LLM-API-Proxy-MITM.milestones.org) and the [migration inventory](README.md).

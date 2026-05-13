# LLM API Proxy Raw TLS MITM Status

**Status**: Milestone 6 prototype launcher/wrapper implemented
**Date**: 2026-05-13

## Implemented

- `llm-api-proxy` now has an AH-owned raw TLS MITM library component for redirected HTTPS TCP connections.
- The listener accepts local TCP, terminates TLS with local CA material, negotiates ALPN for `h2` and `http/1.1`, routes HTTP/1.1 by `Host` and HTTP/2 by `:authority`, forwards to an explicit upstream base URL, and returns the upstream response.
- The raw MITM path accepts HTTP/2 TLS client requests and can forward them to the configured local upstream using the MITM's upstream HTTP client. The focused tests prove client-to-MITM HTTP/2 while the local upstream remains a minimal HTTPS HTTP/1.1 server.
- Upstream response bodies are relayed as streams for HTTP/1.1 and HTTP/2 downstream clients. HTTP/1.1 downstream responses use chunked transfer encoding; HTTP/2 downstream responses are emitted as data frames.
- Trust is process-scoped: clients must explicitly trust the configured MITM CA, and the MITM upstream client can be given a separate upstream CA bundle.
- The MITM emits in-process capture metadata and can emit existing `ExpectedEventRequest::LlmApiCall` notifications for completed exchanges.
- CLI surface: `llm-api-proxy raw-tls-mitm --ca-cert <PEM> --ca-key <PEM> --route <HOST=UPSTREAM_BASE_URL>`.
- Prototype launcher surface: `llm-api-proxy raw-tls-mitm-launch --origin <IP:PORT> --out-dir <DIR> --route <HOST=UPSTREAM_BASE_URL> [--upstream-ca-cert <PEM>] [--shim <PATH>] [--inject-node-extra-ca] [--inject-curl-ca] -- <child> ...`.
- `raw-tls-mitm-launch` generates per-session CA material in `--out-dir`, starts the raw TLS MITM through the library path, injects the command-trace shim into the child, sets `AH_CMDTRACE_CONNECT_REDIRECTS=<origin>=<local-mitm-listener>`, optionally injects Node/curl-style CA env, writes `launcher.json`, `captures.ndjson`, `child.stdout.log`, `child.stderr.log`, and full plaintext request/response artifacts under `plaintext/`, and stops the local MITM task after the child exits.
- Plaintext launcher artifacts use stable numbered files under `--out-dir/plaintext/`: `0001.request.txt` contains the decoded request line and headers, `0001.request.body` contains exact request body bytes, `0001.response.txt` contains upstream response status and headers, and `0001.response.body` contains exact response body bytes. Streaming/SSE responses append body chunks as they are relayed, so the `.response.body` file is complete by the end of the exchange.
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

Supported agents are `claude`, `codex`, `opencode`, and `cursor`. Claude is the
primary supported runtime because process-scoped CA trust is injected with
`NODE_EXTRA_CA_CERTS`. Codex, OpenCode, and Cursor are best-effort because their
effective provider host and CA trust behavior depend on the installed agent,
auth mode, and local configuration.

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
- Response bodies are streamed to clients and capture metadata records byte counts, but `ExpectedEventRequest::LlmApiCall` still uses only a bounded response summary and does not parse/fuse provider SSE/tool-call events yet.
- Routing is an explicit host-to-upstream table. Provider auto-discovery and full SNI-driven certificate selection are not implemented yet.
- This path does not yet reuse the existing provider conversion pipeline for OpenAI/Anthropic request/response translation.
- The end-to-end test uses a small Rust TLS client helper and a local HTTPS
  upstream. It proves shim redirection, scoped CA trust, MITM forwarding, and
  event emission. Focused raw MITM tests now additionally exercise HTTP/2
  client-to-MITM forwarding and SSE-style multi-chunk response observation.
- The command-trace shim redirects literal socket addresses seen by
  `connect(2)`. Hostname policy, DNS-aware routing, and macOS `extended connect syscall`
  interception remain follow-up work.
- `raw-tls-mitm-launch` is intentionally opt-in and local/prototype scoped. It
  does not install a global CA, does not discover provider IPs, does not modify
  `ah agent start`, and does not provide an interactive supervisor for long-lived
  production agent sessions.
- The manual `test-mitm-*` commands are not part of CI and may spend provider
  budget. They are intended for authenticated local smoke tests only.
- The mitmproxy modes use `scripts/mitm_dump_addon.py` and write plaintext
  request/response bodies when mitmproxy successfully intercepts the agent
  traffic. Default `ah` mode writes its plaintext artifacts under
  `<capture-output-directory>/plaintext`.
- Auto-resolved connect-shim origins are best-effort because real provider DNS
  can return multiple IPs and agents may resolve a different address. Use
  `ORIGIN=IP:PORT` for deterministic manual runs.
- `mitmproxy-connect` currently supports one explicit upstream route and is
  intended as a manual compatibility path, not a production supervisor.

## Follow-up for provider-grade use

- Add upstream HTTP/2 coverage with a real local HTTP/2 upstream, not only HTTP/2 client-to-MITM.
- Stream request bodies and fuse SSE/tool-call events into the existing expected-event extraction path.
- Add dynamic per-SNI certificate issuance/cache once multiple real provider hosts are routed through one listener.
- Promote the `raw-tls-mitm-launch` prototype into `ah agent start` only after
  adding agent/provider configuration, DNS/origin discovery, lifecycle
  supervision, capture-to-session association, and compatibility probes for
  each supported agent runtime.
- Associate MITM-captured calls with Agent Harbor sessions instead of using origin host as the interim session identifier.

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
- `raw-tls-mitm-launch` generates per-session CA material in `--out-dir`, starts the raw TLS MITM through the library path, injects the command-trace shim into the child, sets `AH_CMDTRACE_CONNECT_REDIRECTS=<origin>=<local-mitm-listener>`, optionally injects Node/curl-style CA env, writes `launcher.json`, `captures.ndjson`, `child.stdout.log`, and `child.stderr.log`, and stops the local MITM task after the child exits.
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
  launcher writes capture/output artifacts under `--out-dir`.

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

## Follow-up for provider-grade use

- Add upstream HTTP/2 coverage with a real local HTTP/2 upstream, not only HTTP/2 client-to-MITM.
- Stream request bodies and fuse SSE/tool-call events into the existing expected-event extraction path.
- Add dynamic per-SNI certificate issuance/cache once multiple real provider hosts are routed through one listener.
- Promote the `raw-tls-mitm-launch` prototype into `ah agent start` only after
  adding agent/provider configuration, DNS/origin discovery, lifecycle
  supervision, capture-to-session association, and compatibility probes for
  each supported agent runtime.
- Associate MITM-captured calls with Agent Harbor sessions instead of using origin host as the interim session identifier.

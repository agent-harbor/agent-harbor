# LLM API Proxy Raw TLS MITM Status

**Status**: Milestone 4 end-to-end shim redirection path implemented
**Date**: 2026-05-13

## Implemented

- `llm-api-proxy` now has an AH-owned raw TLS MITM library component for redirected HTTPS TCP connections.
- The listener accepts local TCP, terminates TLS with local CA material, parses one HTTP/1.1 request, routes by `Host`, forwards to an explicit upstream base URL, and returns the upstream response.
- Trust is process-scoped: clients must explicitly trust the configured MITM CA, and the MITM upstream client can be given a separate upstream CA bundle.
- The MITM emits in-process capture metadata and can emit existing `ExpectedEventRequest::LlmApiCall` notifications for completed exchanges.
- CLI surface: `llm-api-proxy raw-tls-mitm --ca-cert <PEM> --ca-key <PEM> --route <HOST=UPSTREAM_BASE_URL>`.
- `ah-command-trace-e2e-tests::shim_redirects_https_child_to_raw_tls_mitm_and_local_upstream`
  proves the production-intended path end to end without real providers:
  a child helper process is launched under the real command-trace shim, its
  TCP `connect()` to an origin IP/port is redirected with
  `AH_CMDTRACE_CONNECT_REDIRECTS`, the child trusts only a process-local MITM CA
  PEM, `llm-api-proxy::mitm::TlsMitmProxy` forwards to a local HTTPS upstream,
  and both MITM capture metadata and `ExpectedEventRequest::LlmApiCall` are
  observed.

## Limitations

- HTTP/1.1 only. HTTP/2 and ALPN negotiation are not implemented yet.
- One request per TLS connection is handled; keep-alive reuse is not supported yet.
- Request bodies require `Content-Length`; chunked request bodies are rejected.
- Response bodies are buffered before being returned; provider-grade streaming and SSE event fusion are follow-up work.
- Routing is an explicit host-to-upstream table. Provider auto-discovery and full SNI-driven certificate selection are not implemented yet.
- This path does not yet reuse the existing provider conversion pipeline for OpenAI/Anthropic request/response translation.
- The end-to-end test uses a small Rust TLS client helper and a local HTTPS
  upstream. It proves shim redirection, scoped CA trust, MITM forwarding, and
  event emission, but it does not yet exercise real provider SDK HTTP/2/SSE
  behavior.
- The command-trace shim redirects literal socket addresses seen by
  `connect(2)`. Hostname policy, DNS-aware routing, and macOS `extended connect syscall`
  interception remain follow-up work.

## Follow-up for provider-grade use

- Add ALPN and HTTP/2 upstream/downstream support for modern LLM SDKs.
- Stream request and response bodies and fuse SSE/tool-call events into the existing expected-event extraction path.
- Add dynamic per-SNI certificate issuance/cache once multiple real provider hosts are routed through one listener.
- Wire redirected connections from the command-trace shim into production `llm-api-proxy` config beyond the focused e2e harness.
- Associate MITM-captured calls with Agent Harbor sessions instead of using origin host as the interim session identifier.

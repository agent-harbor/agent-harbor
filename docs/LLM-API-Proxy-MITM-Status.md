# LLM API Proxy Raw TLS MITM Status

**Status**: Milestone 3 narrow path implemented
**Date**: 2026-05-13

## Implemented

- `llm-api-proxy` now has an AH-owned raw TLS MITM library component for redirected HTTPS TCP connections.
- The listener accepts local TCP, terminates TLS with local CA material, parses one HTTP/1.1 request, routes by `Host`, forwards to an explicit upstream base URL, and returns the upstream response.
- Trust is process-scoped: clients must explicitly trust the configured MITM CA, and the MITM upstream client can be given a separate upstream CA bundle.
- The MITM emits in-process capture metadata and can emit existing `ExpectedEventRequest::LlmApiCall` notifications for completed exchanges.
- CLI surface: `llm-api-proxy raw-tls-mitm --ca-cert <PEM> --ca-key <PEM> --route <HOST=UPSTREAM_BASE_URL>`.

## Limitations

- HTTP/1.1 only. HTTP/2 and ALPN negotiation are not implemented yet.
- One request per TLS connection is handled; keep-alive reuse is not supported yet.
- Request bodies require `Content-Length`; chunked request bodies are rejected.
- Response bodies are buffered before being returned; provider-grade streaming and SSE event fusion are follow-up work.
- Routing is an explicit host-to-upstream table. Provider auto-discovery and full SNI-driven certificate selection are not implemented yet.
- This path does not yet reuse the existing provider conversion pipeline for OpenAI/Anthropic request/response translation.

## Follow-up for provider-grade use

- Add ALPN and HTTP/2 upstream/downstream support for modern LLM SDKs.
- Stream request and response bodies and fuse SSE/tool-call events into the existing expected-event extraction path.
- Add dynamic per-SNI certificate issuance/cache once multiple real provider hosts are routed through one listener.
- Wire redirected connections from the command-trace shim into production `llm-api-proxy` config.
- Associate MITM-captured calls with Agent Harbor sessions instead of using origin host as the interim session identifier.

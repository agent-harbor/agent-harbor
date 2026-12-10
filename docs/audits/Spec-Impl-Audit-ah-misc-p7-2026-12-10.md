# Spec-vs-implementation audit: ah-misc part 7/7, 2026-12-10

Cloud task `audit-ah-misc-p7`. Group `ah-misc`, part 7 of 7: REST-Service
(Tech-Stack only), Schemas, VM-Orchestration. Method: code and spec reading,
`rg`, `git log` and `git blame` over the tip's tree; nothing was built or run.
Each finding was de-duplicated against `issues/` at the tip, resolved issues
(`git log -S -- issues/`), `milestones/` (including the 2026-11-25 Spec Review
Campaign), `*.status.md`, `docs/audits/` and the fleet's unlanded
`origin/audit/*` branches.

Classes: implemented / DIFFERS / MISSING / UNSPECIFIED / CONTRADICTS.

## SHAs read

| Repository | Ref | SHA |
|---|---|---|
| agent-harbor/agent-harbor | `origin/agents` (specs and code) | `e6e2e741a2737f44754b779569f06912d4ad78c5` (cited `@e6e2e741a`) |

## Summary

| Document | Statements | impl | DIFFERS | MISSING | UNSPEC | CONTRA | Issues filed |
|---|---|---|---|---|---|---|---|
| specs/REST-Service/Tech-Stack.md | 17 | 15 | 2 | 0 | 2 | 0 | 1 |

## specs/REST-Service/Tech-Stack.md

Read in full (75 lines). Code: `crates/ah-rest-server/Cargo.toml`,
`crates/ah-rest-server/src/{config.rs,server.rs,acp/*,handlers/openapi.rs}`,
`crates/ah-cli/src/acp.rs`.

| # | Spec | Statement | Class | Evidence | Record |
|---|---|---|---|---|---|
| 1 | :3 | TLS through rustls | impl | `crates/ah-rest-server/Cargo.toml` `rustls`, `tokio-rustls` (features `tls12`, `ring`) | |
| 2 | :7 | HTTP framework Axum on Tokio/Hyper/Tower | impl | `axum = 0.7`, `hyper`, `tower = 0.5` | |
| 3 | :11-13 | tower-http `CorsLayer`, `TraceLayer`, compression, request IDs | impl | `crates/ah-rest-server/src/server.rs` (`CorsLayer`, `TraceLayer`, `CompressionLayer`, `SetRequestIdLayer`) | |
| 4 | :15-17 | SSE through `axum::response::sse` | impl | `crates/ah-rest-server/src/request_activity.rs` and the SSE handlers | |
| 5 | :19-21 | OpenAPI through utoipa (+ utoipa-axum) and Swagger UI or RapiDoc served directly | impl (partly) | `utoipa = 5`; `/openapi.json` (`handlers::openapi::openapi_spec`), `/docs/` (`handlers::openapi::swagger_ui`, a hand-written page loading swagger-ui-dist from unpkg, `server.rs:4218`). `utoipa-axum` is not a dependency and the `utoipa-swagger-ui` dependency is unused: library choice only, no behaviour differs | not filed |
| 6 | :23-25, :39 | jsonwebtoken with `rust_crypto` | impl | `jsonwebtoken = { version = "10.0", default-features = false, features = ["rust_crypto"] }` | |
| 7 | :27-29 | Rate limiting with `tower::limit::RateLimitLayer` or `tower_governor` | DIFFERS (advisory) | Neither layer is used: `server.rs:1319-1364` wraps a custom `rate_limit_middleware` over `RateLimitState`; `tower_governor = 0.4` is an unused dependency. The text is a recommendation ("Start with ..."), and the behaviour it asks for exists | not filed (advisory library choice; see owner question 1) |
| 8 | :31-33 | tracing + tracing-subscriber + OpenTelemetry | impl | `tracing`, `tracing-subscriber`, `ah-otel` (`crates/ah-otel/src/{span,metrics}.rs`) | |
| 9 | :35-37 | SQLx or rusqlite | impl | `sqlx = 0.8` (`sqlite`, `any`), `rusqlite` | |
| 10 | :39, :43 | rustls features on crates, reqwest with `rustls-tls` | impl | `reqwest = { default-features = false, features = ["rustls-tls", "json", "blocking"] }` | |
| 11 | :45 | `acp` section in the server config, defaults `enabled = false`, `127.0.0.1:3031`, `websocket`, `inherit-rest` | impl | `AcpConfig::default` (`config.rs:2037-2048`), test asserting them (`config.rs:2664-2670`) | |
| 12 | :45, :51-60 | the `[acp]` block's `transport`, `auth_policy`, `connection_limit`, `idle_timeout_secs` are settable in the config | DIFFERS | `TomlAcpConfig` (`config.rs:3272-3280`) has only `enabled`, `bind_addr`; `merge_toml` (`config.rs:3764-3773`) drops the rest silently, and an unparsable `bind_addr` too | `issues/2026-12-10-the-rest-server-acp-config-table-silently-ignores-transport-auth-policy-connection-limit-and-idle-timeout.org` |
| 13 | :45 | `inherit-rest` reuses API key/JWT validation | impl | `acp/transport.rs` `authenticate` (ApiKey / Bearer through `AuthConfig`), `require_authenticated_session` | |
| 14 | :45 | `anonymous` reserved for air-gapped local development | impl | only `ah acp`'s inline stdio access point selects it (`crates/ah-cli/src/acp.rs:1477-1483`) | |
| 15 | :47 | gateway supports `initialize`, `session/new`, `session/list`, `session/load` | impl (understated) | `acp/transport.rs` also serves `authenticate`, `session/prompt`, `session/cancel`, `session/pause`, `session/resume` | Status-line correction 1 |
| 16 | :47 | lifecycle events mirrored as `session/update` from the same event bus as REST SSE | impl | `acp/notify.rs`, `acp/transport.rs` `session/update` | |
| 17 | :62-64 | wiremock for black-box HTTP mocking in tests | impl | `[dev-dependencies] wiremock = "0.6"` | |

UNSPECIFIED (ledger only): the gateway also binds an optional Unix-domain socket
(`AcpConfig::uds_path`) and defaults it for stdio mode (`acp/gateway.rs:57-61`),
and advertises `stdio` in `initialize` when a UDS is configured
(`AcpConfig::transports`); the WebSocket route is `/acp/v1/connect`.

## Status-line corrections

1. `specs/REST-Service/Tech-Stack.md:47`: "currently supports ACP `initialize`,
   `session/new`, `session/list`, and `session/load`" understates the gateway,
   which also serves `authenticate`, `session/prompt`, `session/cancel`,
   `session/pause` and `session/resume` (`crates/ah-rest-server/src/acp/transport.rs`).
2. `milestones/ACP.server.status.md:66` marks the `acp` config section (auth
   policy, transport mode) done; the TOML file reads only `enabled` and
   `bind_addr` (see the Tech-Stack issue).

## Questions for the owner

1. Tech-Stack.md is phrased as library recommendations. Is a custom rate-limit
   middleware (with `tower_governor` an unused dependency) and a hand-written
   Swagger UI page (with `utoipa-swagger-ui` an unused dependency) acceptable,
   or should the document name what is used?

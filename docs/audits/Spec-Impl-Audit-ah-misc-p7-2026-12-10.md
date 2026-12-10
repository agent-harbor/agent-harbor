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
| specs/Schemas/AGENTS.md | 1 | 1 | 0 | 0 | 1 | 0 | 0 (existing record) |
| specs/Schemas/cache-backend.v1.schema.json | 46 | 41 | 1 | 0 | 4 | 0 | 0 (over the cap) |
| specs/Schemas/project-materializer.v1.schema.json | 47 | 36 | 7 (4 groups) | 0 | 4 | 1 | 3 |
| specs/Schemas/fleet-balance-snapshot.v1.schema.json | 48 | 37 | 5 | 0 | 1 | 2 | 4 |
| specs/Schemas/config.schema.json | 34 | 15 | 15 | 1 | 0 | 3 | 1 |
| specs/Schemas/session-events.schema.json + .ingest | 13 | 2 | 0 | 11 | 0 | 0 | 0 (over the cap) |
| specs/Schemas/starting-point-definition.v1.schema.json | 17 | 16 | 1 | 0 | 0 | 0 | 0 (over the cap) |
| specs/VM-Orchestration/VM-Orchestration-Overview.md | 56 | 38 | 11 | 3 | 6 | 2 | 3 |

Issues filed (12, the cap; security first):

1. `issues/2026-12-10-ah-executor-provision-pipes-to-sh-an-installer-from-install-agentharbor-dev-not-the-canonical-install-host.org`
   (DIFFERS, high, security, owner decision)
2. `issues/2026-12-10-ah-executor-provision-verifies-with-a-nonexistent-health-self-check-flag.org` (DIFFERS, medium)
3. `issues/2026-12-10-ah-executor-provision-enroll-passes-an-identity-value-ah-agent-enroll-rejects-and-reports-success.org` (DIFFERS, medium)
4. `issues/2026-12-10-the-config-loader-refuses-the-documented-supported-agents-array-and-drops-the-whole-repository-config.org` (DIFFERS, medium)
5. `issues/2026-12-10-the-fleet-balance-reports-zero-specs-and-plans-waiting-on-the-operator-without-counting-them.org` (DIFFERS, medium)
6. `issues/2026-12-10-the-fleet-balance-counts-every-live-session-as-running-work.org` (DIFFERS, low, owner decision)
7. `issues/2026-12-10-the-fleet-balance-operator-block-says-nothing-waits-while-sessions-wait-in-the-inbox.org` (DIFFERS, low)
8. `issues/2026-12-10-the-fleet-balance-schema-describes-pools-as-only-those-with-ready-work-or-executors.org` (CONTRADICTS, low)
9. `issues/2026-12-10-plain-git-membership-accepts-values-the-materializer-schema-rejects-so-plans-fail-as-schema-violations.org` (DIFFERS, low)
10. `issues/2026-12-10-an-empty-project-plans-an-empty-closure-whose-materialize-can-only-fail-the-schema.org` (DIFFERS, low, owner decision)
11. `issues/2026-12-10-the-materializer-preparer-refuses-build-inputs-with-a-trailing-slash-that-the-schema-allows.org` (DIFFERS, low)
12. `issues/2026-12-10-the-rest-server-acp-config-table-silently-ignores-transport-auth-policy-connection-limit-and-idle-timeout.org` (DIFFERS, low)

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

## specs/Schemas/AGENTS.md

Read in full (1 statement). "All changes to the schema must be validated by
running: `just conf-schema-validate`": the recipe exists (`Justfile:3344`,
`scripts/conf-schema-validate.sh`) and compiles every `specs/Schemas/*.json`
with ajv, then validates the `project-materializer.v1` and `cache-backend.v1`
goldens and the fleet-balance fixtures. Class: implemented. The recipe cannot
run in the dev shell (no `ajv`): already recorded,
`issues/2026-11-18-just-conf-schema-validate-cannot-run-because-the-dev-shell-has-no-ajv.org`.
UNSPECIFIED: the script does not validate the
`starting-point-definition.v1.golden/` documents (see that section).

## specs/Schemas/cache-backend.v1.schema.json

Read in full (941 lines) with all 24 golden documents. Code:
`crates/ah-cache-algebra` (`protocol.rs` serde mirror, `schema.rs`
per-definition validator, `adapter.rs`, `client.rs`, `reference/`,
`conformance.rs`), `crates/ah-reprobuild-cache` (`delivery.rs`, `builder.rs`),
`crates/ah-named-starting-points` (`prepare.rs`, `contraction.rs`,
`delivery.rs`). Tests: `crates/ah-cache-algebra/tests/nsp2_wire_golden.rs`
(every golden against exactly its definition, discrimination, round-trip),
`nsp6_contract_paths.rs`, `nsp7_conformance_revisions.rs`. Line numbers are
the schema's; code paths are at `@e6e2e741a`.

| # | Spec line | Statement (short) | Class | Code evidence | De-dup |
|---|---|---|---|---|---|
| 1 | 2-4 | draft 2020-12, `$id`, title | IMPLEMENTED | schema.rs:19-20 embeds bytes; `jsonschema::validator_for` (schema.rs:85) compiles it for all 17 definitions (cached_validator :88-97, exercised by nsp2_wire_golden.rs:96-145) | – |
| 2 | 5 | one request on stdin, one response on stdout | IMPLEMENTED | adapter.rs:140 `serve` (reads all stdin, writes one JSON + `\n`); client.rs:79 `ProcessTransport::exchange` | – |
| 3 | 5 | a document is validated against the definition of its operation and direction | IMPLEMENTED | schema.rs:100 `validate`, :114 `validate_response` (error → `error_response`); adapter.rs:56 (request), :111 (own response); client.rs:162 (response) | – |
| 4 | 5 | describe reports schema_version = 3 (rev 2: contract.paths; rev 3: export.delivery + inspect) | IMPLEMENTED | protocol.rs:35 `SCHEMA_VERSION=3`, :39, :44; reference/mod.rs:702-710 `describe`; Reprobuild delegates (delivery.rs:731) | – |
| 5 | 6-58 | root `anyOf` over all 17 definitions | IMPLEMENTED | schema.rs:51-63 `Definition::all()` = 8 ops × 2 + error = 17, all present under `$defs` | – |
| 6 | 60-62 | `protocol_version` const 1; another version refused `unsupported-protocol-version`, naming the version found | IMPLEMENTED | protocol.rs:21; adapter.rs:44-48; client.rs:157-161; protocol.rs:557-567 message `"cache backend protocol version {found} is not supported; this side speaks [1]"` + `supported_versions`; tests nsp2_wire_golden.rs:229-255, :281-291; conformance.rs:798 `version_refusal` | – |
| 7 | 64-68 | `repository_id` pattern | IMPLEMENTED | not re-checked in Rust (BTreeMap<String,…>); enforced at the seam by schema; same pattern as `project-materializer.v1` and `starting-point-definition.v1` (:46), so AH-produced ids conform | – |
| 8 | 69-73 | `identity` pattern (1-200 chars, alnum first, `._:+-`), "safe as a file name and in logs" | IMPLEMENTED (see Q1) | protocol.rs:47 `MAX_IDENTITY_LEN=200`, :648-656 `valid_identity` (equivalent to the pattern); re-checked where identities become file names: records.rs:169,177, store.rs:114, bundle.rs read_bundle; test nsp2_wire_golden.rs:296-299 (`../escape` refused) | – |
| 9 | 74-78 | `digest` = `sha256:` + 64 lowercase hex | IMPLEMENTED | digest.rs:25-27 `canonical_address`, :36 `file_address` (`{byte:02x}`) | – |
| 10 | 79-83 | `absolute_path`: absolute on the backend's host; incidental, never part of an identity | IMPLEMENTED | produce: reference/mod.rs:337-343 (`is_absolute && is_dir`); export destination :845-850; delivery workspace_root delivery.rs:414-419; `workspace_root` not in `EntryKey` (mod.rs:103-117). Bundle paths of import/inspect are not checked absolute (UNSPECIFIED, harmless) | – |
| 11 | 84-102 | `member` {revision, path}, both required, no extras; path relative, `/`-separated, no empty/`.`/`..` component | IMPLEMENTED | protocol.rs:176-183 `Member` (deny_unknown_fields); path rule enforced by backends: reference/mod.rs:329-336 (`safe_relative_path`, digest.rs:149-157), Reprobuild delivery check_layout delivery.rs:902-909 | – |
| 12 | 103-113 | `members`: propertyNames repository_id, minProperties 1 | IMPLEMENTED | protocol.rs:192 BTreeMap; reference refuses empty (mod.rs:326-328) and an empty contraction (mod.rs:820-824) | – |
| 13 | 114-119 | `mode` enum composable / whole-workspace | IMPLEMENTED | protocol.rs:52-59 `CacheMode` kebab-case | – |
| 14 | 120-140 | `artifact_part` {identity, members, content_digest} | IMPLEMENTED | protocol.rs:204-213 `ArtifactPart` | – |
| 15 | 141-168 | `artifact` all four required; parents "sorted by identity" | IMPLEMENTED | protocol.rs:217-229 (`parents` always serialized); reference/mod.rs:303 `parts.sort()` (derived Ord: identity first) | – |
| 16 | 169-189 | `difference` input (minLength 1), optional repository, required left/right (any) | IMPLEMENTED | protocol.rs:250-263 (`repository` skip_serializing_if None; `left`/`right: Value` always serialized, `null` kept) | – |
| 17 | 190-196 | `identities` minItems 1 | IMPLEMENTED | combine/export params & results; reference refuses empty combine (mod.rs:726-728) | – |
| 18 | 197-239 | `error`: code enum (12), message, optional supported_versions, explanation minItems 1 | IMPLEMENTED | protocol.rs:474-502 `ErrorCode` (12 variants, kebab-case → exact enum strings), :531-544 `ProtocolError`; `incompatible` only built with a non-empty explanation (mod.rs:738-741) | – |
| 19 | 240-260 | describe_request params `{}` only | IMPLEMENTED | protocol.rs:154-156 `DescribeParams` (deny_unknown_fields); client sends `json!({})` (client.rs `describe`) | – |
| 20 | 261-313 | describe_response result {name, version, protocol_versions ≥1 item, schema_version ≥1, mode} | IMPLEMENTED | protocol.rs:159-172 `BackendDescription`; mod.rs:702-710; golden describe.response.json name = `COMPOSABLE_NAME` (mod.rs:132) | – |
| 21 | 314-363 | produce_request params: tenant, members, configuration (object, opaque), toolchain (string map), workspace_root — all required | IMPLEMENTED | protocol.rs:186-200 `ProduceParams`; AH producer prepare.rs:990-1023, :1041-1047 | – |
| 22 | 364-383 | produce_response result = artifact | IMPLEMENTED | `CacheBackend::produce -> Artifact`; mod.rs:381-454 | – |
| 23 | 384-432 | combine request/response | IMPLEMENTED | protocol.rs:232-237; mod.rs:719-743 (`not-composable` for whole-workspace, golden message identical to code :723) | – |
| 24 | 433-501 | compatible request {left,right}; response {compatible, explanation} both required | IMPLEMENTED | protocol.rs:240-247, :266-273; mod.rs:745-780 (`compatible: explanation.is_empty()`) | – |
| 25 | 502-522, 550-556 | contract_request: artifact + excluded required (excluded may be empty) | IMPLEMENTED | protocol.rs:276-288 `ContractParams`; unknown excluded → `unknown-repository` mod.rs:785-790 | – |
| 26 | 523-549 | `paths` {repository, keep (≥1, unique, safe relative dirs, no `.`/`..`)}; "sent only to a backend whose describe reports schema_version 2 or later" | IMPLEMENTED | protocol.rs:296-303 `ContractPaths`; reference check mod.rs:961-992; AH gate contraction.rs:743-750 (`described.schema_version < CONTRACT_PATHS_SCHEMA_VERSION` → rebuild path naming the revision); suite gate conformance.rs:1896-1909; AH `keep` is sorted+deduped (ah-project-materializer/src/protocol.rs:88-98). Cone rule: mod.rs:998-1033 `copy_cone` | – |
| 27 | 565-618 | contract_response oneOf {outcome: contracted, artifact} / {outcome: rebuild, reason} | IMPLEMENTED | protocol.rs:305-318 `#[serde(tag="outcome", rename_all="kebab-case")]`; whole-workspace always rebuild mod.rs:794-800 (golden reason identical) | – |
| 28 | 619-636, 650-656 | export_request: artifacts + destination required | IMPLEMENTED | protocol.rs:321-332; destination absolute + must not exist: mod.rs:844-850 + bundle.rs `create_new(true)`; delivery.rs:401-412 | – |
| 29 | 637-649 | `delivery` {workspace_root}: a bundle of the artifacts, the artifacts' repos' checkouts as the layout holds them, the software, a restore entry, nothing of other repos; a backend that cannot write one answers `delivery-unsupported` | IMPLEMENTED | shipped: mod.rs:831-843 (`DeliveryUnsupported`, golden message identical); Reprobuild: delivery.rs:396-551 (`check_layout` :902 checks revision+path, `SelectionProject` selects only the artifacts' repos, `delivery-unsupported` when no dev shell :426-435); AH gate delivery.rs (nsp crate):267-275 and `DeliveryUnsupported` → `BackendCannotDeliver` :298-307 | – |
| 30 | 665-701 | export_response {bundle, digest, artifacts} | IMPLEMENTED | protocol.rs:444-453; mod.rs:874-878; delivery.rs:546-550 (digest of the tar's bytes) | – |
| 31 | 702-767 | import request {bundle,digest}; response artifacts (≥1 artifact) | IMPLEMENTED | protocol.rs:456-471; mod.rs:881-906; Reprobuild refuses a delivery bundle with `invalid-request` (delivery.rs:752-758) | – |
| 32 | 768-801 | inspect_request {bundle,digest}; "verify against its digest and the backend's own validity check, read its manifest, writing nothing a backend or a target keeps" | IMPLEMENTED (see Q3) | reference mod.rs:908-956 (`read_bundle` digest check bundle.rs:153-163, `check_bundle` :655-698, no unpack); Reprobuild delivery.rs:608-728 (digest :611-616, scratch tempdir, `repro bundle inspect`); trait default `unknown-operation` for earlier revisions backend.rs:41 | – |
| 33 | 802-834 | manifest `backend` {name, version, mode} | IMPLEMENTED | protocol.rs:362-371 `BundleBackend`; mod.rs:943-947 from bundle index | – |
| 34 | 836-851 | `tenant`, `artifacts` (≥1), `repositories`, `software` required | IMPLEMENTED | protocol.rs:415-431; reference: one tenant else `bundle-invalid` (mod.rs:925-938), artifacts sorted (:939-941), repositories empty, software false; Reprobuild: sorted (BTreeMap keys / `artifacts_of` sort+dedup, delivery.rs:557-593) | – |
| 35 | 852-876 | `roots` [{role ∈ workspace/store/action-cache/software/home, path absolute}] required | IMPLEMENTED | protocol.rs:374-398 `RootRole` kebab-case, `BundleRoot`; delivery.rs:867-890 `roots_of` (absolute check, BTreeSet ⇒ sorted by (role, path)); AH re-checks `normal_absolute` (nsp delivery.rs:717) | – |
| 36 | 877-898 | `restore` {entry, requires}: entry relative to unpacked root, run with no args as administrator, verifies before it writes into any root | IMPLEMENTED | protocol.rs:401-411; delivery.rs:721-724 (`RESTORE_ENTRY`), :1018-1073 (repro `restore.sh` verifies before writing, activation installed after); AH `safe_entry` (nsp delivery.rs:704, :839) | – |
| 37 | 878 | "requires lists the commands the target must already have" | DIFFERS (low) | delivery.rs:892-898 `requires()` vs `restore_script` :1044 (`dirname` unconditionally), :1046-1048 (`chmod`, `ln` when bootstrap), :1060 (`tail` on failure) | not filed: over the cap (G-cb1) |
| 38 | 899-902 | `activate`: absolute path on target of a script that, sourced, sets the build environment | IMPLEMENTED | delivery.rs:452-462 (`home.join(ACTIVATE)`), inspect check :680-689 | – |
| 39 | 904-911 | inspect result required list (restore/activate optional) | IMPLEMENTED | protocol.rs:434-440 `skip_serializing_if = "Option::is_none"` | – |
| 40 | 922-941 | error_response: protocol_version + error required; operation echoes the request's name even if undefined, absent when none | IMPLEMENTED | adapter.rs:43 (`named` taken before any check), :46-54, :126 `failure`; protocol.rs:606-621 `Response` (`operation: Option<String>`); goldens unknown-operation / unsupported-version; test nsp2_wire_golden.rs:250-279 | – |
| 41 | 5, golden dir | one golden per definition; each validates against exactly its own definition | IMPLEMENTED | nsp2_wire_golden.rs:40-81 (list), :96-110 (every definition covered; every file listed), :112-145 (validate + discriminate + negative controls), :147-170 (round-trip) | – |
| 42 | golden contents | golden messages/reasons equal what the code emits | IMPLEMENTED | not-composable mod.rs:723; rebuild reason mod.rs:796-797; delivery-unsupported mod.rs:839; incompatible protocol.rs:580-594; unknown-op protocol.rs:570-577; unsupported-version protocol.rs:557-567 | – |
| 43 | – | production AH calls backends in-process through the trait; schema validation only on the process/wire path and in the suite | UNSPECIFIED | prepare.rs:503-514 `select_backend` (`Box<dyn CacheBackend>`), registry.rs:38; ProcessTransport only used by conformance.rs:373-379 | ledger |
| 44 | – | backend process exit codes 0/1/2 | UNSPECIFIED | adapter.rs:137-155 `serve`; documented only in the Reprobuild bin's rustdoc | ledger |
| 45 | – | `protocol_version` checked as `as_u64()==1` before the schema (a `1.0` is refused as version "1.0") | UNSPECIFIED | adapter.rs:44-48, client.rs:157-161 | ledger |
| 46 | – | `keep` must be sorted (reference refuses unsorted with `invalid-request`); schema only says `uniqueItems` | UNSPECIFIED (schema under-states; NSP md :224 says "sorted") | mod.rs:981-990; test nsp6_contract_paths.rs:357-367 | ledger |

Notes, not filed: a stale rustdoc name (`crates/ah-cache-algebra/src/protocol.rs:162`
names `whole-workspace-default`; the backend reports `ah-whole-workspace`); the
root description's list of revision-3 additions omits the `delivery-unsupported`
code; the goldens hold illustrative values, not real backend output; the
`import`/`inspect` `bundle` path is not checked absolute.

## specs/Schemas/project-materializer.v1.schema.json

Read in full with its golden directory. Code: `crates/ah-project-materializer`
(PM: protocol, schema, adapter, client, preparer, validate, canonical, track),
`crates/ah-git-materializer` (GM, plain-git), `crates/ah-reprobuild-materializer`
(RM). Tests: `crates/ah-project-materializer/tests/{schema_golden.rs,plan_refusals.rs}`
(`test_materializer_schema_golden_v1`), the WA2 e2e tests.

| # | Spec line | Statement (short) | Class | Code evidence | De-dup |
|---|---|---|---|---|---|
| 1 | 5 | One JSON request on stdin, one response on stdout; each document is validated against the definition of its operation and direction, not the permissive root | IMPLEMENTED | PM/schema.rs:76-123 `validator` drops `anyOf` and `$ref`s the definition; adapter.rs:221; client.rs:310,570 | |
| 2 | 6-16 | Root `anyOf` of the 9 definitions | IMPLEMENTED | schema.rs:50-62 `Definition::all`; schema_golden.rs:110-139 (each golden rejected by every other definition) | |
| 3 | 18-21 | `protocol_version` const 1; another version answered `unsupported-protocol-version` | IMPLEMENTED (see #46 for 1.0) | protocol.rs:19; adapter.rs:204-208; protocol.rs:540-548; schema_golden.rs:194-215 | |
| 4 | 22-25 | `config` object, validated by the preparer against describe's `config_schema` | IMPLEMENTED (see note U3) | preparer.rs:318-320 `validate_config`; schema.rs:126-141 | |
| 5 | 26-30 | `repository_id` pattern | IMPLEMENTED (schema at the seam) | GM/membership.rs `valid_id` mirrors it; client schema check | |
| 6 | 31-35 | `project_name` 1..128 | DIFFERS (producer) | GM/membership.rs:176-185 checks no project name | `issues/2026-12-10-plain-git-membership-accepts-values-the-materializer-schema-rejects-so-plans-fail-as-schema-violations.org` |
| 7 | 36-41 | `relative_path`: absolute, `..`, overlap refused by the preparer with a named class | IMPLEMENTED | validate.rs:187-216, 367-396 (`RefusalClass::{AbsolutePath,PathTraversal,OverlappingRoots,InvalidPath}`); tests/plan_refusals.rs | |
| 8 | 42-47 | `path_prefix`: no empty, `.`, `..`, `.git` component; one trailing `/` allowed | IMPLEMENTED for requests; DIFFERS for `inputs` (#31) | GM/lib.rs:505-515 strips `/` then `classify_path` | |
| 9 | 48-62 | `paths` sent only to a materializer reporting schema_version >= 2 | IMPLEMENTED | preparer.rs:448-459 (`UnsupportedSchemaVersion`); the only senders go through `plan_with_paths` (NSP prepare.rs:930, resolve.rs:213) | |
| 10 | 63-68 | `tracked_branch`: checked where declared and where consumed; the schema "refuses what is never one" | IMPLEMENTED, with one CONTRADICTS edge (#45) | PM/track.rs:184-259; GM/membership.rs `check` → `check_tracked_branches`; RM/lib.rs:170 `track_of`; rest-server workspace_feed_sweep.rs:243 | |
| 11 | 69-73 | `commit`: full SHA-1/SHA-256 | IMPLEMENTED | schema at the seam; producers use `git rev-parse` pins | |
| 12 | 74-78 | `snapshot_id` = sha256 of canonical JSON of the snapshot without its id | IMPLEMENTED (canonical form underspecified, U1) | canonical.rs:65-123; preparer.rs:805-815 `check_snapshot` (on resolve and plan); schema_golden.rs:172-184 | |
| 13 | 79-83 | Capability vocabulary; unknown names unsupported | IMPLEMENTED | capability.rs:27-45; validate.rs:324-336; registry.rs:337-340 | |
| 14 | 84-88 | `invocation_key` pattern; a retry with the same key and plan is idempotent | IMPLEMENTED | invocation.rs:35-56 (`new`, `derived` = `auto-<32 hex>`); preparer.rs:579-631 | |
| 15 | 89-98 | `source` {repository, revision}, closed | IMPLEMENTED | protocol.rs:200-207 `SourceSpec` (deny_unknown_fields) | |
| 16 | 99-119 | `resolution_snapshot` fields, closed; `data` opaque object | IMPLEMENTED | protocol.rs:233-245; preparer only recomputes the id | |
| 17 | 120-150 | `closure_reason` oneOf project/selected/dependency | IMPLEMENTED | protocol.rs:272-287 (`tag="kind"`, kebab-case, deny_unknown_fields); validate.rs:237-282 | |
| 18 | 151-183 | `planned_repository` required id/path/url/commit/depends_on/reasons; `ref`, `credential`, `track` optional | IMPLEMENTED | protocol.rs:300-328 | |
| 19 | 159-163 | `depends_on` uniqueItems | DIFFERS (producer) | GM/membership.rs:71, 168-174 (no duplicate check); GM/lib.rs:430 copies it | `issues/2026-12-10-plain-git-membership-accepts-values-the-materializer-schema-rejects-so-plans-fail-as-schema-violations.org` |
| 20 | 164-168 | `reasons` minItems 1 | IMPLEMENTED | producers build from a non-empty BTreeSet; validate.rs:231-236 | |
| 21 | 169-173 | `credential` is a reference, never a secret, minLength 1 | IMPLEMENTED (reference); DIFFERS (an empty `credential = ""` is not refused) | GM/membership.rs:74 | `issues/2026-12-10-plain-git-membership-accepts-values-the-materializer-schema-rejects-so-plans-fail-as-schema-violations.org` |
| 22 | 174-179 | `track`: affects neither closure nor materialization; absent means none | IMPLEMENTED | protocol.rs:326-327 `#[serde(default)]`; validate.rs and GM `materialize` ignore it | |
| 23 | 184-197 | `catalog_project` name, repositories (uniqueItems), description optional | DIFFERS (uniqueItems, producer) | GM/membership.rs:121, 176-185; GM/lib.rs:451 | `issues/2026-12-10-plain-git-membership-accepts-values-the-materializer-schema-rejects-so-plans-fail-as-schema-violations.org` |
| 24 | 198-207 | `build_input`; "The plain Git adapter has none" | IMPLEMENTED | GM/lib.rs:455 `build_inputs: Vec::new()` | |
| 25 | 208-221 | `required_credential` reference + repositories (minItems 1, unique) | IMPLEMENTED | GM/lib.rs:456-462 (grouped by reference) | |
| 26 | 226-231 | `plan.projects` "as requested; empty when none selected" | IMPLEMENTED (producers echo); the preparer checks only plan ⊆ requested (U4) | GM/lib.rs:444; RM/lib.rs `projects.to_vec()`; validate.rs:167-174 | |
| 27 | 232-236 | `catalog`: every project the snapshot defines | IMPLEMENTED | GM/lib.rs:445-453; RM/lib.rs catalog from `data.projects` | |
| 28 | 237-241 | `repositories`: "Empty only when the request selected no project" | DIFFERS | GM accepts `[projects.p] repositories = []` → empty closure for a non-empty selection | `issues/2026-12-10-an-empty-project-plans-an-empty-closure-whose-materialize-can-only-fail-the-schema.org` |
| 29 | 250-254 | `required_capabilities` unique | IMPLEMENTED | GM/lib.rs:438-441 | |
| 30 | 255-276 | `path_selection`: focus-only, closure unchanged, absent when not requested | IMPLEMENTED | preparer.rs:468-485; GM/lib.rs:473-551; protocol.rs:383-384 | |
| 31 | 267-272 | `inputs`: items are `path_prefix` (a trailing `/` allowed), sorted, unique, none equal to/below a prefix; absent when none | DIFFERS (consumer refuses a trailing `/`) | preparer.rs:494-514 (`input.ends_with('/')`, `classify_path`) | `issues/2026-12-10-the-materializer-preparer-refuses-build-inputs-with-a-trailing-slash-that-the-schema-allows.org` |
| 32 | 278-287 | plan required list; additionalProperties false | IMPLEMENTED | protocol.rs:364-385 (deny_unknown_fields; only `path_selection` skipped when None) | |
| 33 | 289-307 | `materialized_repository`, `dependency_link` | IMPLEMENTED | protocol.rs:407-426; verify.rs:28-89 | |
| 34 | 308-319 | `evidence` kind const `git-head`; checked against the destination before publishing | IMPLEMENTED | protocol.rs:431-443; verify.rs:91-121, `inspect_layout`; preparer.rs:717-721 before `publish` | |
| 35 | 320-350 | `error.code` enum (13 codes) | IMPLEMENTED | protocol.rs:458-508 (same 13, kebab-case) | |
| 36 | 341-346 | `supported_versions` present with unsupported-protocol-version | IMPLEMENTED | protocol.rs:539-548; client.rs:501-507 | |
| 37 | 351-361 | `describe_request`: `params` `{}` closed, `config` optional | IMPLEMENTED | protocol.rs:165-167; client.rs:289-297 | |
| 38 | 362-405 | `describe_response`: required name/version/protocol_versions/platforms(enum)/capabilities/config_schema | IMPLEMENTED | protocol.rs:170-190; preparer.rs:287-325 checks version and platform | |
| 39 | 393-397 | `schema_version`: absent means 1; v2 adds paths, path_selection, unknown-path | IMPLEMENTED | protocol.rs:192-197; GM reports `Some(2)` (lib.rs:167); RM `None` and refuses `paths` (RM/lib.rs:441-448) | |
| 40 | 406-428 | `resolve_request`: `cache_dir` absolute, the only place resolve may write | IMPLEMENTED | preparer.rs:389-406 (`Confinement::Fetch` with the cache as the only writable path); GM/RM refuse a relative `cache_dir` | |
| 41 | 446-476 | `plan_request`: `projects` required; an empty selection asks for the catalog alone | IMPLEMENTED | GM/lib.rs:341-466; consumers rest-server workspace_feed_sweep.rs:215, NSP prepare.rs:924 | |
| 42 | 487-510 | `materialize_request`: `destination` absolute, fresh, empty staging dir; published after verification | IMPLEMENTED | preparer.rs:633-680, 827-839 (`new_staging` creates it), 740-752 `publish` | |
| 43 | 511-540 | `materialize_response`: `repositories` and `evidence` minItems 1 | IMPLEMENTED by the schema check; never satisfiable for an empty closure (F2) | client.rs:570-571 | `issues/2026-12-10-an-empty-project-plans-an-empty-closure-whose-materialize-can-only-fail-the-schema.org` |
| 44 | 541-551 | `error_response`: operation absent when the request named none known | IMPLEMENTED | adapter.rs:203, 209-220 | |
| 45 | 66-67 vs 64 | `tracked_branch` `not` pattern uses `\s`, so it refuses non-ASCII whitespace (e.g. U+00A0) that `git check-ref-format --branch`, and `check_tracked_branch`, accept. The description says the schema refuses only "what is never one" | CONTRADICTS (edge; folded into F1) | track.rs:243-247 refuses only ASCII control, space, `~^:?*[\` | `issues/2026-12-10-plain-git-membership-accepts-values-the-materializer-schema-rejects-so-plans-fail-as-schema-violations.org` |
| 46 | 18-21 | `const: 1` also matches `1.0` under JSON Schema equality, but both seams refuse `1.0` as another version | DIFFERS (edge) | adapter.rs:205 and client.rs:546 (`n.as_u64() == Some(1)`) | not filed: edge, only a non-Rust peer writing `1.0` meets it (ledger, owner question) |
| 47 | golden dir | One request and one response per operation, plus error responses; all validate | IMPLEMENTED | schema_golden.rs:43-139 (also checks that the directory holds no unlisted file); conf-schema-validate.sh:35-41 | |

Row 45 (the `\s` edge of `tracked_branch`) is folded into the plain-git
membership issue's notes. Row 46 (`protocol_version: 1.0`) is not filed: the
same holds for `cache-backend.v1` (its row 45), only a non-Rust peer that writes
the version as a float meets it, and the refusal names the value; it is owner
question 3.

Golden remarks (not findings): the goldens are labelled plain-git but are not a
plain-git transcript (the `resolve` snapshot lacks the `directories` map plain-git
records; `plan.request` sends `paths` against it; `inputs: ["libs/core"]` is
declared by no `path-inputs`). They are used only as schema and round-trip
fixtures, so nothing fails.

## specs/Schemas/fleet-balance-snapshot.v1.schema.json

Read in full (690 lines). Code: `crates/ah-rest-api-contract/src/fleet_balance.rs`
(serde mirror), `crates/ah-fleet-balance` (the model), `crates/ah-rest-server/src/fleet_balance/`
(gathering, providers), `crates/ah-rest-server/src/handlers/fleet_balance.rs`
(GET and SSE), consumers in `crates/ah-background/src/fleet_popup/` and
`webui/shared/src/lib/fleet-summary/model.ts`. Tests:
`crates/ah-rest-api-contract/tests/fleet_balance_fixtures.rs`,
`crates/ah-rest-server/tests/fleet_balance_live.rs`
(`e2e_balance_endpoint_matches_the_schema`), `scripts/conf-schema-validate.sh`.
Not a gap: `near_limit` is absent (FBAL-M4 deliverable open,
`milestones/2026-11-18-Fleet-Balance-Feed.milestones.org:318`); `away_waste` and
`inference` are never produced (optional; Away-Hours.md says nothing is
implemented; remedy kinds are outside the plan).

| # | Schema `path:line` | Statement (short) | Class | Code evidence | De-dup |
|---|---|---|---|---|---|
| 1 | schema:2-3 | draft 2020-12, `$id` | IMPLEMENTED | validators compile with `Draft202012` (`fleet_balance_fixtures.rs:117-121`, `fleet_balance_live.rs:665-676`) | |
| 2 | schema:5 | body of GET /fleet/balance and data of SSE `balance` event | IMPLEMENTED | `handlers/fleet_balance.rs:204` (`get_balance`), `:241` (event, `with_detail(NONE)`) | |
| 3 | schema:5,63-76 | `accounts`/`executors` only with `?detail=`, never in the event | IMPLEMENTED | `FleetBalanceSnapshot::with_detail` (`fleet_balance.rs:164-172`), `BalanceDetail::parse` (`:676-686`), `parse_detail` (`handlers/fleet_balance.rs:107-120`) | |
| 4 | schema:6-16 | root object, `additionalProperties:false`, 7 required | IMPLEMENTED | `#[serde(deny_unknown_fields)]` `FleetBalanceSnapshot` (`fleet_balance.rs:61-103`); required fields non-`Option` | |
| 5 | schema:18-20,497-501 | `at` and every `date_time_utc`: RFC 3339, `Z` suffix | IMPLEMENTED (producer) | `DateTime<Utc>` serializes with `Z`; format asserted in tests. Consumer accepts any offset (UNSPECIFIED, see §4) | |
| 6 | schema:22-26 | `horizon_hours` = `fleet.balance.horizon`, > 0 | DIFFERS | always `BalanceConfig::default()` 5 h: `runtime.rs:2628-2633`, `fleet_balance/mod.rs:110`; key unwritable | recorded: `issues/2026-11-27-the-fleet-balance-and-fleet-capacity-config-keys-cannot-be-written-under-the-fleet-array.org` |
| 7 | schema:27-31 | `sample_interval_seconds` = `fleet.balance.sample-interval`, default 300, integer >= 1 | IMPLEMENTED (default, min 1); config key not read (same as #6) | `whole_seconds_at_least_one` (`balance.rs:122-127`); `config.rs:82` | same record as #6 |
| 8 | schema:28 | event at most once per interval while the state holds | IMPLEMENTED (95% allowance, documented in Balance-Model.md:487-491) | `BalanceThrottle`, `handlers/fleet_balance.rs:35-55` | see §4 wording note |
| 9 | schema:32-48 | `pools` minItems 1, contains `any`; "every pool that has ready work or executors, plus any" | CONTRADICTS (description vs Balance-Model.md:78-81 and code) | `PoolAcc::reported` (`balance.rs:177-183`) reports running/waiting-only pools | `issues/2026-12-10-the-fleet-balance-schema-describes-pools-as-only-those-with-ready-work-or-executors.org`; resolved predecessor `issues/2026-11-26-the-balance-model-reports-pools-with-only-waiting-work.org` (deleted in b5eaf244ac, schema not updated) |
| 10 | schema:49-52 | `total` supplies = sums over pools; throughput = sum of pool throughputs; unknown.accounts fleet-wide; no state | IMPLEMENTED | `apportion` (`balance.rs:331-340,431-457`), `TotalBalance` build (`:384-399`) | |
| 11 | schema:53-59 | `perishable` order: quota entries by `session_hours` desc, then compute by `idle_hours` desc | IMPLEMENTED | `quota_resetting_unused` (`inference.rs:155-156`), `rented_compute_idling` (`balance.rs:607`), concatenation `:401-402` | |
| 12 | schema:77-80 | `operator` block optional | IMPLEMENTED | always `Some` from the model (`balance.rs:109`) | |
| 13 | schema:81-97 | `inference` acquisition block; reason null while open; absent reads as open | IMPLEMENTED in type; never produced (`balance.rs:110` `inference: None`) | `InferenceAcquisition` (`fleet_balance.rs:105-138`) | not a gap: optional; Inference remedies outside the plan's scope (milestone:25-29). See §4 status line and out-of-scope list |
| 14 | schema:98-120 | `away_waste` present only while evidence holds; `away_nights` >= 1; nullable numbers | IMPLEMENTED in type; never produced (`balance.rs:111`) | `AwayWaste` (`fleet_balance.rs:141-154`) | not a gap: Away-Hours.md:12 "Nothing here is implemented"; away evidence is FBAL-M7 / remedy-kind work |
| 15 | schema:123-131 | `sessions` number >= 0; `count` integer >= 0 | IMPLEMENTED | `round2` maps non-finite to 0 (`lib.rs:82-90`); supplies non-negative; counts `u32` | |
| 16 | schema:132-153 | `state` enum of 16 spellings, `+` alphabetical | IMPLEMENTED | `BalanceState` (`fleet_balance.rs:286-336`), `state_of` (`state.rs:94-114`) | |
| 17 | schema:133 | reported state has held for `fleet.balance.window` | IMPLEMENTED (unknown backlog reported at once, documented FBAL-M2 choice) | `StateHysteresis::observe` (`state.rs:214-240`), `balance.rs:79-83` | |
| 18 | schema:154-168 | `pool_balance` closed, 10 required | IMPLEMENTED | `PoolBalance` (`fleet_balance.rs:184-217`) | |
| 19 | schema:170-174 | `pool` id deterministic from normalized features, opaque | IMPLEMENTED | `RequirementClass::new`/`pool_id` (`pools.rs:78-198`) | |
| 20 | schema:175-178 | `label` display name, minLength 1 | IMPLEMENTED | `RequirementClass::label` (`pools.rs:207-222`) | |
| 21 | schema:186-195 | `backlog` B or null when no ready-work source, never 0 | IMPLEMENTED | `ready_known.then(...)` (`balance.rs:347`); `ready_work_known` (`gather.rs:163-164`) | |
| 22 | schema:197-200 | pool `operator` = share of O; absent when unknown | IMPLEMENTED | `operator_shares` (`balance.rs:333-334,348`) | |
| 23 | schema:201-204 | `throughput` = min over present supplies | IMPLEMENTED | `Supplies::throughput` (`state.rs:68-70`) | |
| 24 | schema:208-211 | pool `unknown.executors` = satisfying executors unknown/offline; `accounts` fleet-wide | IMPLEMENTED | `balance.rs:226-262` (structural membership), `:350-355` | |
| 25 | schema:215-224,247-267 | `deficit_sessions` = next supply - throughput, floored 0; null iff balanced/unknown | IMPLEMENTED | `deficit_sessions` (`state.rs:159-174`), `BalanceState::has_deficit` | |
| 26 | schema:227-245 | allOf: null backlog => state `unknown` | IMPLEMENTED | `balance.rs:79-83` | |
| 27 | schema:269-295 | `waiting_on_operator` five kinds (specs awaiting approval, plans awaiting review, initiatives without a manager, inbox, provisional issues) | DIFFERS (specs/plans/initiatives always 0) | `gather.rs:18` doc, `:123-171` sets only `.inbox` and `.issues` | `issues/2026-12-10-the-fleet-balance-reports-zero-specs-and-plans-waiting-on-the-operator-without-counting-them.org` (specs, plans); initiatives: known limit, `specs/Fleet-Balance/Balance-Model.md:258` |
| 28 | schema:297-371 | `perishable_surplus` oneOf, closed, required lists, `ownership` managed/cloud, `projected_idle_hours` | IMPLEMENTED | `PerishableSurplus` (`fleet_balance.rs:375-409`), `rented_compute_idling` (`balance.rs:571-609`) | |
| 29 | schema:373-389 | `fleet` closed, machines/accounts/work | IMPLEMENTED | `FleetRows` (`fleet_balance.rs:434-443`) | |
| 30 | schema:390-437 | machines counts by verdict, each once; `executors` list when <= 6 else null | IMPLEMENTED | `machines` (`balance.rs:611-629`) | |
| 31 | schema:439-468 | accounts: in_rotation incl. exhausted; exhausted; soonest_reset_at; needs_login | IMPLEMENTED | `accounts_row` (`balance.rs:631-647`) | |
| 32 | schema:476-479 | `work.running`: live implementation, fix and hunting sessions, excluding inbox-blocked | DIFFERS (every live session of the org counts) | `gather.rs:136-157` (`LIVE_STATUSES`, no kind filter) | `issues/2026-12-10-the-fleet-balance-counts-every-live-session-as-running-work.org` |
| 33 | schema:480-489 | `work.ready`: ready milestones + ready issues; null without source | IMPLEMENTED (known limits documented in Balance-Model.md:252-262) | `balance.rs:409`, `ready_work.rs` | |
| 34 | schema:491-494 | `work.waiting_on_operator` = sum of total's kinds | IMPLEMENTED | `waiting_sum(waiting_total)` (`balance.rs:410`) | |
| 35 | schema:547-568 | `unknown`: executors, accounts required; operator 0/1; backlog 0/1 optional | IMPLEMENTED | `UnknownInputs` (`fleet_balance.rs:262-276`); always emitted (`balance.rs:350-355,393-398`) | |
| 36 | schema:570-588 | `account_row`: one per account in rotation, sessions 0 for exhausted/unknown | IMPLEMENTED | `balance.rs:274-287`, `account_sessions` (`inference.rs:83-96`) | |
| 37 | schema:589-610 | `executor_row`: C_executor, 0 unknown/offline; verdict incl. offline; ownership | IMPLEMENTED | `balance.rs:240-268`, `executor_compute` (`compute.rs:202-226`) | |
| 38 | schema:611-623 | `operator_block` closed, 8 required | IMPLEMENTED | `OperatorBlock` (`fleet_balance.rs:565-606`) | |
| 39 | schema:625-629 | `near_limit` optional; presentation computes while absent | IMPLEMENTED as absent (`balance.rs:663`) | tray computes (`derive.rs:437-448`) | not a gap: FBAL-M4 deliverable `[ ]` (milestone:318) |
| 40 | schema:630-639 | `verdict`, `basis` enums | IMPLEMENTED | `OperatorVerdict`, `OperatorBasis` | |
| 41 | schema:640-648 | `a` and `A_H` (attention available per hour over the horizon) | DIFFERS while verdict unknown (A_H reported as the per-present-hour prior) | `operator_supply` (`operator.rs:120-127`) | not filed: the block marks it `basis: priors`; noted in the oldest-wait issue |
| 42 | schema:650-661 | `present_latency_p50_seconds` null with < 3 responses | IMPLEMENTED (no source; null) | `providers.rs:114-128` | |
| 43 | schema:662-666 | `target_response_seconds` = config, > 0 | IMPLEMENTED (default only; config key not read, as #6) | `operator_block` (`balance.rs:660`), `config.rs:196-201` | same record as #6 |
| 44 | schema:667-678 | `oldest_wait_seconds`: null when none waits | DIFFERS (null while items wait) | `unknown_operator` (`providers.rs:114-128`), `effective_inputs` | `issues/2026-12-10-the-fleet-balance-operator-block-says-nothing-waits-while-sessions-wait-in-the-inbox.org` |
| 45 | schema:679-682 | `capped` true when O capped at max-sessions | IMPLEMENTED | `operator_supply` (`operator.rs:106-108`) | |
| 46 | schema:683-686 | `away_until`: optional, nullable; null unless verdict away | IMPLEMENTED | `operator_block` (`balance.rs:665`), double `Option` (`fleet_balance.rs:600-605`) | |
| 47 | schema:5,78,133,198,374,532,559,82 | internal status lines (approved vs proposed) | CONTRADICTS (status text only) | n/a | Status-line corrections, §4 |
| 48 | contract doc `fleet_balance.rs:7-14` | "types mirror the schema field for field so ... cannot drift" | UNSPECIFIED (value constraints not mirrored) | see §4 | |

## specs/Schemas/config.schema.json

Read in full (210 lines). The finding that shapes this section: nothing reads this
file at run time. The loader validates each configuration file against a schema
generated from its own Rust types (`crates/config-core/src/loader.rs:22-47`,
`schemars::schema_for!(crate::schema::SchemaRoot)`; the generated record is
`specs/config.schema.expected.json`), and the only check on this file is
`scripts/conf-schema-validate.sh`, which compiles it. Many rows below are the
same root cause (G-cfg1); they are listed one by one so a partial fix can be
tracked.



| # | Spec path:line | Statement (short) | Class | Code evidence | Record |
|---|---|---|---|---|---|
| A1 | specs/Schemas/AGENTS.md:1-3 | Schema changes validated by `just conf-schema-validate` | IMPLEMENTED (cannot run in dev shell) | Justfile:3344-3345 → scripts/conf-schema-validate.sh:21-29 (ajv `compile --spec=draft2020 --strict=false` of every `specs/Schemas/*.json`) | Can't-run recorded: issues/2026-11-18-just-conf-schema-validate-cannot-run-because-the-dev-shell-has-no-ajv.org |
| A2 | config.schema.json:6 | Root `additionalProperties: false`: only the listed keys are valid | DIFFERS | The loader's root is open (loader.rs:230), and dozens of documented keys (`default-agents`, `remote-server`, `service-base-url`, `[extensions]`, `starting-points`, …; Configuration.md §Keys) are valid in code but rejected by this schema | not filed: G-cfg1, over the cap, next to planned work (: milestones/2026-09-25-Configuration-System.milestones.org M1, planned) |
| A3 | config.schema.json:65-71 and 86-98 | `tui` defined **twice** (`defaultMode`, then `recording`) | CONTRADICTS (self) | Last key wins in every JSON parser (checked with Python `object_pairs_hook`: the effective `tui` is `{recording}` only), so `tui.defaultMode` is silently not in the schema | not filed: over the cap (G-cfg2) |
| A4 | config.schema.json:64, 39 | `ui` ∈ {tui, webui} | IMPLEMENTED | `ah_config_types::ui::UiRoot.ui: Option<Ui>` ui.rs:18, `enum Ui {Tui, Webui}` ui.rs:176; test config-core lib.rs:1719 | — |
| A5 | config.schema.json:69, 9 | `tui.defaultMode` ∈ {auto, local, rest} | DIFFERS | `SchemaRoot.tui: Option<TuiSection>` schema.rs:141, and `TuiSection` (ui.rs:110-114) is `deny_unknown_fields` with only `status-bar`, so the layer is refused. No code reads a `defaultMode`/`default-mode` | G-cfg1 (not filed) |
| A6 | config.schema.json:90-95 | `tui.recording.scope` ∈ {agent-pane, full-window} | DIFFERS | Same `TuiSection`: layer refused; `agent-pane`/`full-window` appear in no crate | G-cfg1 (not filed) |
| A7 | config.schema.json:72-78, 10 | `terminal.multiplexer` ∈ {tmux, zellij, screen} | DIFFERS / CONTRADICTS Configuration.md:1645 | Code key is root `terminal-multiplexer` (ui.rs:40) or `multiplexer` (TuiConfig), a free string; a `[terminal]` table is ignored | G-cfg1 (not filed) |
| A8 | config.schema.json:79-85 | `editor` is a table with `default` | DIFFERS / CONTRADICTS Configuration.md:1647 ("`editor`: string") | `UiRoot.editor: Option<String>` ui.rs:42, so `[editor] default = …` fails the runtime schema ("wrong type") and the layer is refused | G-cfg1 (not filed) |
| A9 | config.schema.json:104-111 | `branch.pre-create`/`post-create`: string (shell) or argv array; pre runs on host before allocation, post inside the branch | IMPLEMENTED | `ah_config_types::branch::BranchConfig` branch.rs:74-88, `#[serde(untagged)] CommandHook` branch.rs:31-32; `ah_cli::config::Config.branch` config.rs:240 | — |
| A10 | config.schema.json:99-103 (closed `branch`) | `branch` has only the two hooks | CONTRADICTS Configuration.md:5421, 5482-5500 (`[[branch.ensure-privileged-session-prerequisites]]`, read in crates/ah-cli/src/agent/workspace.rs) | The schema rejects a documented, implemented key | G-cfg1 (not filed) |
| A11 | config.schema.json:114-120 | `sandbox.default` ∈ {local, devcontainer, vm, disabled}; `sandbox` closed | DIFFERS / CONTRADICTS Configuration.md:5579-5580 (`[sandbox] mode = "dynamic"`) | `SandboxConfig` (sandbox.rs:177-178, `schemars(deny_unknown_fields)`) has `mode`, `profile`, … and no `default`, so `[sandbox] default` refuses the layer. The schema in turn rejects `mode`, `allow-network`, `rw-paths`, … | G-cfg1 (not filed) |
| A12 | config.schema.json:126-129 | `sudo.allow-dynamic` bool, `allowed-commands` string, `run-as` string, `use-daemon` bool | IMPLEMENTED | `ah_config_types::sudo::SudoConfig` sudo.rs:45-86 (kebab-case) | — |
| A13 | config.schema.json:130 | `sudo.keepalive-secs` integer, `minimum: 1` | IMPLEMENTED (effective) | `keepalive_secs: Option<u64>` sudo.rs:94 accepts 0, but the broker clamps `Duration::from_secs(config.keepalive_secs.max(1))` (crates/ah-sudo-broker/src/server.rs:279) | — |
| A14 | config.schema.json:133-139 | `network.apiUrl` (uri); `network` closed | DIFFERS / CONTRADICTS Configuration.md:1638 (`network.quic-handshake-timeout`) | `[network]` binds `NetworkAccessConfig` (egress broker, `allow-dynamic-domains`; config.rs:148, network.rs:61-75). No code reads `apiUrl`; the schema rejects both documented keys | G-cfg1 (not filed) |
| A15 | config.schema.json:140-146 | `rendezvous.url` (uri) | IMPLEMENTED | `SchemaRoot.rendezvous` schema.rs:133 → `RendezvousConfig.url`; `Config.rendezvous` | — |
| A16 | config.schema.json:147-155 | `browserAutomation.{enabled, profile, chatgptUsername}` | DIFFERS / CONTRADICTS Configuration.md:1626, 5875-5877 | Code keys are flat `browser-automation` (bool), `browser-profile`, `chatgpt-username` (ui.rs:22-26; ah-cli `BrowserAutomationConfig` config.rs:348-362); the table is ignored | G-cfg1 (not filed) |
| A17 | config.schema.json:156-162 | `codex.workspace` | DIFFERS / CONTRADICTS Configuration.md:1629, 5880 | Code key `codex-workspace` (ui.rs:28); the table is ignored | G-cfg1 (not filed) |
| A18 | config.schema.json:167 | key `repo.supportedAgents` | DIFFERS / CONTRADICTS Configuration.md:5883 (`supported-agents`) | `RepoSection.supported_agents` kebab → `supported-agents` (repo.rs:28-32); `supportedAgents` is ignored (RepoSection not deny_unknown) | G-cfg1 (not filed) |
| A19 | config.schema.json:31-36 | SupportedAgents = `"all"` **or an array of agent names** | DIFFERS | `enum SupportedAgents { All, List(Vec<String>) }` (repo.rs:110-115) is externally tagged: `"all"` or `{"list": [...]}`. An array fails the runtime schema and the repo layer is refused; ah-cli's `RepoConfig.supported_agents: Option<String>` (config.rs:325) rejects arrays too | `issues/2026-12-10-the-config-loader-refuses-the-documented-supported-agents-array-and-drops-the-whole-repository-config.org` |
| A20 | config.schema.json:14-30 | AgentName enum (generic, codex, copilot, claude, gemini, cursor, windsurf, zed, cline, roo, jetbrains, openhands) | CONTRADICTS Configuration.md:5883 (example list includes `grok`) | Code keeps names as free strings (`List(Vec<String>)`) | noted in the supported-agents issue |
| A21 | config.schema.json:172, 11 | `repo.init.vcs` ∈ {git, hg, bzr, fossil} | IMPLEMENTED | `enum Vcs {Git, Hg, Fossil, Bzr}` kebab, repo.rs:116-124 | — |
| A22 | config.schema.json:173, 12 | `repo.init.devenv` ∈ {nix, spack, bazel, **none**, no, custom} | DIFFERS | `enum DevEnv {Nix, Spack, Bazel, Custom, #[serde(rename="no")] No}` (repo.rs:126-135) has no `none`, so `devenv = "none"` is refused by the runtime schema; Configuration.md:5915 also lists `none` | not filed: over the cap (G-cfg4) |
| A23 | config.schema.json:174-175 | `repo.init.devcontainer`, `direnv` booleans | IMPLEMENTED | `RepoInit.devcontainer/direnv: bool` repo.rs:18-23 | — |
| A24 | config.schema.json:176, 13 | `repo.init.taskRunner` ∈ {just, make} | DIFFERS / CONTRADICTS Configuration.md:1621, 5890 (`task-runner`) | `RepoInit.task_runner` kebab `task-runner`, free string (repo.rs:25); `taskRunner` is ignored; test uses `task-runner` (config-core lib.rs:1719-1729) | G-cfg1 (not filed) |
| A25 | config.schema.json:186-190, 49-61 | `manager.auto-answer` uniqueItems array of {questions, permissions, feedback, product-decisions, safety-prompts, **continue**, all, none} | IMPLEMENTED except `continue`, which is MISSING | `ah_cli::config::ManagerConfig.auto_answer: Option<Vec<AutoAnswerCategory>>` config.rs:254-259; `AutoAnswerCategory` (ah-domain-types task.rs:819-857) has no `Continue` | `continue` recorded: issues/2026-11-30-the-evaluation-scheduler-lets-the-manager-continue-a-session-with-no-manager-block-which-fm-areq52-says-takes-no-manager-act.org (fix item 1) |
| A26 | config.schema.json:184 | TOML key kebab `auto-answer`; default engine-derived, applied after merge, not a schema default | IMPLEMENTED | config.rs:245-253 (no default), top-level `auto-answer` folded into `manager.auto-answer` config.rs:1087-1102 | — |
| A27 | config.schema.json:191-195 | `manager.auto-answer-timing` ∈ {elapsed, cache-deadline, earliest}; ENV/CLI/REST; default `elapsed` after merge | IMPLEMENTED | `ManagerConfig.auto_answer_timing: Option<String>` config.rs:260-268; `resolve_auto_answer_timing` (crates/ah-cli/src/auto_answer_timing.rs, `unwrap_or_default()` at :54); `AH_AUTO_ANSWER_TIMING` in common_agent_flags.rs | — |
| A28 | config.schema.json:198, 8 | `logLevel` ∈ {debug, info, warn, error} | DIFFERS / CONTRADICTS Configuration.md:1648 (`log-level`) | Code key `log-level` (ui.rs:38; `LoggingConfig` crates/ah-logging/src/logging_config.rs:15-16), and `CliLogLevel` also accepts `trace` (ah-logging lib.rs:354-366); `logLevel` is ignored | G-cfg1 (not filed) |
| A29 | config.schema.json:199, 9 | root `mode` ∈ {auto, local, rest} | DIFFERS | No code reads a root `mode` (local/remote is decided by `remote-server`, `StartupConfig` config.rs:312-318); Configuration.md documents no such key | G-cfg1 (not filed) |
| A30 | config.schema.json:200, 40-43 | `fs-snapshots` ∈ {auto, zfs, btrfs, agentharborfs, git, disable} | IMPLEMENTED (key); enum narrower than code | `FsSnapshotsConfig.provider` `fs-snapshots` (crates/ah-fs-snapshots/src/fs_snapshots_config.rs:12-13) parsed by `FsSnapshotsType::from_str`, which also accepts `agentharborfs-fuse`/`-interpose`/`-fskit` and the `agentfs*` aliases (crates/ah-cli/src/tui.rs:118-175); Configuration.md:5120 writes `agentharborfs…` | G-cfg1 (not filed) |
| A31 | config.schema.json:201, 44 | `working-copy` ∈ {auto, cow-overlay, worktree, in-place} | IMPLEMENTED | `WorkingCopyMode` (ah-domain-types fs_snapshots.rs:31-51; `auto` is a clap alias of `isolated`) | — |
| A32 | config.schema.json:202-205, 45-48 | `static-syscall-interception-method` ∈ {supervisor, hybrid}; default supervisor applied after merge | IMPLEMENTED | `Config.static_syscall_interception_method` config.rs:73-79 (no default); `StaticSyscallInterceptionMethod` task.rs:1020-1032 | — |
| A33 | config.schema.json:206-209 | `agent-session-user` string; unset = consult other sources; ENV `AH_AGENT_SESSION_USER`; security-critical | IMPLEMENTED | `UiRoot.agent_session_user` ui.rs:80; `Config.agent_session_user` config.rs:95-100; env in ah-cli config.rs; ah-core session_identity.rs | — |
| A34 | config.schema.json:3 | `$id` `https://schamas.blocksense.network/agent-harbor/config.schema.json` | note | Typo `schamas`; inconsistent with the other two schema hosts (see §4) | — |


## specs/Schemas/session-events.schema.json and session-events.ingest.schema.json

Both read in full (169 and 16 lines).



| # | Spec path:line | Statement (short) | Class | Code evidence | Record |
|---|---|---|---|---|---|
| B1 | session-events.schema.json:4 (+ REST-Service/API.md:8760-8765) | Leader → server event vocabulary, delivered over the QUIC control channel and rebroadcast on the session SSE stream | MISSING | No producer (leader) and no consumer (server) anywhere. `crates/ah-executor-control-proto` has no timeline message. `ah-fleet-orchestrator` writes its own kebab-case `TimelineEvent` JSONL (timeline.rs:55-128). The SSE vocabulary's `SessionEvent::FleetFence`/`FleetHost` (ah-rest-api-contract types.rs:6668, 6719) is constructed only in a golden test. `MutagenFollowerProbe` notes "will be extended in M28 once per-host control-plane events ship" (leader_followers.rs:305-310) | not filed: over the cap (G-cfg5) |
| B2 | session-events.schema.json:6-15, 53/67/…/168 | `oneOf` of 8 events, each an `allOf` closed with `unevaluatedProperties: false` | IMPLEMENTED (schema-level) | Fixed by 23d47e35ec; still compiled by conf-schema-validate.sh:21-29 | Issue 2026-11-29-the-session-events-schema-closes-both-halves-of-every-event-so-no-event-validates.org is still `:status: open` (status correction, §4) |
| B3 | session-events.schema.json:17-26 | `base`: `ts` date-time and `seq` ≥ 0 required | MISSING | No producer stamps `seq`/`ts`; no dedupe/ack on the server | Plan: milestones/Multi-OS-Testing.status.md:693 (unchecked) |
| B4 | session-events.schema.json:21-22 | `origin` ∈ {leader}, `transport` ∈ {ssh} | MISSING | no producer | G-cfg5 (not filed) |
| B5 | session-events.schema.json:27-54 | `followersCatalog.hosts[]`: `name`, `os` ∈ {linux, macos, windows}, `tags`, `address`, `sshUser`; closed | MISSING | `EventType::FollowersCatalog` (types.rs:1743) is a bare enum used nowhere; there is no `SessionEvent` variant | G-cfg5 (not filed) |
| B6 | session-events.schema.json:55-68 | `fenceStarted`: `snapshotId` | MISSING | no producer; tests/fleet-e2e expects `snapshotId` (event_verification_tests.rs:190-201) | G-cfg5 (not filed) |
| B7 | session-events.schema.json:69-95 | `fenceResult`: `snapshotId`, `hosts{<name>: {state ∈ consistent/timeout/error, tookMs, error}}`, closed | MISSING + CONTRADICTS test design | The fleet-e2e scenario expects `fields: {success: true, followers: [{name, synced}]}` (tests/fleet-e2e/scenarios/leader_sync_fence.yaml:141-147), and the verifier fixture emits `{"success": true}` (event_verification_tests.rs:100). The schema rejects both | G-cfg5 (not filed) |
| B8 | session-events.schema.json:96-109 | `hostStarted`: `host` | MISSING | no producer | G-cfg5 (not filed) |
| B9 | session-events.schema.json:110-125 | `hostLog`: `host`, `stream` ∈ {stdout, stderr}, `message` | MISSING + CONTRADICTS test design | The fleet-e2e fixture uses `{"host", "output"}` (event_verification_tests.rs:106, 114), which the schema rejects (`output` unevaluated; `stream` and `message` missing) | G-cfg5 (not filed) |
| B10 | session-events.schema.json:126-140 | `hostExited`: `host`, integer `code` | MISSING | no producer | G-cfg5 (not filed) |
| B11 | session-events.schema.json:141-155 | `summary`: `passed[]`, `failed[]` | MISSING | no producer | G-cfg5 (not filed) |
| B12 | session-events.schema.json:156-169 | `note`: `message` | MISSING | no producer | G-cfg5 (not filed) |
| B13 | session-events.ingest.schema.json:5-16 | Ingest body: non-empty batch array **or** one event (NDJSON line); `$ref` by relative name | IMPLEMENTED (schema-level: the `$ref` resolves against the `$id` base to the sibling's `$id`; the script registers siblings with `-r`) / MISSING consumer | Nothing ingests a batch or NDJSON of these events, and API.md:8764 says "No REST ingestion endpoint is exposed"; no spec links this file | G-cfg5 (not filed) |


## specs/Schemas/starting-point-definition.v1.schema.json

Read in full with its four goldens. Code: `crates/ah-config-types/src/starting_point_definitions.rs`,
`crates/ah-named-starting-points/src/definition.rs`; test
`crates/ah-named-starting-points/tests/nsp1_definition_schema.rs`
(`test_definition_schema_golden_and_refusals`).



| # | Spec path:line | Statement (short) | Class | Code evidence | Record |
|---|---|---|---|---|---|
| C1 | :4-5 | JSON form of one `[starting-points.<name>]`; materializer registration is the registry's to decide | IMPLEMENTED | `ah_config_types::starting_point_definitions::StartingPointDefinitionBody` (starting_point_definitions.rs:35-56); `SchemaRoot.starting_points` schema.rs:418; registry check `parse_definition(…, known_materializers)` definition.rs:275, 359-368; test case `schema_refuses: false` nsp1_definition_schema.rs:89-98 | — |
| C2 | :38-41 | required `source`; root closed | IMPLEMENTED | `deny_unknown_fields`, `source` non-Option (starting_point_definitions.rs:36, 42) | — |
| C3 | :8-10 | `description` string | IMPLEMENTED | :39-40 | — |
| C4 | :14-16 | `materializer` = id | IMPLEMENTED (code stricter: must be registered; default `plain-git`) | definition.rs:357-368 | — |
| C5 | :174-207 | `recipe.commands` argv arrays, first element non-empty; `environment`/`toolchain` string maps; closed | IMPLEMENTED | `DefinitionRecipeBody` :91-103; `InvalidRecipe` definition.rs:370-378 | — |
| C6 | :208-216 | `cache.mode` ∈ {composable, whole-workspace}; closed | IMPLEMENTED | `DefinitionCacheBody` :106-118; `UnknownCacheMode` definition.rs:381-391 | — |
| C7 | :217-221 | `cache.backend` `^[a-z][a-z0-9._-]{0,63}$`; absent → the shipped backend for the mode | IMPLEMENTED | `ah_cache_algebra::registry::valid_backend_id` (registry.rs:22-28) is equivalent; `select_backend` → `shipped_backend` when absent (prepare.rs:505-509) | — |
| C8 | :23-36 | `track`: keys are ids, values are uniqueItems arrays of branches; absent → the plan's track of each closure repository | IMPLEMENTED | `valid_id` + duplicate refusal definition.rs:403-431; default resolve.rs:294-310 | — |
| C9 | :61-67 | `tracked_branch`: minLength 1, not `^(refs/\|-)` and no `* ? [ \s ~ ^ : \` | DIFFERS (schema laxer than the product) | `check_tracked_branch` → `check_ref_format_branch` (crates/ah-project-materializer/src/track.rs:29-104) also refuses `HEAD`, `@`, a leading/trailing `/` or `//`, a trailing `.`, `..`, `@{`, control characters, components starting with `.` or ending in `.lock`; Named-Starting-Points.md:146 says each branch is "checked by the rules of the membership file's `track`" | not filed: over the cap (G-cfg6) |
| C10 | :43-47 | id `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$` | IMPLEMENTED | `valid_id` definition.rs:227-232 | — |
| C11 | :48-52 | workspace id `^ws_[0-9A-HJKMNP-TV-Z]{26}$` | IMPLEMENTED | `valid_workspace_id` definition.rs:236-244 (excludes I, L, O, U) | — |
| C12 | :53-60 | path prefix: relative, `/`-separated, no empty/`.`/`..`/`.git` component, one trailing `/` | IMPLEMENTED | `normalize_prefix` definition.rs:248-268 | — |
| C13 | :68-173 | `source`: required `workspace`; exactly one of repositories/paths/subset; closed | IMPLEMENTED | `validate_selection` definition.rs:455-589 (`TwoSources`, `EmptySelection`); `DefinitionSourceBody` deny_unknown | — |
| C14 | :75-81 | `repositories`: minItems 1, ids | IMPLEMENTED | definition.rs:491-514 | — |
| C15 | :82-105 | `paths`: `repository`, `prefixes` (min 1), `isolation` const `focus-only`; closed | IMPLEMENTED | definition.rs:516-567 (`EnforcedPathIsolation` naming NSP-AREQ11) | — |
| C16 | :106-108 | `subset`: id | IMPLEMENTED | definition.rs:570-588 | — |
| C17 | golden dir | Goldens validate, parse, round-trip; refusal cases agree with the schema | IMPLEMENTED | crates/ah-named-starting-points/tests/nsp1_definition_schema.rs:163-252 (`test_definition_schema_golden_and_refusals`, 4 goldens, 6 refusal cases) | — |


## specs/VM-Orchestration/VM-Orchestration-Overview.md

Read in full (23 KiB). Code: `crates/ah-vm` (`orchestrator.rs` trait, `gosti.rs`
binding, native backends, `provision.rs`, `images.rs`), `crates/ah-cli/src/vm/`,
`crates/ah-cli/src/executor/provision.rs`, `crates/ah-cli/src/agent/{vm_provisioning,vm_session_launcher}.rs`,
`crates/ah-cli/src/daemon/runtime.rs`. Plans read for not-done work:
`milestones/Session-Starting-Points.plan.org` (M41, M42),
`milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org` (WA3h-l),
`milestones/Cloud-VM-Adapters.status.md`, `Dev-VM-Sessions.status.md`,
`VM-Recipes-for-Multi-OS-Testing.status.md`. Not readable here: the external
gosti contracts the spec cites (`docs/design.md` §8.1/§8.6, `docs/serve.md`) and
the reprobuild-specs campaign plan; the gosti section was checked against the
binding's own docs and its hermetic gate (`just test-gosti-binding`).
Not gaps (plans cover them): GHCR publishing and arch-suffixed image names
(M42 open); the `ahpool` pool and per-image snapshot providers (WA3h-l planned).

| # | Spec line | Statement (short) | Class | Code evidence | De-dup / record |
|---|---|---|---|---|---|
| 1 | 7-10 | Two layers: AH-agnostic low-level trait + AH adapter | IMPLEMENTED (layering); adapter location see #20 | `crates/ah-vm/src/orchestrator.rs:715` `VmOrchestrator`; adapter code in `crates/ah-cli/src/agent/vm_session_launcher.rs`, `ah_cli::agent::vm_provisioning` (`crates/ah-vm/src/lib.rs:38-43`) | — |
| 2 | 18-19 | `pub type VmId = String` | IMPLEMENTED | `orchestrator.rs:28` | — |
| 3 | 21-29 | `VmInfo {id,name,state,arch,os,ssh_endpoint}` | IMPLEMENTED (+Serialize/Deserialize) | `orchestrator.rs:243-264` | — |
| 4 | 31-38 | `VmState` 5 variants | IMPLEMENTED | `orchestrator.rs:340-356` | — |
| 5 | 40-46 | `SshEndpoint {host,port,user,identity_file}` | IMPLEMENTED | `orchestrator.rs:375-391` | — |
| 6 | 48-57 | `VmCreateOptions` derives `Default`; fields name/image/cpus/memory_mb/disk_gb/mounts/cloud_init | DIFFERS (no `Default`; extra `ssh_user`) | `orchestrator.rs:402-440` (`#[derive(Clone, Debug)]`, `ssh_user` at :433) | not filed: over the cap (N6, see "Extra gaps over the caps") |
| 7 | 59-64 | `VmMount {host_path, guest_path, writable: bool}` | DIFFERS (`name`, `mode: VmMountMode`) | `orchestrator.rs:508-526`, `VmMountMode` :475 | not filed: over the cap (N6, see "Extra gaps over the caps") |
| 8 | 66-71 | `ExecOptions {cwd, env, user}` | DIFFERS (extra `timeout`) | `orchestrator.rs:538-555` | not filed: over the cap (N6, see "Extra gaps over the caps") |
| 9 | 73-78 | `ExecResult {exit_code, stdout, stderr}` | IMPLEMENTED | `orchestrator.rs:561-571` | — |
| 10 | 80-90 | `VmError` = 8 variants with listed messages | CONTRADICTS (spec L230-234 relies on a `StateUnknown` variant the block omits; code has it) | `orchestrator.rs:621-665` (`StateUnknown` :659) | not filed: over the cap (N6, see "Extra gaps over the caps") |
| 11 | 92-136 | Required trait methods and signatures | IMPLEMENTED (+ ~20 extra defaulted methods, UNSPECIFIED) | `orchestrator.rs:720-997` | — |
| 12 | 138-154 | snapshot/restore/list default `Err(NotAvailable(self.id()))` | IMPLEMENTED | `orchestrator.rs:1011-1045` | — |
| 13 | 160 | No AH concepts leak into the trait | IMPLEMENTED with caveat (see §4 UNSPECIFIED: `BootstrapCarrierPolicy`, cleanup-marker registration) | `orchestrator.rs:449-460`, `:817-869` | — |
| 14 | 162 | Snapshots optional | IMPLEMENTED | `orchestrator.rs:1011` | — |
| 15 | 164 | Sync Result API; "implementations internally enforce timeouts" | IMPLEMENTED for API; timeouts: see §4 question (gosti binding has none) | `gosti.rs:457` `reliable_output()`, `:499` only `timeout_connect` | — |
| 16 | 165 | Agent sessions MUST NOT be driven through `exec`; they run over enrollment `LaunchSession` | IMPLEMENTED (spot-checked) | `vm_session_launcher.rs:286-312` (cloud-init bootstrap, no `exec`); `agent/start.rs:19565-19568` (secrets via `LaunchSession`) | — |
| 17 | 171 | Standard AH VM configurations | IMPLEMENTED (in ah-cli, not ah-vm) | `vm_session_launcher.rs:281-311` | — |
| 18 | 172 | Integration with `SandboxExecutor` trait | MISSING (no such trait anywhere) | `rg SandboxExecutor` → only the spec | not filed: over the cap (N5, see "Extra gaps over the caps") |
| 19 | 173 | Image fetching/verification/caching via `ah vm images fetch` | MISSING (no `images` subcommand; `ah_vm::images` has no consumer) | `crates/ah-cli/src/vm/mod.rs:99-135` `VmCommands`; `crates/ah-vm/src/images.rs:1-40` | not filed: over the cap (N5, see "Extra gaps over the caps") |
| 20 | 167, 174 | Adapter is "in `ah-vm` crate"; discovery/reuse by name pattern | DIFFERS (adapter in ah-cli; reuse is by exact `--vm-name`) | `crates/ah-vm/src/lib.rs:38-43`; `agent/start.rs:19569-19583` | not filed: over the cap (N5, see "Extra gaps over the caps") |
| 21 | 182-189 | `gosti.rs` is a thin binding implementing `VmOrchestrator` over gosti crud + `--json` envelope | IMPLEMENTED | `gosti.rs:270-287`, `:854-1080` | — |
| 22 | 202 | local: spawn `vm-harness crud <verb> …`; envelope = stdout; exit code = frozen code | IMPLEMENTED | `gosti.rs:436-448` `crud_argv`, `:456-478` `run_local` | — |
| 23 | 203 | remote: `POST /v1/exec`, `argv=["crud",…]`; envelope = last `log`; `exit` carries code | IMPLEMENTED | `gosti.rs:480-601` `run_remote` | — |
| 24 | 205-207 | `Authorization: Bearer`; token never logged; redacted from Debug | IMPLEMENTED (test) | `gosti.rs:207-215`, `:506`; test `remote_endpoint_debug_redacts_token_and_empty_token_is_none` :1113 | — |
| 25 | 211-215 | Each method maps 1:1 to crud verb; VmId = name; name generated when `None` | IMPLEMENTED | `gosti.rs:903-1080`, `generated_name` :678 | — |
| 26 | 217-230 | Exit/transport → `VmError` table (all 10 rows) | IMPLEMENTED | `gosti.rs:650-674` `map_error`; `:461-463` (missing binary); `:605-627` `map_transport_error`; `:510-540` (401/403, 503 retry ×5); `:549-600` (`error` event / no `exit` → `StateUnknown`) | — |
| 27 | 232-234 | `StateUnknown` → reconcile, no destructive action | IMPLEMENTED (doc on variant) | `orchestrator.rs:652-660` | — |
| 28 | 238-243 | cloud-init: local `--user-data <path>`; remote reads file on caller host, sends `userData` | IMPLEMENTED (+ non-UTF-8 → `OperationFailed`, UNSPECIFIED) | `gosti.rs:814-831` | — |
| 29 | 244-246 | copy_to/from_vm fail closed over serve (`OperationFailed`) | IMPLEMENTED (test) | `gosti.rs:837-848`; test `t_ah_creates_vm_via_gosti.rs:413-419` | — |
| 30 | 247-249 | mounts and `list_images` fail closed on both transports | IMPLEMENTED | `gosti.rs:786-795` (mounts → `OperationFailed`), `:896-901` (`list_images` → `NotAvailable`) | — |
| 31 | 250-251 | `--state-dir`; over serve names a daemon-host path | IMPLEMENTED | `gosti.rs:441-444` | — |
| 32 | 255-259 | Serialize calls per VM name, shared by clones | IMPLEMENTED (test) | `gosti.rs:268`, `:287`, `:423-426`, `:451-454`; test :1167; daemon holds one `Arc` (`daemon/runtime.rs:2912-2918`) | — |
| 33 | 263-270 | Six `AH_VM_HARNESS_*` variables and meanings/defaults | IMPLEMENTED | `gosti.rs:158-178`, `GostiOrchestrator::new` :308-327, `env_token` :329-344, `RemoteEndpoint::new` :217-229 | — |
| 34 | 272 | `ah vm --orchestrator gosti`; `AH_VM_ORCHESTRATOR=gosti` = `ah vm` default | IMPLEMENTED (test) | `crates/ah-cli/src/vm/mod.rs:364-372`, `:423-425`; tests :2508-2530 | — |
| 35 | 272-274 | `AH_SANDBOX_VM_ORCHESTRATOR=gosti` selects gosti for the daemon's sandbox VM launcher | DIFFERS (Linux only; silently ignored on macOS/Windows) | `daemon/runtime.rs:276-291` (`#[cfg(any(target_os = "linux", test))]`), `:2860-2872` (macOS → Tart unconditionally) | not filed: over the cap (N7, see "Extra gaps over the caps") |
| 36 | 274-275 | Native Rust backends remain defaults | IMPLEMENTED | `vm/mod.rs:326-349` (gosti not in auto sweep); `daemon/runtime.rs:2919-2945` | — |
| 37 | 279-287 | Native backends removed only after 4 parity conditions | IMPLEMENTED (backends still present; gating is a plan) | `crates/ah-vm/src/backends/mod.rs:88-96` | — |
| 38 | 291-306 | Gate `t_ah_creates_vm_via_gosti`: lifecycle over both transports, failure injection, wrong token, unreachable, fixture interop | IMPLEMENTED | `t_ah_creates_vm_via_gosti.rs:376,401,445,551,614,674` | — |
| 39 | 301-306 | flake input `vm-harness`; dev shell PATH; `just test-gosti-binding` on Linux+macOS CI; `AH_REQUIRE_GOSTI_FIXTURE=1` fails instead of skipping | IMPLEMENTED | `flake.nix:255-259`; `nix/devshell.nix:258-263`; `Justfile:1592-1593`; `.github/workflows/ci.yml:825-826` (no `if:`; matrix Linux+macOS :569-575); test :96-104 | — |
| 40 | 312-317 | Tier 1: Tart, Lima, QEMU/KVM, Hyper-V; Tart via `tart` on PATH | IMPLEMENTED | `backends/{tart,lima,qemu_kvm,hyperv}.rs`; `tart.rs:130,243` | — |
| 41 | 319-325 | Tier 2 planned (VirtualBox, Multipass, Parallels) | not a gap (planned) | `agent/start.rs:20234-20239` (virtualbox "not yet implemented") | — |
| 42 | 327-335 | Tier 3: WSL2 "future candidate (not committed)" | CONTRADICTS (spec L279 lists `wsl` as an existing native backend; `backends/wsl.rs` exists) | `crates/ah-vm/src/backends/wsl.rs`, `backends/mod.rs:71,96` | not filed: over the cap (N8, see "Extra gaps over the caps") |
| 43 | 339-341, 367, 377 | Verify with `ah health --self-check` | DIFFERS (flag does not exist; it is `--self-test`) | `crates/ah-cli/src/health/mod.rs:82-83`; `executor/provision.rs:1027-1032` | `issues/2026-12-10-ah-executor-provision-verifies-with-a-nonexistent-health-self-check-flag.org` |
| 44 | 349-358 | `ah executor provision --host … [--enroll --access-point] [--setup-zfs]` | IMPLEMENTED (flags exist) | `executor/provision.rs:1082-1145` | — |
| 45 | 354 | Example `--setup-zfs --enroll` (no `--access-point`) | DIFFERS (fails after install with "--access-point is required") | `executor/provision.rs:1262-1265` | not filed: over the cap (N4, see "Extra gaps over the caps") |
| 46 | 362-363 | Detect remote OS; SSH or WinRM | IMPLEMENTED | `executor/provision.rs:1242-1243`, `:306-380` | M41 partial (`milestones/Session-Starting-Points.plan.org:2350-2413`) |
| 47 | 364, 375 | Installs AH "via the appropriate method"; manual: `curl -fsSL https://agent-harbor.dev/install.sh \| sh` | DIFFERS (three different URLs; canonical is `https://install.agent-harbor.com`) | `executor/provision.rs:713`; `install/README.md:9`; `install/install.sh:9`; `crates/ah-vm/src/provision.rs:77` | `issues/2026-12-10-ah-executor-provision-pipes-to-sh-an-installer-from-install-agentharbor-dev-not-the-canonical-install-host.org` (security) |
| 48 | 365 | Optionally configures ZFS/Btrfs | IMPLEMENTED | `executor/provision.rs:1251-1258` | — |
| 49 | 366 | Optionally enrolls the machine as an executor | DIFFERS (invokes `--identity insecure`, a value `ah agent enroll` rejects; reports success) | `executor/provision.rs:977-1011`; `crates/ah-cli/src/agent/enroll.rs:76-101,153-154` | `issues/2026-12-10-ah-executor-provision-enroll-passes-an-identity-value-ah-agent-enroll-rejects-and-reports-success.org` |
| 50 | 381-399 | Pre-built ZFS images via Packer, QCOW2/VHD/VMDK + SHA256SUMS, SSH hardened | IMPLEMENTED (templates, formats, sums, `harden-ssh.sh`) | `infra/packer/{alpine,ubuntu}-zfs.pkr.hcl`, `:213-236`; `infra/packer/scripts/harden-ssh.sh` | — |
| 51 | 384 | GHCR for OCI images | MISSING but listed not done | `.github/workflows/packer-images.yml:419-436` (loop only echoes) | M42 outstanding (`milestones/Session-Starting-Points.plan.org:2415-2462`, "Publish to GHCR") — not reported |
| 52 | 389-390 | Variants `agent-harbor-{alpine,ubuntu}-zfs-{arch}` | DIFFERS (x86_64 only, no arch suffix) — covered by M42 partial | `infra/packer/alpine-zfs.pkr.hcl:46,50` | M42 partial — not reported |
| 53 | 400 | Images rebuilt on each AH release | IMPLEMENTED (tag `v*` trigger) | `packer-images.yml:25-29` | — |
| 54 | 402-407 | Every AH guest image *now* ships its OS's snapshot provider; ZFS pool is `ahpool` | not a gap (planned): pool is `tank` today | `infra/packer/variables.pkr.hcl:77-80`, `setup-zfs.sh:29` | WA3h/WA3j/WA3k/WA3l `:status: planned` (`milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org:2416-2438,2522,2575,2614`); Status-line correction |
| 55 | 411-422 | Directory has `VM-Description-Template.md`, `Lima.md`, `QEMU-KVM.md`, `Hyper-V.md`, `VirtualBox.md` | DIFFERS (none exist, never existed in history) | `ls specs/VM-Orchestration/` → only the overview | not filed: over the cap (N9, see "Extra gaps over the caps") |
| 56 | 369, 424-430 | Cross-links | IMPLEMENTED (all targets exist); label/target mismatch at L369 | `[Multi-OS-Testing.md](../VM-Recipes-for-Multi-OS-Testing.md)` | — (folded into N9) |

## Extra gaps over the caps

Twelve issues were filed (the cap). These verified candidates were not filed;
each is DIFFERS, MISSING or CONTRADICTS at `@e6e2e741a`:

- G-vm4 (low): the spec's example `ah executor provision --host ... --setup-zfs
  --enroll` (`VM-Orchestration-Overview.md:353-354`) lacks `--access-point`; the
  command fails only after installing and setting up ZFS (`ProvisionArgs`
  `requires` is one-way, `crates/ah-cli/src/executor/provision.rs:1130-1137`,
  check at :1262-1265).
- G-vm5 (low, owner decision): § "High-Level AH Adapter (in `ah-vm` crate)"
  (:167-174) names a `SandboxExecutor` trait (exists nowhere) and `ah vm images
  fetch` (no such subcommand; `VmCommands`, `crates/ah-cli/src/vm/mod.rs:99-135`;
  `ah_vm::images` has no caller); the adapter lives in `ah-cli`; reuse is by
  exact `--vm-name`, not by name pattern.
- G-vm6 (low): the spec's trait block (:48-90) predates the code (`VmMount` has
  `name`/`mode`, not `writable`; `VmCreateOptions` adds `ssh_user` and derives no
  `Default`; `ExecOptions` adds `timeout`), and its `VmError` omits `StateUnknown`,
  which the spec's own gosti error table (:230, :234) uses
  (`crates/ah-vm/src/orchestrator.rs:402-433, 508-526, 554, 659`).
- G-vm7 (low, owner decision): `AH_SANDBOX_VM_ORCHESTRATOR=gosti` (:272-275) is
  honoured only on Linux (`crates/ah-cli/src/daemon/runtime.rs:276-291`,
  `#[cfg(any(target_os = "linux", test))]`); macOS and Windows daemons ignore it
  without a warning.
- G-vm8 (low, CONTRADICTS): Tier 3 calls WSL2 "not committed" while the same
  document lists `wsl` as a native backend, and `crates/ah-vm/src/backends/wsl.rs`
  ships; the UTM and Docker backends ship but are in no tier.
- G-vm9 (low): § Directory Structure lists five spec files (`Lima.md`,
  `QEMU-KVM.md`, ...) that never existed in history.
- G-cfg1 (medium as documentation, owner decision): `config.schema.json`
  describes another configuration than Configuration.md and the loader (camelCase
  `logLevel`, `editor.default`, `tui.defaultMode`, `sandbox.default`,
  `network.apiUrl`, `browserAutomation`, `codex.workspace`, `repo.supportedAgents`,
  `repo.init.taskRunner`, a root `mode`); some of them make the loader refuse the
  whole layer (`[editor]` as a table, `[tui]` keys, `[sandbox] default`), the rest
  are ignored, and its closed root and sections reject documented, implemented
  keys. Next to the planned regeneration in
  `milestones/2026-09-25-Configuration-System.milestones.org` M1; whether that plan
  covers it is the owner's call.
- G-cfg2 (low, CONTRADICTS self): `config.schema.json` declares `tui` twice
  (:65 and :86); the second wins in every JSON parser, so `tui.defaultMode` drops
  out, and ajv `compile` does not notice.
- G-cfg4 (low): `repo.init.devenv = "none"` is allowed by the schema (:12, :173)
  and Configuration.md:5915, but `DevEnv`
  (`crates/ah-config-types/src/repo.rs:126-135`) has no `none`, so the loader
  refuses the layer.
- G-cfg5 (medium-low, MISSING): nothing produces or consumes the leader → server
  timeline events of `session-events.schema.json` (no QUIC control message; the
  `SessionEvent::FleetFence`/`FleetHost` SSE variants are built only in a golden
  test), and `tests/fleet-e2e` expects `fenceResult`/`hostLog` payloads the schema
  rejects (`scenarios/leader_sync_fence.yaml:141-147`,
  `event_verification_tests.rs:100-114`). Only `seq`/`ts` stamping is listed as not
  done (`milestones/Multi-OS-Testing.status.md:693`).
- G-cfg6 (low): `starting-point-definition.v1`'s `tracked_branch` (:61-67) is
  laxer than `check_tracked_branch`
  (`crates/ah-project-materializer/src/track.rs:29-104`): it accepts `HEAD`,
  `a..b`, `x.lock` and `feature/`, which the product refuses.
- G-cb1 (low): the Reprobuild delivery's `restore.requires`
  (`crates/ah-reprobuild-cache/src/delivery.rs:892-898`) omits commands its restore
  entry runs (`restore_script`, :1018-1073: `dirname` always, before its own
  checks; `chmod` and `ln` with bootstrap tools; `tail` on failure), against
  `cache-backend.v1.schema.json:878` "requires lists the commands the target must
  already have"; Agent Harbor's preflight (`preparation_script`,
  `crates/ah-named-starting-points/src/delivery.rs:891-912`) then misses them.
  All are coreutils, so the impact is small.
- PM-F4 (low, edge): `protocol_version: 1.0` satisfies `const: 1` in
  `project-materializer.v1` and `cache-backend.v1`, but both seams refuse it
  (owner question 3).

## Status-line corrections

1. `specs/REST-Service/Tech-Stack.md:47`: "currently supports ACP `initialize`,
   `session/new`, `session/list`, and `session/load`" understates the gateway,
   which also serves `authenticate`, `session/prompt`, `session/cancel`,
   `session/pause` and `session/resume` (`crates/ah-rest-server/src/acp/transport.rs`).
2. `milestones/ACP.server.status.md:66` marks the `acp` config section (auth
   policy, transport mode) done; the TOML file reads only `enabled` and
   `bind_addr` (see the Tech-Stack issue).

3. `specs/Schemas/fleet-balance-snapshot.v1.schema.json`: inner descriptions
   still say "Proposed" although the root description (:5) records approval on
   2026-11-26 and the code ships them: `:78` (the operator block), `:133` (states
   naming operator), `:198` and `:532` (operator supply `O`), `:559`
   (`unknown.operator`), `:374` (`fleet`, "Proposed 2026-11-19"). `:82`
   (`inference`) "Optional until approved" is stale (approved). `:532`
   (`total_balance.operator`) repeats the pool text ("this pool's share") for the
   total. `:28` "at most once per interval" lacks the 95% allowance Balance-Model.md
   :487-491 records for FBAL-M3.
4. `crates/ah-rest-api-contract/src/fleet_balance.rs:7-10` (code doc): "Status:
   proposed ... awaiting FBAL-M0"; FBAL-M0 is completed.
5. `specs/VM-Orchestration/VM-Orchestration-Overview.md:402` "Every Agent Harbor
   guest image **now** ships its OS's snapshot provider" and :406-407 "the pool is
   `ahpool`": WA3h/WA3j-l are `:status: planned`
   (`milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org:2416-2418,
   2522-2524, 2575-2577, 2614-2616`) and the packer pool is still `tank`
   (`infra/packer/variables.pkr.hcl:79`); the text should read as planned.
6. `milestones/Session-Starting-Points.plan.org:2365` (M41) carries the same wrong
   `ah health --self-check`; its deliverable boxes are unchecked although the
   command exists (the summary at :264-268 says partial).
7. `crates/ah-vm/src/images.rs:4` says the module backs `ah vm images fetch`, which
   does not exist.
8. `issues/2026-11-29-the-session-events-schema-closes-both-halves-of-every-event-so-no-event-validates.org`
   is still `:status: open`; 23d47e35ec fixed it (`unevaluatedProperties: false` on
   each composed event).
9. `milestones/Multi-OS-Testing.status.md:663/669/680` (M9) claims the SSE stream
   relays `fence*`/`host*` events; its ticked test (`m9_sse_e2e_tests.rs:326`)
   injects `Log` messages prefixed `fence.` instead, and no production code emits
   `fleet_fence`/`fleet_host` (G-cfg5).

## Unspecified behaviour noticed

- cache-backend: production preparation calls backends in-process through the
  `CacheBackend` trait (`crates/ah-named-starting-points/src/prepare.rs:503-514`
  `select_backend`), so per-definition schema validation runs only for backend
  processes and in the conformance suite; backend processes exit 0/1/2
  (`adapter.rs:137-155`); `protocol_version` is checked as `as_u64() == 1`
  before the schema; the reference backend refuses an unsorted `keep`
  (`invalid-request`) where the schema says only `uniqueItems`.
- project-materializer: the `snapshot_id` "canonical JSON" does not pin string
  escaping or number rendering, while the preparer recomputes it with serde_json's
  rendering and refuses a mismatch (`canonical.rs:52-99`, `preparer.rs:805-815`),
  so a materializer that escapes non-ASCII (Python's default) has every snapshot
  refused; a request without `protocol_version` is answered
  `unsupported-protocol-version` ("protocol version null"), not `invalid-request`;
  `config` is validated against `config_schema` only inside `describe`
  (`preparer.rs:318-320`), and NSP maintenance calls `resolve` without it; the
  preparer checks only plan.projects ⊆ requested (`validate.rs:167-174`).
- fleet-balance-snapshot: the contract type does not enforce value constraints
  on read (`Z` suffix, maxima, `contains any`, `minLength`), which matters once
  FBAL-M10 reads other servers' snapshots; the Rust reader refuses `5.0` for a
  count, which JSON Schema accepts; while the operator verdict is `unknown` the
  operator block's `attention_available_minutes_per_hour` carries the
  per-present-hour prior (flagged `basis: priors`, `operator.rs:115-127`).
- conf-schema-validate does not validate the `starting-point-definition.v1`
  goldens (`scripts/conf-schema-validate.sh:35`); only the Rust test covers them.
  No automated test validates any document against `session-events*.schema.json`.
- `$id` hosts are inconsistent and two carry typos
  (`https://schamas.blocksense.network/...config.schema.json`,
  `https://schemas.blocksense.network/agent-hardbor/session-events*.json`);
  `session-events.schema.json` keeps draft-07 `definitions` under a 2020-12
  `$schema`. `DefinitionRecipeBody` always serializes `commands`, `environment` and
  `toolchain`, so a recipe with only `commands` does not round-trip byte for byte.
- VM: the gosti binding has a connect timeout only (`gosti.rs:499`), no deadline
  on the local `vm-harness` child or the serve stream (owner question 7); a
  missing token makes `is_available()` false; an `exec` timeout is rounded up to
  whole seconds; a duplicate `create_vm` maps to `OperationFailed`, not
  `AlreadyExists`; the "AH-agnostic" trait carries AH concepts
  (`BootstrapCarrierPolicy`, `.ah-vm-owned-context`, baseline/image-store methods,
  `orchestrator.rs:147-234, 441-460, 1080-1227`); `enroll_executor` single-quotes
  the operator's access-point URL into a remote shell string (operator input on
  the operator's host; low).

## Questions for the owner

1. Tech-Stack.md is phrased as library recommendations. Is a custom rate-limit
   middleware (with `tower_governor` an unused dependency) and a hand-written
   Swagger UI page (with `utoipa-swagger-ui` an unused dependency) acceptable,
   or should the document name what is used?
2. Cache-backend `identity` is described as "safe as a file name" but its
   pattern allows `:`, and identities name files (`records.rs:163-165`,
   `store.rs:99-110`); on NTFS a `:` names an alternate data stream. Is the cache
   algebra Linux/macOS-only, or should `:` leave the pattern?
3. `protocol_version: 1.0` satisfies `const: 1` in both versioned schemas
   (JSON Schema number equality), but both seams of both protocols refuse it as
   another version. Accept it numerically, or say the version is an integer token?
4. Should the `snapshot_id` canonical JSON be pinned (for example to RFC 8785)?
5. Fleet balance: count specs and plans from the hosted checkout now, or record
   the limit (issue filed)? Should `running_work` stay "every live session" until
   sessions carry a kind of work (issue filed, waits on this)?
6. Must Reprobuild fragment names satisfy the materializer's `repository_id`
   pattern, and where is that checked (`crates/ah-reprobuild-materializer/src/repro.rs:120-123`)?
7. VM-Orchestration :164 says "Implementations internally enforce timeouts"; the
   gosti binding bounds only the connect. Is a per-verb deadline required?
8. Which install host is canonical, and is `agentharbor.dev` held by Agent
   Harbor (security issue filed)? Which identity provider should
   `ah executor provision --enroll` use (issue filed)?
9. Should `AH_SANDBOX_VM_ORCHESTRATOR` be Linux-only (G-vm7)? Is `ah vm images
   fetch` still wanted (G-vm5)?
10. Is `specs/Schemas/config.schema.json` meant to live beside the generated
    `specs/config.schema.expected.json`? If not, retire it (G-cfg1). Session
    timeline events (G-cfg5): planned or shipped, and which `fenceResult`/`hostLog`
    shape is authoritative, the schema's or `tests/fleet-e2e`'s?

## Out-of-scope candidates

- ah-fb: `specs/Fleet-Balance/Balance-Model.md:678` still calls `away_waste`
  proposed (the schema and Away-Hours.md say approved); Inference-Remedies.md §
  Acquisition open or capped has no producer and no plan (the snapshot never
  carries `inference`); `away_until` has no consumer.
- ah-top: `specs/Workspace-Repositories.md:589-591` lists the repository keys
  without `llm-policy` and `path-inputs`, which plain-git accepts
  (`crates/ah-git-materializer/src/membership.rs:81-105`).
- ah-cli: `specs/CLI/executor.md:206,222` documents `ah health --self-check`;
  `ah agent start --vm-orchestrator hyperv` refuses Hyper-V
  (`agent/start.rs:20228-20232`) while `ah vm` supports it; `specs/CLI/task.md` /
  `direct-launchers.md` list `continue` for `--auto-answer` (already recorded in
  `issues/2026-11-30-the-evaluation-scheduler-...org`).
- ah-top: `specs/Cloud-VM-Base-Images.md:454` says `ah health --self-check`;
  `specs/configuration-keys-inventory.md:1100` says all configuration is validated
  against `specs/Schemas/config.schema.json`, which nothing reads;
  `specs/Configuration.md:5883` and `:5915` are the prose side of the
  supported-agents issue and G-cfg4.
- REST-Service/API.md (another ah-misc part): `specs/REST-Service/API.md:8760-8778`
  (Event Ingestion) is the prose side of G-cfg5.

## Not read / limits

- Every document of the scope was read in full. Not readable from here: the
  external gosti contracts and Reprobuild sources (`repro bundle inspect`, the
  inner `restore.sh`), so cache-backend's "inspect writes nothing a backend or a
  target keeps" for the Reprobuild backend and the gosti envelope conformance rest
  on this repository's code and docs.
- Nothing was built or run. The DNS lookups in the install-host issue are the only
  observation made outside code reading.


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
| specs/Schemas/cache-backend.v1.schema.json | 46 | 41 | 1 | 0 | 4 | 0 | 1 |
| specs/Schemas/project-materializer.v1.schema.json | 47 | 36 | 7 (4 groups) | 0 | 4 | 1 | 3 |
| specs/Schemas/fleet-balance-snapshot.v1.schema.json | 48 | 37 | 5 | 0 | 1 | 2 | 4 |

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
| 37 | 878 | "requires lists the commands the target must already have" | DIFFERS (low) | delivery.rs:892-898 `requires()` vs `restore_script` :1044 (`dirname` unconditionally), :1046-1048 (`chmod`, `ln` when bootstrap), :1060 (`tail` on failure) | `issues/2026-12-10-the-reprobuild-delivery-restore-requires-omits-commands-its-restore-entry-runs.org` |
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
  goldens (`scripts/conf-schema-validate.sh:35`).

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

## Out-of-scope candidates

- ah-fb: `specs/Fleet-Balance/Balance-Model.md:678` still calls `away_waste`
  proposed (the schema and Away-Hours.md say approved); Inference-Remedies.md §
  Acquisition open or capped has no producer and no plan (the snapshot never
  carries `inference`); `away_until` has no consumer.
- ah-top: `specs/Workspace-Repositories.md:589-591` lists the repository keys
  without `llm-policy` and `path-inputs`, which plain-git accepts
  (`crates/ah-git-materializer/src/membership.rs:81-105`).


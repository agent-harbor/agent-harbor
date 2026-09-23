### Overview

Implementation tracker for [Remote-Mode](../specs/Remote-Mode.md). Each milestone
is sized so an implementation agent can complete it in a single focused pass, and
every milestone has an automated acceptance checklist that a review agent can
verify before merging.

This plan delivers the architecture and features defined in the Remote Mode
specification:
1. **Direct API Base URL (`--api-base-url <url>`)**: Stateless thin-client execution
   mode bypassing local auto-daemonization completely.
2. **Open Source Edition User Attribution**: Per-user API key mapping (`[auth.api_keys]`)
   and cooperative headers (`X-User-Id`) in single-user mode to attribute tasks and
   responses without schema migrations.
3. **Connected Servers Catalog (`ah servers`)**: Multi-server persistent configuration
   (`[servers.<name>]`) with AST-preserving editing and atomic permissions.
4. **Local Daemon Multi-Server Desktop Tray Aggregator**: Centralized monitoring on the
   developer workstation aggregating local sessions and remote server SSE streams into
   a unified tray icon token velocity feed and per-server breakdown.

Workflow rules:

- Implementation agents do **not** make commits; they edit and update this status file.
- A separate review agent verifies tests, runs the relevant test suites, confirms no
  regressions, and produces the commit for the milestone.
- Only one sub-agent edits the working tree at a time. Each fix becomes its own commit
  before the next fix begins.

---

### Milestones

#### M0 — Plan committed (this document)

- Status doc landed in `milestones/Remote-Mode.status.md`; milestone scopes locked.
- [x] Done with the commit that introduced this file.

#### M1 — Canonical `--api-base-url` Flag & Auto-Daemonization Bypass

**Goal:** Establish canonical `--api-base-url <url>` (and `AH_API_BASE_URL` env var) as the thin-client switch that completely replaces/bypasses auto-daemonization.

Scope:
- Add `--api-base-url <url>` to global CLI options in `crates/ah-cli/src/lib.rs` and `RestTargetArgs` in `crates/ah-cli/src/rest_cli.rs`.
- In `crates/ah-cli/src/rest_cli.rs`, when `--api-base-url` or `AH_API_BASE_URL` is set, completely skip reading `server.port` / `server.pid` and do not spawn `ah-server`.
- Route client requests directly to the designated API server using `ah-rest-client`.
- Remove or avoid introducing legacy `--remote-server` aliases.

Deliverables:
- [ ] Add `api_base_url: Option<String>` to `RestTargetArgs` in `crates/ah-cli/src/rest_cli.rs` and `crates/ah-cli/src/lib.rs`.
- [ ] Ensure `AH_API_BASE_URL` is automatically recognized via clap's env support.
- [ ] In `resolve_target_endpoint`, return `TargetEndpoint::DirectRemote(url)` when `api_base_url` is provided.
- [ ] Ensure `ensure_daemon_running` is never called when `TargetEndpoint::DirectRemote` is selected.
- [ ] Connect `ah session attach`, `ah task list`, and `ah agent start` to `TargetEndpoint::DirectRemote`.

Verification:
- test_name: `test_api_base_url_flag_bypasses_autodaemonization`
  description: Verifies that invoking `ah --api-base-url http://127.0.0.1:9999 list` does not spawn a local daemon and sends HTTP requests directly to port 9999.
  status: pending
- test_name: `test_api_base_url_env_var_honored`
  description: Verifies that setting `AH_API_BASE_URL=http://127.0.0.1:9999` selects direct remote execution when the CLI flag is omitted.
  status: pending
- test_name: `test_api_base_url_session_attach_connects_remotely`
  description: Verifies that `ah --api-base-url http://... session attach` connects its terminal WebSocket directly to the remote server.
  status: pending

Key Source Files:
- `crates/ah-cli/src/lib.rs` — CLI argument definitions and global flags.
- `crates/ah-cli/src/rest_cli.rs` — Endpoint resolution and daemon bypass logic.
- `crates/ah-rest-client/src/client.rs` — Direct HTTP REST client.

#### M2 — Open Source Edition User Attribution & Per-User API Keys

**Goal:** Provide lightweight user attribution in the OSS edition (`DeploymentMode::SingleUser`) via config-driven API keys and cooperative `X-User-Id` request headers.

Scope:
- Extend server auth configuration to accept a mapping of API keys to user names (`[auth.api_keys]`).
- Validate incoming API keys and map matching keys to `AuthenticatedTenantPrincipal.user_id`.
- Support unauthenticated or cooperative requests supplying `X-User-Id` in single-user mode.
- Attribute created tasks (`tasks.created_by_user_id`) and question responses (`user_questions.responder_user_id`) to the resolved user ID.
- Zero database migrations required (columns already exist in SQLite/PostgreSQL schema).

Deliverables:
- [ ] Add `api_keys: Option<HashMap<String, String>>` to `AuthConfig` and `TomlAuthConfig` in `crates/ah-rest-server/src/config.rs` and `crates/ah-rest-server/src/auth.rs`.
- [ ] Update `validate_api_key` to return `Result<Option<String>, ServerError>` yielding the attributed `user_id`.
- [ ] In `crates/ah-rest-server/src/middleware/tenant.rs`, populate `AuthenticatedTenantPrincipal.user_id` from validated API keys or `X-User-Id` headers when in `DeploymentMode::SingleUser`.
- [ ] In `crates/ah-rest-client/src/client.rs`, allow configuring an optional user ID header on outbound requests.
- [ ] Ensure task creation (`handlers/tasks.rs`) and user question responses (`handlers/feedback.rs`) record the resolved `user_id`.

Verification:
- test_name: `test_oss_api_key_maps_to_user_principal`
  description: Verifies an API key configured under `[auth.api_keys]` resolves `AuthenticatedTenantPrincipal.user_id` to the associated user name.
  status: pending
- test_name: `test_oss_x_user_id_header_resolves_user_id`
  description: Verifies an incoming `X-User-Id` header in single-user mode sets `user_id` on the principal and attributes new tasks to that user.
  status: pending
- test_name: `test_oss_question_response_attributes_responder_user_id`
  description: Verifies that submitting answers to user feedback questions stores the attributed user identity in `user_questions.responder_user_id`.
  status: pending

Key Source Files:
- `crates/ah-rest-server/src/auth.rs` — API key validation and user mapping.
- `crates/ah-rest-server/src/config.rs` — Auth TOML configuration schemas.
- `crates/ah-rest-server/src/middleware/tenant.rs` — Tenant principal resolution middleware.
- `crates/ah-rest-server/src/handlers/tasks.rs` — Task creation attribution.
- `crates/ah-rest-server/src/handlers/feedback.rs` — Question response attribution.

#### M3 — Connected Servers Catalog & CLI Management (`ah servers`)

**Goal:** Support persistent, multi-server definitions in `config.toml` (`[servers.<name>]`) with CLI subcommands for adding, listing, and removing servers.

Scope:
- Add `ServerCatalogConfig` and `ServerEntry` types in `crates/ah-config-types` and `crates/ah-cli/src/config.rs`.
- Implement `ah servers add <name> <url> [--api-key <key>] [--auth <type>]`, `ah servers list`, and `ah servers remove <name>`.
- Use AST-preserving TOML manipulation (via `toml_edit`) so comments and unrelated sections in `config.toml` are preserved.
- Enforce atomic file replacement using temporary files with `0600` permissions.
- Trigger `POST /api/v1/config/reload` on the local daemon when active so running background subscriptions reconcile immediately.

Deliverables:
- [ ] Add `[servers.<name>]` schema to `ah-config-types` (`crates/ah-config-types/src/server.rs`).
- [ ] Add `ah servers` CLI subcommand structure in `crates/ah-cli/src/server_catalog.rs`.
- [ ] Implement `ah servers add`, validating URL format and persisting the entry.
- [ ] Implement `ah servers list`, formatting configured servers into a clean terminal table with URL and auth mode.
- [ ] Implement `ah servers remove`, deleting the table entry cleanly.
- [ ] Add notification to running local daemon via `/api/v1/config/reload` with `subsystem: "servers"`.

Verification:
- test_name: `test_servers_add_persists_server_entry_atomically`
  description: Verifies `ah servers add dev https://dev.harbor.corp --api-key secret` writes `[servers.dev]` with `0600` file permissions and preserves existing comments.
  status: pending
- test_name: `test_servers_list_displays_all_entries`
  description: Verifies `ah servers list` formats all active server configurations into a structured table.
  status: pending
- test_name: `test_servers_remove_drops_entry`
  description: Verifies `ah servers remove dev` removes the `[servers.dev]` section from `config.toml`.
  status: pending
- test_name: `test_servers_mutations_signal_daemon_reload`
  description: Verifies mutating servers triggers `POST /api/v1/config/reload` against the local daemon.
  status: pending

Key Source Files:
- `crates/ah-config-types/src/server.rs` — Server catalog configuration types.
- `crates/ah-cli/src/server_catalog.rs` — `ah servers` subcommand implementation.
- `crates/ah-cli/src/config.rs` — TOML config editing and file writing routines.

#### M4 — Local Daemon Multi-Server Desktop Tray Monitoring Aggregator

**Goal:** Make the developer's local daemon aggregate fleet token velocity and active agents across all connected remote servers into the desktop system tray icon.

Scope:
- Extend `TokenRateAggregator` in `crates/ah-rest-server/src/tray_metrics.rs` to maintain concurrent SSE streams to all enabled servers (`GET /api/v1/metrics/tokens?scope=fleet`).
- Combine local workstation session activity with remote server activity into a unified `TrayActivity` frame emitted over loopback `GET /api/v1/metrics/tokens`.
- Populate `TrayActivity.executors` with breakdown by server/device name and online/offline status.
- Implement fault-tolerant reconnection: mark dropped server feeds as `online: false` without failing the local daemon or clearing local session metrics.
- Listen for config reload events on `"servers"` to add or drop background SSE connections dynamically.

Deliverables:
- [ ] In `crates/ah-rest-server/src/tray_metrics.rs`, add multi-server subscriber manager that spawns background tasks for configured remote servers.
- [ ] Sum `activeAgents` and `tokensPerSec` across local sessions and all connected remote servers.
- [ ] Populate `TrayActivity.executors` with local workstation and remote server entries (`deviceName`, `activeAgents`, `tokensPerSec`, `online`).
- [ ] Handle server disconnections gracefully by marking entries offline while keeping local feed uninterrupted.
- [ ] Handle `"servers"` subsystem reload in `crates/ah-rest-server/src/handlers/config_reload.rs`.

Verification:
- test_name: `test_tray_metrics_aggregates_local_and_remote_token_rates`
  description: Verifies local daemon `/api/v1/metrics/tokens` SSE stream emits aggregate `activeAgents` and `tokensPerSec` summing local sessions and remote server activity.
  status: pending
- test_name: `test_tray_metrics_reports_per_server_executor_breakdown`
  description: Verifies the `executors` array in `TrayActivity` includes status entries for local workstation and each connected remote server.
  status: pending
- test_name: `test_tray_metrics_marks_disconnected_server_offline_without_clearing_local_feed`
  description: Verifies that when an upstream server connection drops, its executor entry is marked `online: false` and the local tray feed continues publishing uninterrupted.
  status: pending

Key Source Files:
- `crates/ah-rest-server/src/tray_metrics.rs` — Token rate aggregation and snapshot formatting.
- `crates/ah-rest-server/src/handlers/metrics.rs` — Loopback SSE metrics endpoint.
- `crates/ah-rest-server/src/handlers/config_reload.rs` — Dynamic configuration reload.
- `electron-app/src/main/tray-metrics-feed.ts` — Desktop tray icon feed consumer.

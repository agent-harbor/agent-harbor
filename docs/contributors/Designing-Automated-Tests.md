# Designing Automated Tests

This guide is written for humans **and** Claude/Codex sub-agents. The goal of every change in this repo is to land tests at the **lowest meaningful layer** for the subsystem you're touching, and to make sure a **higher-layer test** also exercises the same behavior. Lowest-layer tests pin a unit's contract; higher-layer tests prove the contract still holds when the unit is wired into the system.

## Core Principles

1. **Lowest layer first.** A bug found in `ah review` is rarely best-tested by running `ah review` end-to-end. Find the function that _encodes the rule being violated_ and test it directly (unit or crate-integration test). Then add a higher-layer test that proves the unit's fix shows up at the user-facing boundary.
2. **Higher-layer coverage is non-negotiable.** A unit test that proves a CLI flag is parsed correctly is not coverage for "the CLI does the right thing." If a subsystem is reachable from a user-facing command, a test running that command must also cover the change. The unit test stops regressions cheaply; the high-layer test stops the contract from drifting at the seams.
3. **Test the failure path with the same scaffolding as the success path.** Every "the system rejects X" test should look like the corresponding "the system accepts Y" test plus one parameter change. If your repro is much more complicated than the happy-path test next to it, you're missing a helper or testing at the wrong layer.
4. **Deterministic by default.** Replace clocks, network, randomness, third-party agents, and external services with the scenario/proxy/mock infrastructure described below. Tests that flake because they shell out to a real API are not E2E tests, they are alarms.
5. **Discover before you write.** Use `cargo-test-catalog` (`just list-test-catalog --tag <subsystem>`) and `rg "fn test_.*<keyword>"` before adding new tests; almost every subsystem already has a harness you should extend instead of duplicating.

## Decision Tree: "I'm changing X — what tests do I need?"

Walk the tree top-to-bottom. Stop at the first row that matches; you owe tests at that row **and every row above it**.

| If the change touches…                                                     | Add lowest-layer test in…                                                                 | Add higher-layer test in…                                                                                    |
| -------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| A pure function, parser, or data structure                                 | the same crate's `#[cfg(test)] mod tests`                                                 | —                                                                                                            |
| A function inside one crate consumed by other crates in the same workspace | the same crate's `tests/` directory                                                       | `tests/integration/` if cross-crate behavior matters                                                         |
| A CLI flag, command, or argv resolver                                      | a unit test on the resolver in `crates/ah-cli/src/`                                       | `tests/e2e-tests/<command>-integration/` or `acp-client-runs-scenario`                                       |
| Agent launcher behavior (`ah claude`, `ah codex`, …)                       | `crates/ah-agents/src/<agent>.rs` `prepare_launch` argv inspection                        | `tests/e2e-tests/acp-client-runs-scenario/matrix_*.rs` (cross-agent parity)                                  |
| Multiplexer (tmux/zellij/screen/ah) integration                            | `crates/ah-mux/src/<mux>.rs` `#[cfg(test)] mod tests` using a fake `tmux` script          | scenario test under `tests/e2e-tests/` that opens a real pane                                                |
| Snapshot provider (ZFS/Btrfs/AgentHarborFS/Git)                            | `crates/ah-fs-snapshots-<provider>/` unit tests                                           | `tests/fs-snapshots-test-harness/` provider-agnostic suite                                                   |
| Session lifecycle (start/pause/resume/cleanup)                             | `crates/ah-core/src/local_task_manager.rs` unit                                           | `tests/e2e-tests/acp-client-runs-scenario/local_task_harness_tests.rs`                                       |
| REST endpoint                                                              | `crates/ah-rest-server/src/handlers/*.rs` unit                                            | `tests/e2e-tests/acp-client-runs-scenario/rest_*.rs`                                                         |
| TUI view/viewmodel                                                         | `crates/ah-tui/src/view_model/` unit                                                      | `crates/ah-tui/tests/snapshot_*.rs` golden snapshot                                                          |
| Recorder / `ah agent record`                                               | `crates/ah-cli/src/agent_launchers.rs` argv test                                          | `tests/e2e-tests/acp-client-runs-scenario/recorder_*.rs`                                                     |
| Review system (`ah review`)                                                | `ah-lib/tests/review-*.test.ts` (the loop) + `crates/ah-cli/src/review/` unit (the steps) | `tests/e2e-tests/review-conformance/`, `tests/e2e-tests/review-harness/` (see "Review System Testing" below) |
| Agent output schema (reviewer JSON, supervisor decision JSON)              | a validator unit test in the crate that owns the schema                                   | a follow-up-message test (see "Gate-Then-Nudge Testing")                                                     |
| IDE integration (Vim/Emacs side panel)                                     | the IDE plugin's own test runner                                                          | `tests/ide-e2e-harness/` + `ide-e2e-{vim,emacs}` crates                                                      |
| Fleet / executor lifecycle                                                 | `crates/ah-fleet-*/` unit                                                                 | `tests/e2e-tests/fleet-e2e/`, `fleet-vm-e2e/`, `fleet-container-harness-local/`                              |
| Long-horizon driver behavior                                               | `crates/loop-driver-poc/` unit                                                            | `tests/unified-e2e/`                                                                                         |
| WebUI store/service                                                        | `webui/app/src/**/__tests__/` Vitest unit                                                 | `webui/app/src/test/__tests__/` scenario + `webui/e2e-tests/` Playwright                                     |

**Always check the [Component → Test Location Quick Reference](#component--test-location-quick-reference) at the bottom before writing a new harness; that table is the canonical mapping.**

## Shared Infrastructure

### Scenario Format

YAML timeline format used across TUI, WebUI, mock server, ACP harnesses, and LLM API Proxy.

**Location:** `tests/scenarios/`, component-specific dirs

**Spec:** [Scenario-Format.md](../../specs/Scenario-Format.md)

```yaml
timeline:
  - at: 0s
    action: user_clicks
    target: go_button
  - at: 1.5s
    event: api_response
    endpoint: POST /api/v1/tasks
    body: { session_id: 'session-123' }
  - at: 3s
    assertion:
      check: sessions.length == 1
```

### Mock Agent

**Binary:** `mock-agent` in `crates/mock-agent/`

ACP-compliant agent that provides deterministic behavior from scenario files.

**Architecture Note - ACP Server Role:**

Mock-agent operates as an **ACP server/agent** - it tells the ACP client what to do:

```
  Mock-Agent (ACP Server)              ACP Client (executes operations)
  =====================               ================================
  Reads scenario file                 Receives ACP requests
  Sends ACP requests:                 Executes them on real filesystem:
    "writeTextFile X"         →         Actually writes file X
    "terminal/create cmd"     →         Actually runs command
    "requestPermission"       →         Prompts for permission
```

**Key insight:** When mock-agent's scenario includes file edits or terminal commands,
the **ACP client** (REST server, LocalTaskManager, etc.) actually executes those
operations. The effects are REAL, making these true E2E tests.

**Two usage modes:**

1. **With LLM API Proxy:** Real agents connect to proxy, proxy returns scripted LLM responses
2. **Direct:** `mock-agent --scenario path.yaml` reads scenarios directly (no proxy needed)

In both modes, the ACP client that connects to mock-agent executes real operations.

### Test Catalog

**Tool:** `cargo-test-catalog` in `crates/cargo-test-catalog/`

**Guide:** [test_catalog.md](../webui-testing/test_catalog.md)

Discovers Rust tests by parsing doc comments for metadata (`@tag`, `@spec`). Use this to find existing tests before writing new ones.

```bash
# List all tests with summaries
just list-test-catalog

# Filter by tag
just list-test-catalog --tag auth
just list-test-catalog --tag agentharborfs

# Show statistics
just stats-test-catalog

# Generate nextest filter for tagged tests
cargo nextest run -E "$(cargo test-catalog nextest-filter --tag smoke)"
```

**Test documentation format:**

```rust
/// Verifies branch binding prevents concurrent modifications.
///
/// Validates specs/AgentHarborFS/Control-Plane.md#R4.1 (Branch Binding Semantics).
///
/// @tag agentharborfs
/// @tag integration
/// @spec specs/AgentHarborFS/Control-Plane.md#R4.1
#[test]
fn test_branch_binding_mutual_exclusion() { }
```

**Quick discovery alternatives:**

```bash
# Find tests by name pattern
rg "fn test_.*snapshot" --type rust

# List test files in a crate
ls crates/agentharborfs-core/tests/

# List all test names (no metadata)
cargo test -p agentharborfs-core -- --list
```

## Mocking Third-Party External Services

When Agent Harbor integrates with an external service that we don't
control — an LLM, a chat platform (Telegram/Slack/Discord/Teams/Zulip),
or an issue tracker (GitHub/GitLab/JIRA/Linear/…) — tests follow a
single rule:

> **Mock only the LLM and the third-party platform. Nothing else.**

This means: AH's REST server, dispatcher, supervisor, message store,
session machinery, CLI, and WebUI all run for real in the test. The
agent binary itself runs for real (often via `mock-agent` scripted by
a YAML scenario, or via the LLM API Proxy in front of a real
agent). The only fake parts are (a) the LLM's responses and (b) the
external platform's HTTPS/WebSocket surface. Everything in between
exercises real code.

**Why this rule:** the failure modes we care about — race conditions
between supervisor and dispatcher, schema drift between handler and
DB, end-to-end signature verification — only show up when the
real components are wired together. A test that mocks the dispatcher
to prove the dispatcher works is a tautology.

### The standard pattern

For every third-party platform, the adapter ships with **two
implementations** of a thin client trait:

```rust
#[async_trait]
pub trait <Platform>ApiClient: Send + Sync {
    async fn send_message(&self, ...) -> Result<...>;
    async fn fetch_thread(&self, ...) -> Result<...>;
    async fn get_user(&self, ...) -> Result<...>;
    // platform-specific methods
}

pub struct Real<Platform>ApiClient { reqwest_client: reqwest::Client, base_url: Url, ... }
pub struct Mock<Platform>ApiClient { scripted_responses: Mutex<...>, recorded_calls: Mutex<...> }
```

Production binds `Real<Platform>ApiClient`; tests bind
`Mock<Platform>ApiClient`. The mock is **driven by a scenario file**
in the same YAML format as `mock-agent` scenarios — one timeline of
events the test wants the platform to emit, plus optional assertions
about outbound calls the adapter should make.

For HTTP-level testing (when we want to exercise the real adapter's
HTTP serialization + retries + auth headers), `wiremock` stands in
for the platform's REST surface. The adapter's `base_url` field
points at the wiremock server's URL; the rest of the adapter runs
unchanged. This is the layer that catches bugs in our auth header
construction, JSON serialization, pagination loops, and rate-limit
backoff.

For inbound webhook delivery, tests POST a scenario-defined payload
directly at AH's webhook endpoint (`POST /api/v1/chat/{network}/webhook/{secret}`).
The dispatcher, supervisor, DB, and REST stack all see a real
request and exercise the full inbound path.

For inbound WebSocket transports (Discord gateway; Slack Socket Mode),
mocking the WS frames directly is brittle (heartbeats, resume tokens,
sharding). Instead, define a `<Platform>GatewayTransport` trait
with `async fn next_event() -> Event` and `async fn send(...) -> ...`,
back it with `twilight_gateway::Shard` in production and an in-memory
channel in tests. The framing protocol is not the part of the system
we care about exercising.

### Per-platform mock surface (entry table)

The table below points at the right mock seam for each adapter we
plan to ship. Most use wiremock at the HTTP edge plus a thin client
trait; the deviations are noted.

| Platform                                                            | HTTP edge                                         | Inbound transport                                                                                                               | Auth-stub strategy                                                                       | Special considerations                                                                    |
| ------------------------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| Telegram                                                            | wiremock for Bot API                              | `MockTelegramApiClient` + scenario-POSTs at webhook URL                                                                         | Plaintext bot token in test fixture                                                      | (shipped — reference impl)                                                                |
| Slack                                                               | wiremock for `slack.com/api/*`                    | Synthetic `application/json` POSTs at Events API receiver; for Socket Mode dev path, `SocketModeTransport` trait + channel mock | Static signing-secret fixture; bot token in test config                                  | `slack-morphism` 2.x for the typed client                                                 |
| Discord                                                             | wiremock for HTTPS calls                          | `GatewayTransport` trait + in-memory event channel; ignore real WS framing                                                      | Static bot token; signing-key fixture for Interactions webhook                           | `twilight` family (modular, trait-friendly)                                               |
| Microsoft Teams                                                     | wiremock for Bot Framework activities + Graph API | Synthetic activity POSTs at `/api/messages`                                                                                     | Fixed JWKS test signing key + AAD app-id fixture                                         | Cover ADF round-trip in the adapter's unit tests                                          |
| Zulip                                                               | wiremock for REST + EventQueue long-poll          | EventQueue `GET /events` returns scripted batches; test simulates `BAD_EVENT_QUEUE_ID` reregister                               | API key fixture; per-realm base URL parameterized                                        | (per-tenant base URL is the only extra knob)                                              |
| GitHub                                                              | wiremock for `api.github.com` + GraphQL           | Synthetic `issue_comment`/`pull_request_review_comment`/etc. POSTs at the GitHub App webhook URL                                | Fixed RSA keypair fixture for the App PEM; `octocrab` builds installation tokens from it | `octocrab` (typed REST+GraphQL); secondary rate-limit retry path needs dedicated coverage |
| GitLab                                                              | wiremock for REST + GraphQL                       | Synthetic Note Hook / Issue Hook POSTs at the webhook URL                                                                       | Per-tenant OAuth client_id/secret fixture + Group Access Token fixture                   | Self-hosted base-URL parameterized; HMAC-SHA256 `webhook-signature` verification          |
| Atlassian (JIRA/Bitbucket/Confluence)                               | wiremock for `*.atlassian.net`                    | Synthetic Connect-app webhook POSTs                                                                                             | Fixed per-install HS256 `sharedSecret` + RS256 JWKS for lifecycle                        | ADF (Markdown→ADF) serializer has its own unit-test budget                                |
| Linear                                                              | wiremock for `api.linear.app/graphql`             | Synthetic `AppUserNotification` POSTs; payload includes `Linear-Signature` HMAC                                                 | Static webhook secret + OAuth `actor=app` token fixture                                  | Cover the 10-second `thought` acknowledge deadline in the dispatcher harness              |
| Shortcut, Height, Plane                                             | wiremock for REST                                 | Synthetic webhook POSTs (Plane: per-tenant base URL)                                                                            | Static API token fixture                                                                 | Plane needs per-tenant base URL fixture                                                   |
| Asana, ClickUp, Monday, ADO Boards, YouTrack, Gitea, Notion, Trello | wiremock for REST/GraphQL                         | Synthetic per-resource webhook POSTs                                                                                            | OAuth refresh-token fixture per platform                                                 | Monday is GraphQL-only; ADO+YouTrack+Gitea need per-tenant base URL                       |

### Test-suite location for adapters

The integration tests for each adapter live in
`crates/ah-rest-server/tests/<platform>_<milestone>.rs`, following
the Telegram precedent
(`chat_telegram_roundtrip.rs`, `telegram_m2.rs`, …, `telegram_m5.rs`).
Cross-network parity tests (e.g., "Flow B in-room picker works
identically on Telegram, Slack, and Discord") live under
`tests/e2e-tests/acp-client-runs-scenario/` in a new `chat_matrix_*.rs`
group.

For BoundedThread adapters (issue trackers), the canonical test
shape is:

1. Test boots AH REST server + DB + dispatcher + supervisor.
2. Test boots `mock-agent` driven by a YAML scenario.
3. Test boots a wiremock server stubbing the platform's REST/GraphQL
   responses (issue-fetch, comment-post, user-lookup).
4. Test pre-loads a `chat_org_installs` row + `chat_project_bindings`
   row so the dispatcher will route inbound events.
5. Test POSTs a scenario-defined webhook payload at AH's
   `/api/v1/chat/{network}/webhook/{secret}` endpoint.
6. Dispatcher fetches the full thread from wiremock (one round-trip),
   invokes mock-agent, mock-agent emits a reply via ACP.
7. Dispatcher's outbound calls `ConversationalChannel::send()` →
   wiremock receives the comment-post.
8. Test asserts (a) wiremock received the expected outbound payload,
   (b) the binding's `last_seen_at` updated, (c) AH's
   `channel_messages` store reflects the conversation.

For SlidingWindow adapters (chat), the shape is similar but adds the
attention-model classifier (ambient buffering vs. invoke-on-mention).

### Anti-patterns

- **Mocking AH internals.** If a test needs a "fake dispatcher" or a
  "fake supervisor", the design is wrong — refactor until the real
  ones can be wired up under the test. AH internals exercising AH
  internals is the entire point of these tests.
- **Real third-party API calls in tests.** Even for a "smoke test."
  Network flakes, credential rotation, and rate limits will eat the
  CI budget. The only acceptable real-network test is the manual
  production cutover step in the milestone's runbook.
- **Re-implementing the platform's signature scheme in the test, or
  checking the adapter only against itself.** The adapter's signing
  helper (`compute_signature`) is pinned by known-answer tests: fixed
  vectors from the platform's documentation, or captured real deliveries,
  each with its exact signed bytes, secret and expected signature. The
  production verifier accepts those and rejects the same delivery with a
  modified body, a wrong secret and, where the platform defines one, a
  stale timestamp. Once pinned, the helper signs the other fixtures (a
  one-line helper), then the test POSTs the resulting signed body. A
  helper that only agrees with its own verifier would pass while real
  deliveries fail.
- **Per-test ad-hoc wiremock setup.** Build per-platform helpers in a
  `<platform>_mock_helpers.rs` module under
  `crates/ah-rest-server/tests/`. The Telegram-Chat M0-M5 tests are
  the reference.

## E2E Test Suites

**Location:** `tests/e2e-tests/`

Six test suites covering agent integration, delivery mechanisms, and third-party agent behavior.

### acp-client-runs-scenario (Main E2E Harness)

**Design doc:** [ACP-Scenario-Test-Design.md](../../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md)

Tests mock **only the LLM** via LLM API Proxy. Everything else runs for real: agent binaries, tool execution, filesystem operations. The same principle extends to chat-platform and issue-tracker adapters: see "Mocking Third-Party External Services" above.

**What it tests:**

| Category            | Test files                                                                          | Coverage                                     |
| ------------------- | ----------------------------------------------------------------------------------- | -------------------------------------------- |
| Agent integration   | `opencode_integration.rs`, `codex_integration.rs`                                   | Real agents with LLM API Proxy               |
| Delivery mechanisms | `acp_harness_tests.rs`, `local_task_harness_tests.rs`, `rest_task_harness_tests.rs` | AcpClient, LocalTaskManager, REST+SSE        |
| REST server         | `live_access_point.rs`, `rest_workspace_modes.rs`, `rest_task_tool_execution.rs`    | Full REST API with real agents               |
| Session writers     | `opencode_session_writer.rs`, `codex_session_writer.rs`, `goose_session_writer.rs`  | Third-party agent output parsing             |
| Native TUI parsing  | `native_tui_harness_tests.rs`, `native_tui_parity.rs`, `opencode_native_tui.rs`     | Terminal output → structured events          |
| API translation     | `live_api_styles.rs`, `live_translation.rs`                                         | OpenAI/Anthropic format conversion           |
| Matrix tests        | `matrix_*.rs`                                                                       | Same scenario across all agents              |
| Harness parity      | `matrix_harness_parity.rs`                                                          | Event consistency across delivery mechanisms |

**Three delivery harnesses:**

| Harness            | Tests                   | Agent spawning                    |
| ------------------ | ----------------------- | --------------------------------- |
| `AcpClientHarness` | Direct ACP JSON-RPC     | Real agents via LLM API Proxy     |
| `LocalTaskHarness` | LocalTaskManager socket | `mock-agent` via `ah agent start` |
| `RestTaskHarness`  | REST API + SSE          | Scenario playback (no real agent) |

**Agent quirks documented in matrix tests:**

| Agent    | Quirk                                                    |
| -------- | -------------------------------------------------------- |
| OpenCode | Returns `EndTurn` instead of `Cancelled` on cancellation |
| OpenCode | Does not emit `CurrentModeUpdate` notifications          |

### Other E2E Suites

| Suite                        | Location                                      | Purpose                                                |
| ---------------------------- | --------------------------------------------- | ------------------------------------------------------ |
| `agent-activity-integration` | Deterministic helper binaries for TUI testing | `test-exit`, `test-output`, `test-child-spawner`, etc. |
| `task-executor-integration`  | Long-horizon task execution                   | Strategy selection, native vs agent-harbor comparison  |
| `native-tui-mode`            | Native TUI mode tests                         | Terminal capture without Agent Harbor UI               |
| `claude-code-fork`           | Claude Code forking behavior                  | Fork-specific test cases                               |
| `ask-expert-integration`     | Ask-expert command tests                      | Expert query flows                                     |

## TUI Testing

**Location:** `crates/ah-tui/`

**Spec:** [TUI-Testing-Architecture.md](../../specs/TUI-Testing-Architecture.md)

### Architecture

MVVM separation enables testing without rendering:

- **Model:** Domain state, no I/O. Test with `update(msg)` calls.
- **ViewModel:** Presentation state derived from Model. Test state derivations.
- **View:** Ratatui rendering from `&ViewModel`. Test with `TestBackend`.

### Key Techniques

**Fake time:** `#[tokio::test(start_paused = true)]` + `time::advance()`

**Golden snapshots:** Ratatui `TestBackend` → buffer serialization → insta comparison

**Scenario runner:** Loads YAML, injects keys/events, advances time, captures snapshots

```rust
// Example step execution
for step in scenario.steps {
    match step {
        Step::Key(key) => runtime.inject_key(key),
        Step::Sse(event) => runtime.inject_sse(event),
        Step::Snapshot(label) => runtime.capture_golden(label),
        Step::AssertVM(check) => runtime.assert_viewmodel(check),
    }
    runtime.step(); // Single deterministic update + draw
}
```

### Commands

```bash
just run-mock-tui-dashboard                    # Synthetic data
just manual-test-tui --repo NAME --fs TYPE     # Real TUI with test repo
```

## WebUI Testing

**Location:** `webui/app/src/` (unit), `webui/e2e-tests/` (E2E)

**Docs:** `docs/webui-testing/`

### Layers

| Layer        | Location                 | Framework          | What it tests                      |
| ------------ | ------------------------ | ------------------ | ---------------------------------- |
| Service unit | `src/services/*.test.ts` | Vitest             | Clock, ApiClient, SSEManager       |
| Store unit   | `src/state/__tests__/`   | Vitest + TestClock | LiveStore logic with mock services |
| Scenario     | `src/test/__tests__/`    | Vitest + YAML      | Multi-step flows with fake time    |
| E2E          | `e2e-tests/tests/`       | Playwright         | Real browser behavior              |

### Effect.ts TestClock

Deterministic async testing - no real delays:

```typescript
store.updateDraftLocal('draft1', { prompt: 'Hello' });
clock.advance(600); // Instant
await clock.flush();
expect(store.getDraft('draft1')?.saveState).toBe('saved');
```

### Mock Server Isolation

Each E2E test gets unique `tenant_id` for parallel execution:

```typescript
const context = mockServer.createTestContext('my-test');
await context.setSessionsState([{ id: 'session-1', status: 'running' }]);
await page.goto(`/?${context.getQueryParams()}`);
```

### Commands

```bash
just webui-test-unit       # <10s
just webui-test-scenario   # <30s
just webui-test-e2e        # <2min
just webui-test-all
```

## AgentHarborFS Testing

**Location:** `crates/agentharborfs-*`

### Unit Tests

`agentharborfs-core`: VFS operations, CoW logic, snapshot/branch handling

### POSIX Conformance

**Tool:** pjdfstest (third-party, requires sudo)

**Guide:** [PJDFSTest-Guide.md](../PJDFSTest-Guide.md)

```bash
just test-pjdfstest-suite              # Full suite
just pjdfs-cat chmod                   # Single category
just pjdfs-file tests/chmod/00.t       # Single test file
```

**Categories:** chflags, chmod, chown, ftruncate, granular, link, mkdir, mkfifo, mknod, open, posix_fallocate, rename, rmdir, symlink, truncate, unlink, utimensat

## CLI Testing

**Location:** `crates/ah-cli/`

**Spec:** [Testing-Architecture.md](../../specs/Testing-Architecture.md)

### Hidden Test Flag

`--agent=mock` launches mock-agent instead of real agent. Not shown in help.

`--agent-flags "..."` forwards args to agent binary.

### Terminal Capture

vt100 parser + insta golden snapshots. Mock agent calls test-executor RPC at labeled moments:

```
POST /snapshot { label: "after_branch_created" }
```

### Verification Matrix (from spec)

| Test Group | What it verifies                                                                       |
| ---------- | -------------------------------------------------------------------------------------- |
| TA-1       | In-place local mode, task files, metadata commits, editor flow, non-interactive guards |
| TA-2       | `--working-copy` and `--fs-snapshots` resolution                                       |
| TA-3       | Remote mode with mock API server                                                       |

## Electron GUI Testing

**Location:** `electron-app/tests/`

**Guide:** [running-gui-tests.md](running-gui-tests.md)

### Backends

| Target                            | Backend                                     |
| --------------------------------- | ------------------------------------------- |
| `electron-test-unit`              | None (fast)                                 |
| `electron-test-mock`              | Rust mock server with scenario playback     |
| `electron-test-integration`       | Minimal Node.js mock (`webui/mock-server/`) |
| `manual-test-electron-production` | `ah webui` (real stack)                     |

## Rust Crate Tests

### Locations

- **Unit:** `crates/<name>/src/` with `#[cfg(test)]`
- **Crate integration:** `crates/<name>/tests/`
- **Cross-crate:** `tests/integration/`, `tests/acceptance/`

### Commands

```bash
just test-rust                      # All Rust tests
just test-rust-single <test_name>   # Single test (faster iteration)
```

### Test Output Convention

From AGENTS.md:

- Each test creates unique log file
- On success: minimal output
- On failure: print log path and size (preserve AI context budget)

`just test-rust` (based on `cargo nextest`) already satisfied this guideline very well without any special provisions in the code.

## Extending a Matrix Test (sandbox modes, working-copy modes, fs-snapshots, agents)

Many regressions in this repo are _combinatorial_: a feature works for `--working-copy isolated` but breaks for `--working-copy worktree`, or works for `claude` but breaks for `codex`, or works with sandbox off but breaks with the default sandbox profile. The fastest way to land coverage for these is to extend an existing matrix harness rather than write a new test from scratch.

**Existing matrix dimensions:**

| Dimension                                                                                                                      | Harness                                                                                     | Test files                                                 | How values are enumerated                     |
| ------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------- | ---------------------------------------------------------- | --------------------------------------------- |
| Agent (claude / codex / opencode / goose / copilot / cursor / gemini / qwen / amp)                                             | `tests/e2e-tests/acp-client-runs-scenario/`                                                 | `matrix_*.rs`, `agent-matrix-stuck-commands`               | const array driven by `rstest`/`parameterize` |
| Delivery mechanism (ACP / LocalTask / REST)                                                                                    | `tests/e2e-tests/acp-client-runs-scenario/`                                                 | `matrix_harness_parity.rs`                                 | `TestHarness` trait + per-flavor impl         |
| FS snapshot provider (auto / zfs / btrfs / agentharborfs-fuse / agentharborfs-fskit / agentharborfs-interpose / git / disable) | `tests/fs-snapshots-test-harness/`                                                          | provider-agnostic suite                                    | `FsSnapshotsType` enum                        |
| Working-copy mode (auto / cow-overlay / worktree / in-place / isolated)                                                        | `tests/fs-snapshots-test-harness/` and `crates/ah-cli/src/agent/workspace.rs` tests         | `effective_workspace_prepare_fs_snapshots` is the resolver | `WorkingCopyMode` enum                        |
| IDE (Vim / Emacs / Vim9 fallback)                                                                                              | `tests/ide-e2e-harness/`                                                                    | `ide-e2e-{vim,emacs}/tests/`                               | per-IDE crate                                 |
| Sandbox mode (default profile / `--no-sandbox` / `--allow-network`)                                                            | partial — `tests/sandbox-integration/` covers cgroups, but launcher-side coverage is sparse | open: add `agent-matrix-sandbox-modes`                     | extend `agent-matrix-stuck-commands` pattern  |

**To add a new dimension to an existing matrix:**

1. Identify the matrix entry point (the `rstest`/parametrize macro or the `for variant in VARIANTS` loop).
2. Add the new dimension as a small enum next to the existing dimension (e.g., `SandboxMode { Default, NoSandbox, AllowNetwork }`).
3. Use `#[case(...)]` (or extend the inner loop) so the same scenario runs once per cell.
4. Gate the impossible cells with `#[ignore]` _only_ if the platform truly can't run it (e.g., `agentharborfs-fskit` on Linux). Never gate a cell because "it currently fails" — that hides the regression you're trying to catch.
5. If a cell is expected to fail today, mark it `#[expect_fail]` (or equivalent) so the test bin still proves the unexpected-pass and the expected-fail invariants.

**Worked example (issues A and D):** `--working-copy isolated --sandbox <mode>` for the claude direct launcher is a 2-dimensional cell (working-copy × sandbox) inside the agent-matrix. Extend `agent-matrix-stuck-commands` with both axes; the cell `(isolated, default-sandbox, claude)` should be the failing test that pins issue A. Once issue A is fixed, the cell flips to passing without touching the test.

## Gate-Then-Nudge Testing (agent output enforcement)

The long-horizon spec ([Long-Horizon-Task-Execution.md § Execution & Verification Loop](../../specs/Long-Horizon-Task-Execution.md#execution--verification-loop)) prescribes that when an agent ends its turn without producing the expected output (e.g., missing JSON report, missing commit, malformed schema), the orchestrator sends a **follow-up ACP message** into the same live session and gives the agent up to **three more turns** to produce the correct output. After the retry budget is exhausted, the run is marked as an infrastructure failure.

**Anatomy of a gate-then-nudge test:**

```text
1. Boot the agent in a controlled session (LocalTaskHarness or AcpClientHarness).
2. Drive it through one turn that intentionally fails the gate
   (e.g., scripted reviewer writes invalid JSON).
3. Assert the gate detected the failure (`validateReviewReport` in
   `ah-lib/loops/review-gates.ts` throws).
4. Assert a SendPrompt was emitted on the prompt subscriber socket whose body
   contains the documented nudge text (the spec section is the contract).
5. Drive the agent through one more turn that produces correct output.
6. Assert the gate now passes and the orchestrator does NOT emit another nudge.
7. Re-run with a scripted reviewer that fails four turns in a row (the first
   turn and the three nudged ones) and assert exactly three nudges, then a
   final infrastructure-failure status. A reviewer that first succeeds on
   its fourth turn passes.
```

**Where to put these tests:**

- The follow-up delivery mechanism (REST `POST /api/v1/sessions/{id}/prompt` → `TaskManagerMessage::SendPrompt` → ACP `session/prompt`) lives in `crates/ah-rest-server/`, `crates/ah-core/src/local_task_manager.rs`, and `crates/ah-cli/src/agent/start.rs`. Lowest-layer unit tests in each crate plus a parity test in `crates/ah-rest-server/tests/acp_prompt.rs`.
- The gate-then-nudge orchestration is the responsibility of whichever caller validates the agent's output (e.g., `ah review` for reviewer schema, the loop driver for supervisor decisions). Test that caller's retry loop directly against a fake agent that returns scripted outputs (use `mock-agent` with a multi-turn scenario, or a tmpdir `claude` shim).
- Cross-suite parity: `tests/e2e-tests/acp-client-runs-scenario/` should grow a `nudge_*.rs` group that exercises the follow-up path through every delivery harness.

**Existing pieces to reuse:** `crates/ah-rest-server/tests/acp_prompt.rs`, `crates/ah-rest-server/tests/session_prompt_rejection_tests.rs`, `crates/ah-core/src/task_manager_wire.rs::TaskManagerMessage::SendPrompt`.

## Review System Testing (`ah review` end-to-end)

`ah review` exercises a tall slice of the system: prompt assembly, agent launch, workspace isolation, multiplexer panes, daemon discovery, REST visibility, schema validation, archive, and cleanup. Most regressions are best caught with one of three layered approaches.

**Layer 1 — unit tests of the loop and of what it composes.** `ah review`'s loop is the ah-lib loop `ah-lib/loops/review-fan-out.ts`, an orchestration-SDK consumer; its decisions — concurrency, which tree each reviewer runs in, the schema gate's nudges, collection, the manifest, the archive, what is kept — are tested against a scripted SDK (`ah-lib/tests/review-sdk-double.ts`, which provisions real git worktrees) in `ah-lib/tests/review-fan-out.test.ts`, `review-collection.test.ts` and `review-fan-out-override.test.ts`. The gates and prompts are pure TypeScript (`review-gates.ts`, `review-prompts.ts`) with their own unit tests. What stays in Rust — the launch envelope and its rendering (`ah-rest-api-contract`), the daemon's sub-session workspaces (`ah-rest-server`'s `sub_session_workspace`), the run's record (`crates/ah-cli/src/review/run.rs`), the coordinator merge and `cleanup_review_run_resources` — are pure or near-pure functions and should have unit tests for every documented branch. `crates/ah-cli/tests/review_is_a_workflow.rs` keeps the loop, and any side channel around the SDK, out of Rust.

**Layer 2 — fake-agent integration tests in `tests/e2e-tests/review-harness/`** (to be created — see Issue C). Use a tmpdir `claude` shim that reads a scripted scenario:

- "Reviewer succeeds, writes a passing JSON report and one commit" — assert archive contains the JSON, the wrapper status is 0, the workspace is cleaned, the commit shows up under `refs/ah-review/<run-id>/<reviewer>` (or wherever the harvesting layer puts it).
- "Reviewer succeeds at fixing but forgets to commit" — assert the gate fires and a nudge is sent.
- "Reviewer hallucinates a fix path that doesn't exist in the diff" — assert the hallucination guard (see Issue G) flips the verdict to fail and a nudge is sent.
- "Reviewer fails three times in a row" — assert infrastructure-failure status and that the workspace is still cleaned (no leak).
- "Coordinator merges N reviewer branches; one conflicts with another" — assert the merge step runs, surfaces the conflict, and leaves a usable mergeable state on main per `specs/Long-Horizon-Task-Execution.md:1072`.

**Layer 3 — real-agent matrix in `tests/e2e-tests/acp-client-runs-scenario/`.** A parametrized cell `(agent ∈ {claude, codex, …}, sandbox ∈ {default, no-sandbox}, working-copy ∈ {isolated, in-place, worktree}, fs-snapshots ∈ {auto, git, agentharborfs-fuse})` running one canonical review scenario. This catches the cross-agent and cross-platform regressions that the fake-agent tests can't.

**Anti-patterns:**

- Driving `ah review` from a shell `for` loop in CI. Always go through the matrix harness so failures are reported per-cell and per-dimension.
- Relying on the real `claude` binary in unit tests. Use the tmpdir shim — it's deterministic, runs in ~100ms, and proves the wrapper script semantics without paying for an LLM round-trip.
- Asserting on `coordinator.log` text. The log format changes; assert on `parallel-reviewers.json`, the `*.status` files, and the archived `reports/*.json` instead.

## Workspace Isolation Tests (`fs-snapshots-test-harness`)

`tests/fs-snapshots-test-harness/` is the canonical place to prove that an "isolated" reviewer workspace is actually isolated. It should answer at least the following questions, parameterized over `(WorkingCopyMode, FsSnapshotsType)`:

- A prepared isolated workspace at `HEAD` has a clean `git status` (no spillover from the parent's uncommitted edits — see Issue E).
- Two prepared workspaces from the same `HEAD` don't share working-tree state — a write in one is invisible to the other until merged.
- After cleanup, no worktree directory, no `refs/`, and no temporary branch remain.
- `effective_workspace_prepare_fs_snapshots` matches the spec's provider-preference table at `specs/FS-Snapshots/FS-Snapshots-Overview.md:123-131` and emits the prescribed diagnostic when CoW is requested but only Git is available.

If a harness primitive is missing for one of these, add it here first; downstream review/agent-launch tests should depend on it, not duplicate it.

## Long-Horizon Driver Tests (`tests/unified-e2e`)

`tests/unified-e2e/Unified-E2E-Test-Design.md` is the design doc for the full Manager + Implementation + Coordinator + Reviewer + Supervisor loop. Use this suite when the change you're making affects how those roles interact: milestone advancement, reviewer-to-supervisor merge, gate enforcement across roles, learned-context synthesis. For a single-role change, prefer the per-role harness (`acp-client-runs-scenario` for the reviewer/implementer, `agent-matrix-*` for stuck-command patterns) over the full loop — the unified suite is slower and harder to debug.

## IDE Integration Tests (`tests/ide-e2e-*`)

`tests/ide-e2e-harness/` is the shared TUI/IDE harness; `ide-e2e-vim`, `ide-e2e-emacs`, and the `vim9_fallback` scenarios live in their own crates. Tests here drive a real editor, point it at a session, and assert the side-panel UI, branch-switch behavior, feedback timing, and voice click-to-talk paths. When you change `ah session` REST output, the side-panel scenario tests are the higher-layer coverage for that change.

## Fleet Tests (`tests/e2e-tests/fleet-*`)

- `fleet-e2e/` — fleet connectivity and executor lifecycle.
- `fleet-vm-e2e/` — VM-based executors.
- `fleet-container-harness-local/` — container fleet on the local machine.
- `crates/ah-harness-vm/` and `crates/ah-harness-containers/` — the underlying harness primitives.

When you change executor provisioning or network isolation, the fleet suites are the higher-layer coverage. Sandbox enforcement specifically lives in `tests/sandbox-integration/` and `crates/ah-sandbox-windows-e2e-tests/`.

## Component → Test Location Quick Reference

| Component                    | Unit Tests                                                                              | Integration/E2E                                                                                                                                                                  |
| ---------------------------- | --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-core`                    | `crates/ah-core/src/`                                                                   | `tests/integration/`                                                                                                                                                             |
| `ah-tui`                     | `crates/ah-tui/src/`                                                                    | `crates/ah-tui/tests/` (golden)                                                                                                                                                  |
| `ah-cli`                     | `crates/ah-cli/src/`                                                                    | `tests/` (vt100 capture)                                                                                                                                                         |
| `ah-cli` (`ah review`)       | `ah-lib/tests/review-*.test.ts`, `crates/ah-cli/src/review/`                            | `tests/e2e-tests/review-conformance/`, `tests/e2e-tests/review-harness/` (fake-agent + matrix)                                                                                   |
| `ah-mux`                     | `crates/ah-mux/src/`                                                                    | `tests/e2e-tests/acp-client-runs-scenario/` (real panes)                                                                                                                         |
| `ah-agents` (claude/codex)   | `crates/ah-agents/src/<agent>.rs`                                                       | `tests/e2e-tests/acp-client-runs-scenario/matrix_*.rs`                                                                                                                           |
| `agentharborfs-core`         | `crates/agentharborfs-core/src/`                                                        | pjdfstest                                                                                                                                                                        |
| `ah-rest-server`             | `crates/ah-rest-server/src/`                                                            | `crates/ah-rest-server/tests/`                                                                                                                                                   |
| Snapshot providers           | `crates/ah-fs-snapshots-*/`                                                             | `tests/fs-snapshots-test-harness/`                                                                                                                                               |
| Working-copy resolver        | `crates/ah-cli/src/agent/workspace.rs` tests                                            | `tests/fs-snapshots-test-harness/`                                                                                                                                               |
| Session prompt / nudge       | `crates/ah-rest-server/tests/acp_prompt.rs`, `crates/ah-core/src/local_task_manager.rs` | `tests/e2e-tests/acp-client-runs-scenario/` (`nudge_*` group)                                                                                                                    |
| Recorder / `ah agent record` | `crates/ah-cli/src/agent_launchers.rs`                                                  | `tests/e2e-tests/acp-client-runs-scenario/recorder_*.rs`                                                                                                                         |
| WebUI stores                 | `webui/app/src/state/__tests__/`                                                        | -                                                                                                                                                                                |
| WebUI services               | `webui/app/src/services/*.test.ts`                                                      | -                                                                                                                                                                                |
| WebUI E2E                    | -                                                                                       | `webui/e2e-tests/tests/`                                                                                                                                                         |
| Agent integration            | -                                                                                       | `tests/e2e-tests/acp-client-runs-scenario/`                                                                                                                                      |
| Task executor                | -                                                                                       | `tests/e2e-tests/task-executor-integration/`                                                                                                                                     |
| Long-horizon driver          | `crates/loop-driver-poc/`                                                               | `tests/unified-e2e/`                                                                                                                                                             |
| IDE side panel               | per-plugin (vim/emacs)                                                                  | `tests/ide-e2e-harness/`, `tests/ide-e2e-{vim,emacs}/`                                                                                                                           |
| Fleet / executor lifecycle   | `crates/ah-fleet-*/`                                                                    | `tests/e2e-tests/fleet-*/`                                                                                                                                                       |
| Sandbox enforcement          | `crates/ah-sandbox-*/`                                                                  | `tests/sandbox-integration/`, `crates/ah-sandbox-windows-e2e-tests/`                                                                                                             |
| Chat / issue-tracker adapter | `crates/ah-bot-manager/src/adapters/<platform>/` (`<Platform>ApiClient` trait + Mock)   | `crates/ah-rest-server/tests/<platform>_*.rs` + `tests/e2e-tests/acp-client-runs-scenario/chat_matrix_*.rs` (cross-network parity) — see "Mocking Third-Party External Services" |

### Overview

This document tracks the implementation status of the CLI Cloud Automation functionality and serves as the single source of truth for the execution plan, milestones, automated success criteria, and integration points.

Goal: Deliver production-ready cloud agent execution support with Playwright-driven browser automation workers, real-time streaming, provider-specific adapters, and seamless integration with agent browser profiles for authenticated cloud platform access.

Approach: Build reusable Rust components for browser automation and provider adapters with custom streaming. Integrate with the existing agent browser profiles system for seamless authentication. Execute in phases with parallelizable tracks for different cloud providers.

Testing strategy update (deterministic Playwright runs): Before targeting live provider UIs, we will stand up a lightweight mock web site that mirrors the required DOM flows for Codex/Copilot/Cursor/Jules. Playwright will be launched against this mock site in CI to validate navigation, submission, streaming, and adapter decoding deterministically (no external network, no third-party drift). Once stable, the same flows will be exercised against real providers with feature flags. The mock site assets now live in `tests/tools/mock-cloud-agent-service` so they are versioned and available to CI runners by default.

**Current Status**: ✅ M1 complete. 🚧 M2 in progress — provider adapters/streaming bridge implemented, mock driver + mock site working in CI; real provider flows and Electron-bundled browser launch still pending.
**Last Updated**: December 6, 2025

### Component architecture (parallel tracks)

- `crates/agent-browser-profiles`: Core library for discovering, validating, and managing browser profiles per [Agent-Browser-Profiles.md](Agent Browsers/Agent-Browser-Profiles.md).
- `crates/cloud-automation-core`: Core browser automation engine and session handling.
- `crates/cloud-providers`: Provider-specific adapters with custom streaming for monitoring and control (OpenAI Codex, GitHub Copilot, Cursor Claude, Google Jules).
- `bins/cloud-worker`: Rust binary for browser automation workers with isolated execution.
- `apps/agent-harbor-desktop` (Electron): Desktop app that bundles the Node.js runtime and Chromium engine used as the browser automation host. Cloud workers delegate automation to this Electron host, which creates per-task hidden/visible windows bound to Agent Browser Profiles.

All crates target stable Rust with cross-platform browser automation support. Browser automation is driven by Rust (`cloud-worker`) but executed inside an Electron host that reuses the shipped Node.js and Chromium runtimes.
Compatibility note: ensure the bundled Electron/Node version stays within Playwright’s supported range (currently Node 20/22/24) and lock it in CI checks.

### Milestones and tasks (with automated success criteria)

M0. Agent browser profiles crate and project bootstrap (3–4d)

- Create `crates/agent-browser-profiles` crate implementing the [Agent-Browser-Profiles.md](Agent Browsers/Agent-Browser-Profiles.md) specification.
- Implement profile discovery, validation, and management APIs.
- Add cross-platform base directory resolution (Linux/macOS/Windows).
- Initialize Cargo workspace for remaining cloud automation crates.
- Set up CI: build + test on Linux/macOS/Windows.
- Success criteria (unit + integration tests):
  - Profile directory resolution works correctly across platforms.
  - Profile metadata parsing and validation (schema v1).
  - Profile discovery finds existing profiles by login expectations.
  - Profile name validation and default profile handling.
  - Environment variable overrides (`AGENT_BROWSER_PROFILES_DIR`, `AGENT_BROWSER_PROFILE`).
- Deliverable: Reusable `agent-browser-profiles` crate with comprehensive test coverage.

Acceptance checklist (M0)

- [x] `agent-browser-profiles` crate created and builds
- [x] Cross-platform directory resolution implemented
- [x] Profile metadata parsing and validation working
- [x] Profile discovery by login expectations functional
- [x] Environment variable overrides tested
- [x] Cargo workspace initialized for cloud automation

Implementation Details (M0)

- `agent-browser-profiles`: schema v1 validation, login expectation matching, env overrides, cross-platform base dir resolution, default profile handling, robust metadata parsing with forward-compatible unknown-field tolerance.
- `cloud-automation-core`: login selector (origin + optional username), profile discovery wrappers, named profile loading helpers; TempDir-based tests cover invalid origins and discovery wiring.
- `cloud-providers`: modular per-provider adapters (Codex, Copilot, Cursor, Jules) plus shared traits/types and registry for detection/streaming decoding.
- `cloud-worker`: thin binary delegating to a reusable library that bridges Playwright events to NDJSON streaming.

Key Source Files (M0)

- `crates/agent-browser-profiles/src/lib.rs`
- `crates/cloud-automation-core/src/lib.rs`
- `crates/cloud-providers/src/lib.rs` (and `codex.rs`, `copilot.rs`, `cursor.rs`, `jules.rs`, `types.rs`)
- `bins/cloud-worker/src/lib.rs` (binary at `bins/cloud-worker/src/main.rs`)

Verification (M0)

- [x] `pre-commit run --all-files` (includes `clippy`, `cargo fmt`, SPDX headers, linting)
- [x] Unit tests: `agent-browser-profiles` (env overrides, name validation, discovery, metadata validation)
- [x] Unit tests: `cloud-automation-core` (selector validation, profile discovery wiring)
- [x] Unit tests: `cloud-providers` (adapter detection/conflict handling)
- [ ] End-to-end browser automation & streaming (scheduled for M1/M2)

Outstanding Tasks (M0)

- Add CI matrix jobs (Linux/macOS/Windows) for new cloud automation crates once M1 browser automation code lands.

M0.E. Electron browser host & RPC integration (3–5d)

- Add an automation-host entrypoint to the Electron app (e.g., `apps/agent-harbor-desktop/src/automationHost.ts`) that runs without showing the main UI and listens for a small RPC protocol over stdio or a local TCP/Unix socket.
- RPC methods (initial): `startSession(provider, profilePath, options)`, `sendInput(sessionId, event)`, `closeSession(sessionId)`.
- Wire `cloud-worker` to spawn the Electron automation host instead of a standalone browser, passing the resolved `<profile>/browsers/chromium` path.
- In automation mode, set `app.setPath("userData", "<profile>/browsers/chromium")` before creating windows, then create hidden `BrowserWindow` instances per session with automation-friendly defaults.
- Success criteria (integration tests):
  - Launching a session from `cloud-worker` starts Electron in automation mode and navigates a hidden window to `https://chatgpt.com`.
  - Authentication persists via the profile directory across multiple sessions.
  - RPC round-trips are reliable with acceptable latency/backpressure.
  - Electron/Node version used for automation is validated against the Playwright support matrix.

Acceptance checklist (M0.E)

- [ ] Electron automation host entrypoint exists and runs headless UI
- [ ] RPC start/close/input round-trips validated
- [ ] userData is set to the selected profile’s `browsers/chromium`
- [ ] Hidden automation window reaches target URL under automation
- [ ] `cloud-worker` launches and controls Electron host end-to-end

M1. Core browser automation engine (4–6d)

- Implement browser automation core with Playwright support (single JS/TS driver program invoked by Rust over a configurable CLI/protocol).
- Add session management, authentication handling, and progress monitoring.
- Implement cross-platform launch of the Electron host with profile isolation.
- Success criteria (integration tests):
  - Can launch the Electron automation host with a specific profile and navigate to target cloud platforms.
  - Authentication state persists across sessions via Electron `userData` bound to `<profile>/browsers/chromium`.
  - Progress monitoring captures console output and completion signals.

Acceptance checklist (M1)

- [x] Playwright driver launches successfully across platforms
- [x] Profile-based authentication works for target cloud platforms
- [x] Session management and monitoring operational

Implementation Details (M1)

- `cloud-automation-core` exposes a Playwright backend with profile-bound launch helpers, auth-state persistence (`auth_state.json`), and progress streaming over channels.
- Playwright runner shells out to the external JS/TS driver program (configurable command/args), supports dry-run simulation, per-profile user-data directories, driver stdin payloads, and event streaming from stdout/stderr.
- Structured driver NDJSON is parsed into `DriverEvent` stream items while also preserving raw console lines.
- Auth state persisted after successful runs; prior state is loaded and emitted as session events for monitoring/telemetry.
- Event model includes started/navigation/console/driver/auth-persisted/completed signals for integration with workers and provider adapters.

M1.5. Mock provider web site for deterministic Playwright tests (3–4d)

- Build a minimal web server + pages that emulate Codex/Copilot/Cursor/Jules flows (forms, buttons, streaming endpoints).
- Wire Playwright driver to target the mock host via config/flag. **Use the Node.js runtime and Playwright/browser binaries shipped with the Electron app**, not system Node; keep npm/pnpm/yarn installs aligned with the electron-app package set.
- Add integration tests that drive the mock site headless in CI to validate adapters and streaming without external dependencies.
- Acceptance: CI job `cloud-automation-mock` green; adapters extract results and stream tokens from the mock site for all providers.
- Execution note: run mock-site Playwright tests from the Electron app yarn root (`cd electron-app && just test-cloud-automation-playwright-mock`) so module resolution picks up the Electron-shipped Playwright and browsers.

Verification (M1.5)

- [x] Playwright mock cloud-agent-service smoke: Electron-launched via Playwright `_electron`, drives Codex/Copilot/Cursor/Jules mock pages, asserts incremental stream tokens and echoed results.
- [x] Rust integration: bundled Playwright (Electron) driver hits the mock provider site and streams driver events end-to-end into Rust (`driver_launches_bundled_playwright_against_mock_site`).
- [x] JS automation shell test: `just test-cloud-automation-playwright-mock` compiles the mock Playwright harness against the packaged Electron app and drives the mock provider site through the automation iframe inside the hidden shell.

M2. Provider-specific adapters with streaming (6–8d)

- Implement adapters for each cloud provider: OpenAI Codex (ChatGPT), GitHub Copilot, Cursor Claude, Google Jules.
- Add provider-specific navigation, task submission, result extraction, and custom streaming for real-time monitoring.
- Implement provider detection and automatic adapter selection.
- Integrate with CLI monitoring commands (`ah agent follow-cloud-task`).
- Success criteria (integration tests):
  - Each provider adapter can submit tasks, extract results, and stream progress.
  - Provider auto-detection works reliably.
  - Real-time streaming connections establish between local CLI and cloud workers.
  - Error handling for authentication failures, rate limits, and streaming issues.

Implementation Details (M2 — progress)

- Driver NDJSON parsing and stdin payload plumbing are in place, allowing provider adapters to send tasks to the JS/TS driver and receive structured events without changing the Rust event surface.
- Provider adapters added (Codex, Copilot, Cursor/Claude, Google Jules) with default registry, host detection, provider payload builders, and driver-event decoding into typed streaming events.
- Playwright driver now launches the packaged Electron app via `_electron` and drives provider pages inside a dedicated automation shell window that embeds the target page in an automation iframe (and optional webview for user display). The shell stays hidden by default and can be surfaced (via IPC) when user interaction is required (e.g., login). No standalone Chromium/Nix fallback remains.
- `cloud-worker` is now a thin binary; main logic lives in the library and bridges automation events to NDJSON for CLI/TUI streaming; supports mock mode for CI.

Outstanding Tasks (M2)

- [ ] Implement provider-specific navigation/task flows in the JS/TS driver and surface structured results (current driver uses deterministic mock flow and mock site).
- [ ] Validate/confirm host detection domains for all providers (Codex/ChatGPT, Copilot, Cursor/Claude, Google Jules) against production endpoints.
- [ ] Harden real-time streaming bridge with end-to-end CLI/TUI monitoring against real providers.
- [ ] Add integration tests that run the Playwright driver against the mock provider site per provider and assert result extraction/streaming.
- [ ] Add CI entry to exercise the driver + adapters in headless mode across Linux/macOS/Windows (mock site plus real-provider smoke when available).
- [x] Switch Playwright launch to use Electron-bundled browser binaries (not nix-installed headless shell) per [Driving-Electron-with-Playwright.md](../Research/Electron-Packaging/Driving-Electron-with-Playwright.md); Electron is now the only supported runtime (no Nix/system fallbacks).

Acceptance checklist (M2)

- [ ] OpenAI Codex adapter functional on ChatGPT platform
- [ ] GitHub Copilot adapter working
- [ ] Cursor Claude adapter operational
- [ ] Google Jules adapter implemented
- [ ] Real-time streaming working for all providers

M3. CLI integration and monitoring (4–6d)

- Integrate cloud automation into main CLI (`ah agent run --cloud-*`).
- Implement `ah agent follow-cloud-task` for browser stream monitoring.
- Add TUI integration for cloud agent progress alongside local activities.
- Success criteria (CLI tests):
  - Cloud agent commands work end-to-end from task submission to completion.
  - Monitoring commands display real-time progress.
  - Error states and completion properly communicated to user.

Acceptance checklist (M3)

- [ ] Cloud agent CLI commands fully integrated
- [ ] Browser stream monitoring working
- [ ] TUI integration functional

M4. Advanced features and hardening (3–5d)

- Add advanced browser automation features: retry logic, anti-detection measures (including Electron-specific fingerprints such as UA/UA-CH headers, window sizing, and feature flags).
- Implement comprehensive error handling and recovery.
- Add performance optimizations and resource management.
- Success criteria (system tests):
  - Robust error recovery for network issues and authentication failures.
  - Performance meets latency targets for cloud agent execution.
  - Resource usage bounded and configurable.

Acceptance checklist (M4)

- [ ] Error recovery and retry logic robust
- [ ] Performance optimizations implemented
- [ ] Resource management and limits working

### Overall success criteria

- All supported cloud agent types (cloud-codex, cloud-copilot, cloud-cursor, cloud-jules) work end-to-end.
- Browser automation reliably handles authentication and task execution.
- Real-time streaming provides monitoring and control of cloud agent execution.
- Integration with agent browser profiles seamless and transparent to users.
- CLI commands provide consistent experience between local and cloud agents.

### Test strategy & tooling

- Unit tests for `agent-browser-profiles` crate: directory resolution, metadata validation, profile discovery.
- Unit tests for individual provider adapters and core components.
- Integration tests for full browser automation workflows with mock cloud platforms.
- System tests for end-to-end CLI workflows with real cloud platforms (where feasible).
- Browser automation testing using Playwright with isolated test profiles.
- Cross-platform CI matrix: GitHub Actions with Windows/macOS/Ubuntu runners.
- Agent browser profile integration tests with mock authentication states.

### Deliverables

- Cloud automation Rust crates: agent-browser-profiles, cloud-automation-core, cloud-providers.
- cloud-worker binary for browser automation execution.
- Updated AH CLI with cloud agent support and monitoring commands.
- Comprehensive integration with agent browser profiles system.
- Documentation and examples for cloud agent usage.

### Risks & mitigations

- Cloud platform API changes: Provider-specific adapters isolated for easy updates; comprehensive monitoring for breakage detection.
- Browser automation detection: Anti-detection measures, fallback to manual authentication flows.
- Authentication complexity: Agent browser profiles provide consistent authentication state management.
- Runtime compatibility: Track Electron/Node versions to remain within Playwright’s supported matrix; gate upgrades with CI checks.
- Network reliability: Robust retry logic and streaming recovery mechanisms.

### Parallelization notes

- M0 (`agent-browser-profiles` crate) can proceed independently as foundation.
- M0.E (Electron host + RPC) can start after M0 and before core automation work.
- M1 (core automation) can start after M0 for basic profile integration.
- M2 (provider adapters with streaming) can proceed in parallel with M1 once core is stable.
- M3 (CLI integration) requires M1–M2 to be stable.
- M4 (hardening) proceeds after all core functionality is working.

### Status tracking

- M0: complete
- M0.E: pending
- M1: pending
- M2: pending
- M3: pending
- M4: pending

### References

- See [CLI.md](CLI.md) for cloud agent command specifications.
- See [Agent-Browser-Profiles.md](Agent Browsers/Agent-Browser-Profiles.md) for profile integration requirements.
- Reference implementations in `reference_projects/` for browser automation patterns.
- Electron GUI dev notes: Electron uses a localized Yarn root (`electron-app/.yarnrc.yml` with `nodeLinker: node-modules`) so Playwright/Electron runs resolve deps without PnP. Native addon work is currently removed/paused; browser automation should target the minimal Electron shell until shared WebUI asset packaging is implemented (see Agent-Harbor-GUI.status.md milestone M7).

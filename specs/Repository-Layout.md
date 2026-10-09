## Repository Layout

This document is a **comprehensive inventory** of the agent-harbor monorepo as of SC34. It lists every directory at the top level, every crate in the Rust workspace, and the major non-Rust sub-projects (TypeScript packages, packaging trees, test harnesses, the commercial `platform/` submodule). It is intentionally long: the goal is for someone touching the repo for the first time to be able to locate any subsystem from this single file.

Cross-references: see [CLI.md](CLI.md) for the user-facing command surface, [Sandbox-Profiles.md](Sandbox-Profiles.md) for isolation profiles, [Cloud-VM-Bootstrap-Wire.plan.org](../milestones/Cloud-VM-Bootstrap-Wire.plan.org) for the bootstrap pipeline that SC13/BI1 — BI4 implement, [Multi-OS-Testing.md](Multi-OS-Testing.md) for the fleet stack, and `specs/Editor-Support/` for the IDE plugin layer.

### Principles

- Libraries first; binaries are thin entry points.
- Clear prefixes per domain: `ah-*` (application crates), `agentharborfs-*` (filesystem), `sandbox-*` (cross-platform sandbox primitives), `ah-sandbox-*` (per-OS sandbox providers), `ah-ampa-*` (Agent Messaging & Presence Adapters), `ah-cloud-*` (cloud-VM adapters), `ah-vault-*` (E2E credential vault), `ah-vm-*` (VM lifecycle / recipes / provisioning), `ah-fleet*` / `ah-followerd` / `ah-access-pointd` (Multi-OS testing fleet), `ah-scheduled-tasks-*` (scheduler), `ah-delegated-agent-*` (Delegated Agent Layer), `ah-command-trace-*` (R9 shim), `ah-mux*` (terminal multiplexer adapters), `ah-rest-*` (REST contract/client/server).
- Cross-platform adapters are minimal shims to a shared Rust core.
- Specs in `specs/` are authoritative; runtime JSON schemas are vendored under `schemas/` for code to consume.
- Temporary coexistence: legacy Ruby kept intact under `legacy/ruby/` during transition.

### Top-level layout

```text
agent-harbor/
├─ Cargo.toml                    # [workspace] enumerating every crate under crates/, tests/, bins/
├─ Cargo.lock
├─ rust-toolchain.toml           # pinned toolchain
├─ .cargo/config.toml            # linker/rpath, per-target cfgs
├─ Justfile                      # primary task runner
├─ flake.nix / flake.lock        # Nix dev shells, packages, NixOS modules
├─ .ah/                          # Per-repo Agent Harbor recipes consumed by `ah vm recipe` / `ah devcontainer`
│  ├─ vm-recipe.toml             # Project VM Recipe (Layer-3) — see ah-vm-recipe
│  ├─ devcontainer-recipe.toml   # NixOS devcontainer recipe
│  └─ devcontainer-recipe-ubuntu.toml
├─ .devcontainer/                # Devcontainer definition for opening this repo in VS Code / GitHub Codespaces
│  ├─ devcontainer.json
│  ├─ Dockerfile
│  ├─ ah-healthcheck             # Healthcheck assets bundled into the image
│  └─ scripts/                   # devshell-warmup, cargo cache sync, Nix substituter setup
├─ .github/workflows/            # CI: build, test, lint, package, fleet harness, agent-matrix
├─ .vscode/  .vim/  .obsidian/   # Editor-specific config (checked in)
├─ specs/                        # Source-of-truth specs (Public/, Internal/, Research/)
│  ├─ Public/                    # User-facing specs (this file lives here)
│  ├─ Internal/                  # Private architecture + plan.org files
│  └─ Research/                  # Investigative notes (e.g. Electron packaging)
├─ docs/                         # Developer docs (how-to, runbooks, M*-SEC review reports)
├─ ah-lib/                       # Standard-library assets shipped with AH (loaded by ah-lib-loader)
│  ├─ agents/                    # Built-in agent prompts (Manager-Agent, Implementation-Agent)
│  ├─ review-agents/             # Built-in review-agent profiles
│  ├─ skills/                    # Reusable agent skills (Desktop-Automation, Onboard-Project-VM, …)
│  ├─ workflows/                 # `/cmd` workflow definitions
│  ├─ guides/                    # AI-Development-Guide and related authoring guides
│  └─ specs/                     # Feature-Catalog.md / Milestones-Files.md authoring specs
├─ schemas/                      # JSON schemas mirrored from specs for runtime use (e.g. agentharborfs control)
├─ platform/                     # GIT SUBMODULE — commercial layer (private repo)
│  └─ crates/
│     ├─ ah-auth/                # OAuth / password / email-verification for the hosted platform
│     ├─ ah-billing/             # Stripe integration
│     └─ ah-platform-api/        # Hosted-platform REST endpoints
├─ crates/                       # All open-source Rust crates (see "Crate inventory" below)
├─ bins/                         # Binary-only crates with their own packaging assets
│  └─ cloud-worker/              # `cloud-worker` — browser-automation worker for cloud agents
├─ bin/                          # Hand-written shell entrypoints / launcher shims
│  ├─ agent-task                 # ah agent-task launcher
│  ├─ ah-fs-snapshots-daemon     # Wrapper exec'ing the Rust ah-fs-snapshots-daemon
│  ├─ download-internet-resources
│  ├─ get-task, install-extensions, install-extras, mock-agent, start-work
├─ dev-bin/                      # Per-developer convenience binaries (cargo, local wrappers, …)
├─ src/                          # Top-level main.rs stub (kept minimal; real binaries live in crates/)
├─ public-repo/                  # Mirror staging directory used by repo-publication tooling
│  ├─ api/openapi.json           # Generated OpenAPI spec exposed publicly
│  ├─ CONTRIBUTING.md, LICENSE, README.md
├─ webui/                        # WebUI and related JS/TS projects (yarn workspaces)
│  ├─ app/                       # Main SolidStart WebUI
│  ├─ mock-server/               # Legacy TS mock REST API (deprecated in favor of Rust mock_server)
│  ├─ e2e-tests/                 # Playwright E2E suite
│  └─ shared/                    # @agent-harbor/webui-shared — ViewModels, services, SolidJS components
├─ ide-plugins/                  # Editor / IDE extensions surfacing AH inside the user's editor
│  ├─ shared/codegen/            # TS schema → Elisp cl-defstruct / Lua tables generator
│  ├─ shared/viewmodel-sidecar/  # Node/Bun JSON-RPC sidecar hosting editor-specific TS ViewModels
│  ├─ vscode/                    # VS Code / Cursor / Windsurf / VSCodium extension (TypeScript)
│  ├─ emacs/                     # GNU Emacs 29+ package (agent-harbor.el + cl-defstructs)
│  └─ vim/                       # Neovim 0.10+ plugin (Lua) + Vim 9 shim
├─ electron-app/                 # Cross-platform Electron GUI (see dedicated section below)
├─ apps/                         # Platform-specific app bundles + marketing/docs sites
│  ├─ agent-harbor.com/          # Marketing site (Next.js + Storybook)
│  ├─ docs.agent-harbor.com/     # Docs site (Next.js)
│  └─ macos/AgentHarbor/         # Native macOS host app (Xcode project) for FSKit system extension
├─ adapters/
│  └─ macos/
│     ├─ xcode/AgentHarborFSKitExtension/      # FSKit extension Swift source (consumes agentharborfs-fskit-unified)
│     └─ system-extension-activator/     # Tiny Obj-C helper that triggers system-extension activation
├─ js-libs/                      # Published TypeScript libraries
│  ├─ rest-client/               # `@agent-harbor/rest-client` — TS client for the REST API
│  ├─ sdk/                       # `@agent-harbor/sdk` — high-level TS SDK
│  ├─ sse-client/                # `@agent-harbor/sse-client` — SSE event consumer
│  └─ milestones-file/               # `@agent-harbor/milestones-file` — milestone Org parser/writer
├─ packages/                     # Yarn-workspace TS harnesses (legacy / experimental)
│  ├─ coding-agent-harness/      # Old TS coding-agent harness (being superseded by Rust)
│  ├─ delegating-agent-harness/  # Delegating-agent shim
│  ├─ loop-driver/               # TS loop driver PoC sibling of loop-driver-poc
│  └─ workspace-manager-harness/
├─ python-libs/
│  └─ agent-harbor-sdk/          # Python SDK published to PyPI
├─ packaging/                    # Build/packaging assets (see dedicated section below)
│  ├─ appimage/                  # AppImage definitions
│  ├─ devcontainers/             # Reusable devcontainer base images (SC28)
│  │  ├─ nixos-base/             # NixOS-based devcontainer base
│  │  ├─ ubuntu-base/            # Ubuntu-based devcontainer base
│  │  ├─ nix-on-ubuntu-base/     # Ubuntu + Nix hybrid
│  │  └─ agents-base/            # Agents devcontainer layered on top, with vm-recipe.toml + hooks/
│  ├─ sc27-base-images/          # SC27 cloud-VM base images (Tart vmpackage + OCI)
│  │  ├─ nixos/                  # NixOS image build
│  │  └─ ubuntu/                 # Ubuntu image build (Dockerfile, systemd units, Makefile)
│  ├─ docker/                    # Production Docker assets
│  ├─ homebrew/                  # Homebrew formula + cask
│  ├─ linux/postinstall.sh
│  ├─ macos/                     # launchd plists (bootstrap + server)
│  ├─ nfpm/                      # nfpm package definitions (.deb, .rpm)
│  ├─ portable/ah-launcher       # Portable launcher
│  ├─ melpa/                     # MELPA recipe for the Emacs package
│  ├─ dmg/                       # macOS DMG layout
│  └─ systemd/                   # Production systemd units
├─ deploy/                       # Deployment manifests (docker-compose, helm, k8s, postgres)
├─ infra/                        # Infrastructure-as-code assets
│  ├─ devcontainer/reference/    # Devcontainer reference configs
│  ├─ packer/                    # Packer templates (alpine-zfs, ubuntu-zfs)
│  ├─ slack/                     # Slack-app manifest
│  └─ vm/cloud-config/           # cloud-init templates
├─ install/                      # Install scripts (install.sh, install-native.sh, install-nix.sh, lib/)
├─ nix/                          # Nix packaging definitions
│  ├─ ah-linux-nixos-base.nix    # Base NixOS module
│  ├─ darwin-module.nix
│  ├─ devshell.nix, packages.nix, package-sets/
│  ├─ home-manager-module.nix
│  ├─ nixos-modules/             # Reusable NixOS modules (vm-recipes, test isolation, …)
│  ├─ sc27-base-images.nix       # SC27 base-image flake outputs
│  ├─ sc28-devcontainer-images.nix # SC28 devcontainer flake outputs
│  ├─ ai-coding-agents-musl.nix  # Musl-static agent CLI bundle
│  └─ patches/, lib/
├─ scripts/                      # Repo-internal scripts
│  ├─ dev-vm/                    # Dev VM pipeline (Tart image builder, multi-stage bootstrap)
│  │  ├─ build-tart-image.sh
│  │  ├─ install-ah-enrollment-daemon.plist
│  │  ├─ prepare.sh
│  │  ├─ stage1-toolchain.sh, stage2-project.sh, stage3-starting-point.sh
│  │  ├─ m7-dogfood.sh
│  │  └─ stages/                 # In-VM bootstrap scripts (agent-harbor-bootstrap.sh, devcontainer variants, …)
│  ├─ cross-compile/             # aarch64-linux.sh and friends (retained for non-Nix builds)
│  ├─ cloud-agents/              # Helper scripts for cloud-agent provider setup
│  ├─ windows-devenv/            # Bootstrap for Windows dev VM (node-tools, python-tools)
│  ├─ vm-setup/                  # Generic VM provisioning helpers
│  └─ extractors/, lib/, dev/, local-docs/
├─ tests/                        # Cross-crate integration + acceptance tests (see dedicated section)
├─ examples/                     # Small runnable examples (enrollment/, exec-identity/, fleet-*.toml)
├─ fixtures/, test-fixtures/, test-runs/, tmp/, logs/   # Test data & ephemeral state (gitignored where applicable)
├─ images/, assets/, resources/, configs/, config/      # Static assets
├─ third_party/winfsp-sys/       # Vendored WinFsp sys bindings
├─ spack/                        # Spack package definitions (experimental reprobuild integration)
├─ PoC/                          # Proofs-of-concept (agent-limits, dydl-insert-libraries)
├─ legacy/ruby/                  # Original Ruby implementation (frozen during the Rust migration)
├─ codex-setup, copilot-setup, jules-setup, goose-setup # Cloud-agent provider helper scripts
└─ README.md, AGENTS.md, AH-GLOSSARY.md   # AGENTS.md is the agent instructions file; no CLAUDE.md (it would shadow AGENTS.md)
```

A handful of additional top-level directories (`.agentharborfs-runtime/`, `.agents/`, `.direnv/`, `.claude/`, `.opencode/`, `.playwright-mcp/`, `.tmp/`, `.vale/`, `.yarn/`, `nix-out/`, `nix-shell-tests/`, `repomix/`, `setup-tests/`, `notes/`, `manual-tests/`, `local-docs/`, `bench/`, `agent-requests/`, `agent-harbor-public/`) hold caches, transient state, vendored runtime caches, and curated agent inputs/outputs. They are intentionally omitted from the tree above to keep it readable.

### Crate inventory (every workspace crate)

The workspace contains **194 crates** under `crates/` (its members there, as `cargo metadata --no-deps` lists them; four crate directories that are not members are not counted: three commented out of `[workspace] members`, such as `crates/ah-tui-test`, and `crates/ah-acp-mock-client`, which is not listed), plus the dedicated `bins/cloud-worker` binary, the commercial submodule's three `platform/crates/*` crates, and the test-only crates under `tests/*` (see the "Test harnesses" section). Each entry below has a one-line description sourced from the crate's `Cargo.toml` description field or its `//!` lib.rs header.

#### 1. CLI & front-end (`ah` binary surface)

- `ah-cli` — **Bin** `ah`: the main Clap-driven CLI. Subcommand surface spans `acp`, `agent`, `ask`, `branch`, `browser-profiles`, `cloud-coding`, `code`, `completions`, `config`, `credentials`, `editor` (+ `editor-mux`), `enroll`, `executor`, `feedback`, `gc`, `health`, `implement`, `lint`, `login`/`logout`, `manager`, `messages`, `milestone`, `onboard`, `open`, `parallel-query`, `plan`, `predictive-echo`, `provider-discovery`, `record-snapshot`, `repo`, `research`, `rest-branch`, `rest`, `review`, `sandbox`, `scheduled-task`, `search`, `server` (start, stop, status, activate-installed-version, cleanup-installed-version, footprint, autostart, remote-tasks, install, perm-setup, in-vm services, pull-RPC dispatcher, enrollment IPC/pool, service-activator, bootstrap-from-carrier, drop-privs-exec, run-as-user), `session`, `show-execution`, `snapshot`, `spec`, `starting-points`, `system`, `task`, `transport`, `tui`, `use`, `version`, `vm` (recipe), `voice`, `webui`, `workspace`. Includes `ah enroll` (control-protocol, daemon-config, paths).
- `ah-tui` — Ratatui-based terminal UI: dashboard loop, ACP client, agent-session loop, scheduled-tasks view, session-viewer dependencies, golden-test harness, replay/record helpers.
- `ah-tui-multiplexer` — AH-specific multiplexer abstractions on top of `ah-mux-core` (standard layouts, task management).
- `ah-tui-test` — **Bin** test driver for TUI scenarios.
- `tui-testing` — TUI testing framework with ZeroMQ IPC for screenshot capture.
- `ah-client-api` — Client API trait shared between the TUI and `ah-rest-client`.
- `ah-tier1` — **Bin** Tier-1 native launcher daemon (Slint UI) — M12 launcher window/hotkey/tray plumbing.
- `ah-macos-launcher` — **Lib + Bin** macOS sandbox launcher.

#### 2. Core domain, configuration, and shared types

- `ah-core` — Task/session lifecycle orchestration; also hosts the Agent Memory module.
- `ah-domain-types` — Cross-cutting domain types (agents, tasks, sessions, MCP, multi-OS, scheduled tasks, delegated agents, desktop sessions/protocol/cadence/artifacts/requests, remote view, repository, workspace, starting-point, speech-events, executor features, experimental features, browser-profile, FS snapshots, session spec, CLI flags).
- `ah-domain-types/src/bin/*` — Test-only utilities bundled with the crate.
- `config-core` — Generic configuration engine (schema validation, merging, provenance tracking).
- `ah-config-types` — Distributed, strongly-typed configuration structs for each AH module.
- `ah-logging` — Centralized logging utilities (format selection + platform paths).
- `ah-ipc` — Cross-platform IPC transport primitives.
- `ah-server` — Unified server daemon runtime and lifecycle helpers (accept-vs-idle `tokio::select!` loop, setsid spawn, socket cleanup, PID management, REST/SSE/ACP server) shared across `ah server` and daemonized subcommands.
- `ah-activation-store` — Filesystem-backed activation store for daemon hot upgrades (side-by-side `versions/` with `current` pointer + live runtime references).
- `ah-local-db` — SQLite persistent storage for tasks, sessions, recordings, and other local state.
- `ah-repo` — VCS repository abstraction (Git/Hg/Bzr/Fossil).
- `ah-repo-providers` — Repository discovery mechanisms (local filesystem + provider plug-ins).
- `ah-workflows` — Workflow expansion engine for `/cmd` directives and `@agents-setup` environment directives.
- `ah-workspace-delta` — Cross-environment workspace delta computation + ancestor-commit search.
- `ah-starting-point` — Layer-2 starting-point management on top of the `FsSnapshotProvider` trait.
- `ah-snapshot-service` — Shared snapshot orchestration (provider selection + recorder IPC) reused by CLI/REST/ACP.
- `ah-lib-loader` — Loader for the `ah-lib/` standard library (review agents, skills, agent prompts, workflows).

#### 3. REST server, REST client, and ACP gateway

- `ah-rest-api-contract` — Schema types + input validation shared between the production server and mock clients.
- `ah-rest-server` — **Bin + lib** Axum-based REST server. Modules include `acp` (gateway/translator/transport/notify/recorder), `acp_bridge`, `acp_client`, `agentharborfs_snapshots`, `auth`, `auto_snapshot`, `bot_supervisor`, `channel_inbound`, `chat_rbac`, `conversation_export`, `editor_retarget`, `enrollment` (iid/pickup/svid/tokens), `executor` (incl. `executor_presence`, `executor_routing`), `fleet_assignment`, multiple inbound bridges (`email_inbound`, `github_inbound`, `gitlab_inbound`, `irc_inbound`, `linear_inbound`, `matrix_inbound`, `slack_inbound`, `whatsapp_inbound`, `zulip_inbound`), `group_attention`, `milestone_parser`, `mock_control` (+ store), `mock_dependencies`, `notification_routes`, `quic_recording_ingest`, `sandbox_defaults`, `scheduled_task_system_handlers`, `sdk_auth`, `security_audit`, `service_activator`, `task_socket`, `tray_metrics`, `vm_session_launcher`, `webui_assets`. Handlers cover agentharborfs, branches, capabilities, chat (install-placement, onboarding, projects, rbac, rooms, test, tools, webhook), context-files, delegated agents (drafts, inbound, quotas, sessions), delta, drafts, editor-support, executors (+ enrollment + features), feedback, file-content, OAuth handlers for all chat platforms, health, hosted-platform, manager-agent + manager-channels + manager-thinking, messages, metrics, milestones, onboard, openapi, platform, projects, recording, repositories, running-agent, scheduled-tasks, sdk, semantic-search, sessions, snapshots, starting-points, tasks, telegram-branded, user, vm-sessions, voice, workspaces. Middleware covers rate-limit + tenant validation.
- `ah-rest-client` — REST client for remote mode (used by CLI/TUI/IDE plugins).
- `ah-rest-client-mock` — Mock REST client backed by scenarios.
- `ah-rest-mock-client` — Mock REST client implementing the TaskManager trait for testing (separate from the scenario-backed variant).
- `ah-acp-bridge` — Shared ACP↔AH translation helpers (parsing, status-classifier, translation) reused by the REST gateway, CLI access-point bridge, and TUI clients.
- `ah-acp-mock-client` — Mock ACP client for testing ACP agents.
- `ah-admin-api` — Multi-tenant admin dashboard backend: tenant management, quotas, API keys, usage stats, audit-log querying.

#### 4. Agent execution (RunningAgent + per-agent impls)

- `ah-running-agent` — Unified `RunningAgent` trait abstracting ACP, PTY, and remote agent execution (SC32). Surfaces `RemoteRunningAgent`; mock variant available.
- `ah-agents` — AI coding-agent abstraction layer (Claude Code, Codex CLI, Gemini CLI, …); hosts `AcpRunningAgent` and `PtyRunningAgent`.
- `ah-agent-claude` — Lightweight facade for the Claude Code agent.
- `ah-agent-codex` — Lightweight facade for the Codex CLI agent.
- `mock-agent` — Scenario-driven ACP mock agent (library + binary).

#### 5. Recording stack (`ah agent record`, PassthroughRecorder, AHR, MITM)

- `ah-recorder` — **Bin + lib** `ah agent record` implementation. Modules: `format` (.ahr file format with Brotli + record serialization), `viewer` (Ratatui viewer from vt100 model), `ipc` (instruction-injection server with SSZ), `pty`, `passthrough_recorder`, `event_fusion`, `ahr_events`, `snapshots` (+ `snapshot_association`, `snapshot_payload`), `terminal_state`, `replay`, `reader`, `writer`, `non_interactive`.
- `ah-passthrough-protocol` — Transport-agnostic session-socket protocol for the passthrough recorder's follower channel.
- `ah-command-trace-shim` — Cross-platform DYLD/LD_PRELOAD interpose shim (R9) for command capture; submodules `hook_safe_io`, `net_redirect`, `passthrough`, per-platform implementations.
- `ah-command-trace-proto` — SSZ protocol types for shim↔recorder communication.
- `ah-command-trace-server` — Tokio-based server for the command trace protocol.
- `ah-command-trace-client` — High-level client for the command trace server.
- `ah-command-trace-e2e-tests` — End-to-end tests for shim injection (kept separate to prevent `cargo test` contamination).
- `llm-api-proxy` — LLM API proxy library used by the WebUI (API translation, routing, metrics, scenario playback, anti-halting, browser backend).
- `libah-expected-events-notifier` — C-compatible shared library for sending expected-event notifications to the `llm-api-proxy` socket.

#### 6. AgentHarborFS (filesystem core, transports, hosts, FFI)

- `agentharborfs-core` — Cross-platform VFS core (CoW, snapshots/branches, locks, xattrs/ADS).
- `agentharborfs-cas` — Content-addressed storage + stable sharing identifiers.
- `agentharborfs-proto` — Control-plane types + validators.
- `agentharborfs-client` — High-level daemon client (handshake/config + control RPCs).
- `agentharborfs` — High-level user-facing client with transport abstraction (interpose / FUSE / FSKit / WinFsp).
- `agentharborfs-daemon` — **Bin** production filesystem daemon (socket-based backend server, watch service, profiler, macOS-specific support, named-pipe transport, handshake).
- `agentharborfs-control-cli` — Lightweight CLI helper for talking to the AgentHarborFS FUSE control file.
- `agentharborfs-ffi` — C ABI for FSKit / Swift bridging.
- `agentharborfs-fuse` — **Bin** FUSE host (mounts agent workspaces).
- `agentharborfs-fuse-host` — Lib implementing the FUSE filesystem (consumed by the bin above).
- `agentharborfs-fuse-stress` — FUSE stress workload harness.
- `agentharborfs-winfsp-host` — **Bin** WinFsp host on Windows.
- `agentharborfs-fskit-sys` — Raw C ABI bindings for the FSKit adapter (macOS).
- `agentharborfs-fskit-bridge` — Swift↔Rust bridge for the FSKit extension.
- `agentharborfs-fskit-host` — **Bin** FSKit filesystem host.
- `agentharborfs-fskit-unified` — Single static library combining all FSKit-related crates (avoids duplicate-symbol issues when linking with Swift Package Manager).
- `agentharborfs-backstore-macos` — macOS backstore (APFS snapshots + reflink via external `clonefile` binding).
- `agentharborfs-interpose-shim` — DYLD/LD_PRELOAD interpose shim for syscall capture.
- `agentharborfs-interpose-shim32-detect` — 32-bit address-detection helper for cross-bitness DLL injection (Windows WOW64 fast-path workaround).
- `agentharborfs-test-helper` — Filesystem-agnostic test commands for AgentHarborFS e2e testing.
- `agentharborfs-e2e-tests` — End-to-end tests for AgentHarborFS across interpose/FUSE/FSKit/WinFsp transports.
- `agentharborfs-concurrency-stress-tests` — Concurrency + stress test suite for the daemon.
- `agentharborfs-bench` — **Bin** benchmarks for the AgentHarborFS device allocator (vs NILFS2-derived B-tree).
- `agentharborfs-microbench` — **Bin** microbenchmarks for AgentHarborFS hot paths.

#### 7. Filesystem snapshots (provider abstractions + privileged daemon)

- `ah-fs-snapshots-traits` — Common traits and types for snapshot providers.
- `ah-fs-snapshots` — Provider abstractions (ZFS, Btrfs, AgentHarborFS, FSKit, git) used by `ah-snapshot-service`.
- `ah-fs-snapshots-daemon` — Privileged daemon handling snapshot operations with proper privilege escalation; sub-modules for FUSE/interpose installation, server, operations, types.

#### 8. Sandbox (cross-platform primitives + per-OS providers)

Generic primitives (Linux-centric):

- `sandbox-core` — The native Linux sandbox engine: namespaces, lifecycle, process supervision, the fork-safe launcher (re-executed setup helper), hosts-only name resolution, and the `SessionSandbox` API delegated agent sessions run on.
- `sandbox-fs` — Mount planning, RO sealing, overlays.
- `sandbox-seccomp` — Seccomp filtering + dynamic read allow-listing (seccomp notify), and the standalone deny-risky program (`deny_risky_filter`) installed in supervisor-less sandboxes.
- `sandbox-cgroups` — cgroup v2 limits + metrics.
- `sandbox-net` — Loopback / slirp / veth; nftables glue.
- `sandbox-devices` — Device management and access control.
- `sandbox-proto` — Helper↔supervisor IPC types (incl. policy + service infrastructure).
- `sandbox-landlock` — Landlock rulesets over the raw Linux syscalls, with the ABI negotiated from the running kernel.
- `sandbox-third-party-profile` — Linux realization of the `third_party_native_minimal_v1` confinement profile (user + network namespaces, seccomp, Landlock), with its **Bin** conformance probe `third-party-profile-conformance-probe`.
- `sbx-helper` — **Bin** standalone sandbox launcher; composes the `sandbox-*` crates through sandbox-core.

Per-OS sandbox providers (Linux has no separate `ah-sandbox-*` provider crate; `sandbox-core` is its engine):

- `ah-sandbox` — Top-level abstraction across all sandbox technologies.
- `ah-sandbox-macos` — macOS Seatbelt (SBPL) builder + libsandbox FFI.
- `ah-sandbox-windows` — Windows sandbox provider (Job Objects, drive substitution, Detours DLL injection).
- `ah-sandbox-interpose-shim` — Windows sandbox interpose DLL (cdylib injected via `DetourCreateProcessWithDllsW`).
- `ah-sandbox-supervisor-proto` — Shared IPC protocol types for the Windows supervisor and interpose shim.
- `ah-sandbox-windows-e2e-tests` — **Bin** end-to-end smoke tests for the Windows sandbox.
- `stackable-hooks` — Process-level interposition helpers with stackable hook dispatch (used by AgentHarborFS and the sandbox).

#### 9. Anti-halting (loop detection, output guard, stall detector, process containment)

- `ah-loop-detector` — Detects repetitive action patterns and suggests interventions.
- `ah-stall-detector` — Supervisor-level watchdog detecting agent "thinking" stalls.
- `ah-output-guard` — Context-overflow prevention (head/tail capture, redirect excess to files).
- `ah-hang-diag` — Blocked-on-what detection + classification.
- `ah-hang-diag-fixtures` — **Bin** test fixtures for hang-diagnosis calibration.
- `ah-background-proc` — Interactive background process management (password prompts, confirmations, long-running TUIs).
- `ah-proc-contain` — Process-containment traits and types (platform-agnostic).
- `ah-proc-inspect` — Process inspection traits and types (threads, FDs).

#### 10. VM orchestration (local + cloud + harnesses)

- `ah-vm` — `VmOrchestrator` trait + types. Backends in `backends/`: `docker`, `hyperv`, `lima`, `qemu_kvm`, `tart`, `utm`, `wsl`, with shared `guest_scripts/`. Includes `images.rs`, `mock.rs`, `orchestrator.rs`, `provision.rs`.
- `ah-cloud-vm` — Cloud-VM adapters implementing `VmOrchestrator` (AWS, Azure, GCP, OCI, Hetzner, DigitalOcean, OVH, OpenStack, plus Kubernetes / KubeVirt / Nomad). Carrier, creds, enrollment, images, `mock_http`.
- `ah-cloud-adapter-proto` — Wire types + contract-test battery for cloud-VM adapters.
- `ah-cloud-adapter-noop` — **Bin** no-op adapter used in fixtures.
- `ah-cloud-bootstrap` — Per-platform first-boot bootstrap-payload renderer (BI1 of `Cloud-VM-Bootstrap-Wire`).
- `ah-image-credential-guard` — **Bin** Packer-time / OCI-layer-time guard refusing baked-in credentials (BI4).
- `ah-vm-recipe` — Project VM Recipes (Layer-3 build pipeline driver) — see `specs/Project-VM-Recipes.md`.
- `ah-vm-lifecycle` — VM lifecycle persistence manager + crash-recovery reconciler (CV14).
- `ah-vm-provision` — **Bin** idempotent VM provisioning over SSH for AH fleets.
- `ah-harness-vm` — **Bin** VM lifecycle management for multi-OS testing (Nix image building, QEMU control).
- `ah-harness-containers` — Container-based simulation harness (incus/docker).

#### 11. Devcontainer + container runtime

- `ah-container-runtime` — Shared container-runtime abstraction (Docker/Podman/Incus) reused by sandboxes, devcontainers, and harnesses; Incus proxy devices for port forwarding.
- `ah-devcontainer` — Devcontainer lifecycle manager.

#### 12. Identity, vault, credentials, authenticator

- `ah-identity-provider` — `IdentityProvider` trait + implementations: `spiffe_provider`, `vault_provider`, `exec_provider`, with `rotation` support — SC20.
- `ah-credentials` — Library-first multi-account credential storage (registry, secure file layout, validation, rotation, health, selection).
- `ah-credentials-tests` — Shared fixtures + mock-agent harnesses for credentials integration tests.
- `ah-vault` — Local single-user vault (UMK lifecycle, identity keypairs, sealed credentials, in-memory unlock cache).
- `ah-vault-crypto` — Pure, I/O-free crypto foundation (envelope encryption, key-committing AEAD, X25519/Ed25519, Argon2id 2SKD, HKDF, Shamir).
- `ah-vault-sync-client` — M4 vault-sync client (push/pull encrypted objects to the platform blind relay, last-writer-wins, SSE invalidation).
- `ah-authenticator` — M10 `AuthenticatorService` trait + Human-attention, TOTP (RFC 6238), WebAuthn implementations; mandatory audit on every 2FA-secret decryption.
- `ah-automation-pacing` — Human-cadence sampling primitives (typing, idle send-windows) for `ah browser`, `ah desktop`, and AMPA adapters.

#### 13. Bootstrap + enrollment (SC2 / SC20 / M15 stack)

- `ah-enroll-config` — Enrollment registry (`$STATE/agent-harbor/enrollment-daemon/enrollments.toml`).
- `ah-executor-control-proto` — Executor-resident pull-RPC protocol carried over the enrollment QUIC channel (M15).
- `ah-executor-features` — Per-host feature probes for executor capability advertisement.

#### 14. Multi-OS fleet stack (controller, follower, access point, connectivity)

- `ah-fleet-orchestrator` — **Bin + lib** orchestrator for multi-OS VM testing (config, enrollment, execution, leader/followers, selector, sharding, stage, table, test-runner, timeline, result).
- `ah-fleetctl` — **Bin + lib** controller CLI for multi-OS fleets (mock-capable).
- `ah-followerd` — **Bin + lib** follower daemon enrolling with an access point and executing dispatched commands.
- `ah-access-pointd` — **Bin + lib** access-point daemon exposing fleet inventory.
- `ah-connectivity` — Connectivity core with path-selection state machine (mock-capable) + control messages.
- `ah-ssh-bridge` — Pluggable SSH bridge interface (mock + real bridges).
- `ah-remote-exec` — Reusable SSH execution abstraction (multi-auth, per-OS dispatch, ControlMaster multiplexing, transient-error retry).
- `ah-remote-build` — **Bin** remote build/test execution on VMs after Mutagen sync.
- `ah-mutagen-sync` — Mutagen wrapper for syncing working copies to remote VMs (generates `mutagen.yml` + manages the project lifecycle).

#### 15. Terminal multiplexer adapters

- `ah-mux-core` — Low-level, AH-agnostic trait + shared types (no OS bindings).
- `ah-mux` — Monolith crate: AH adapter + all backends as feature-gated modules (`tmux`, `kitty`, `zellij`, `screen`, `wezterm`, `iterm2`, `tilix`, `winterm`, `vim`, `emacs`).
- `ah-mux-ah` — Native "ah" multiplexer implementation for the AH TUI (for users without an external multiplexer).

#### 16. Scheduled Tasks subsystem

- `ah-scheduled-tasks-parser` — Schedule-spec parser + next-fire computation (Phase S.3).
- `ah-scheduled-tasks-runtime` — Tokio Runner that polls the store, dispatches due fires through a pluggable `FireDispatcher`, recomputes `next_fire_at` (Phase S.4).
- `ah-scheduled-tasks-tools` — Manager-agent tool surface (create/list/show/update/pause/resume/trigger) with host-side natural-language schedule parser (Phase S.7).

#### 17. Notification routing, bot manager, manager-agent

- `ah-notification-routing` — Persistent inbox, typed response state machine, pluggable `Sink` trait, DB-backed routing config (through Milestone A.7).
- `ah-bot-manager` — Multi-tenant bot/channel manager (envelope-encrypted token storage, DB-backed channel registry, per-bot supervisor seam) — M1 of the Telegram-Chat initiative.
- `ah-manager-agent` — Manager-agent tool runtime (registry exposing a callable surface to the manager-agent LLM).

#### 18. AMPA (Agent Messaging & Presence Adapters) — v1.1

- `ah-ampa-manifest` — Adapter manifest parser (capability descriptors, install-form schema, custom tools, security profile) — Phase E.1.
- `ah-ampa-placement` — Install-time placement service (resolves `required_executor_features` from the bound manifest) — Phase E.2.
- `ah-ampa-ui-adapter-sdk` — SDK for AMPA UI-automation adapters (binds adapter logic to `ah browser` / `ah desktop` sessions, proxies UI events, enforces `may_request_human_attention`) — Phase E.4.

#### 19. Delegated Agent Layer

- `ah-delegated-agent-workspace` — Workspace template materialization (literal files, sparse git clones, KB exports, synthetic docs, secret refs) — Phase F.3.
- `ah-delegated-agent-session` — Session lifecycle orchestration (scope-key derivation, state-machine transitions, sandbox provisioning, TTL enforcement, reaper) — Phase F.4.

#### 20. Search, indexing, and voice

- `ah-semantic-index` — Hybrid BM25 + vector search over project documentation (SQLite FTS5 + sqlite-vec + RRF + embeddings); incorporates AH-specific spec/status parsers and heading-aware chunking.
- `ah-voice` — Voice processing (audio recording, transcription, domain error correction) — see `specs/Voice-Channel.md`.

#### 21. Browser profiles and cloud automation

- `agent-browser-profiles` — Cross-platform discovery + validation of agent browser profiles.
- `agent-browser-profiles-utils` — Health diagnostics, cookie verification, migration orchestration helpers.
- `browser-credentials-migration` — Cross-browser cookie + credential extraction, conversion, and migration.
- `cloud-automation-core` — Browser-automation primitives backed by an external Playwright driver subprocess; manages profile-bound sessions, auth state, progress reporting.
- `cloud-providers` — Provider-specific adapter registry (codex, copilot, cursor, jules, …).
- `bins/cloud-worker` — **Bin** browser-automation worker binary that consumes `cloud-automation-core` + `cloud-providers`.

#### 22. Test scaffolding and tooling

- `ah-test-scenarios` — Scenario model + loader for TUI tests.
- `ah-scenario-format` — Scenario-Format parser and playback utilities (shared across mock-server, mock-agent, recording-tests).
- `loop-driver-poc` — **Bin** rudimentary M0 agent-loop proof-of-concept.
- `cargo-test-catalog` — **Bin** cargo subcommand for building/managing a test catalog from Rust test metadata.
- `ci-skip-tracker` — Helper crate for tracking tests skipped in CI with reasons.
- `ah lint` — `ah-cli` subcommand for AH `.status.org`, `.plan.org`, and `.milestones.org` files.

### Build, packaging, and bundled OS images

Production artifacts produced from this workspace:

- **Native CLI/daemon installs** — `packaging/nfpm/*.yaml` produces `.deb` / `.rpm` packages (`agent-harbor`, `agent-harbor-cli`, `agent-harbor-fs`, `agent-harbor-ai-tools`). `packaging/homebrew/agent-harbor.rb{,.cask}` provides the Homebrew formula. `packaging/portable/ah-launcher` is the portable launcher. `install/install*.sh` covers script-based installs. `packaging/macos/com.agent-harbor.*.plist` are the launchd units for the production daemon. `packaging/systemd/` ships the Linux units. `packaging/linux/postinstall.sh` is the .deb/.rpm post-install hook.
- **Electron GUI** — `electron-app/` builds via `electron-builder.yml` to a `.pkg` (macOS), MSI (Windows), and `.deb`/`.rpm`/AppImage (Linux). Each bundle embeds the WebUI (`resources/webui/server.js`) and the CLI tools (`resources/cli/`).
- **macOS host app** — `apps/macos/AgentHarbor/AgentHarbor.xcodeproj` builds a SwiftUI host app under `packaging/dmg/` (.dmg layout). The host app embeds `PlugIns/AgentHarborFSKitExtension.appex/` built from `adapters/macos/xcode/AgentHarborFSKitExtension/` and statically links `agentharborfs-fskit-unified`.
- **AgentHarborFS daemon + helpers** — `agentharborfs-daemon`, `agentharborfs-fuse`, `agentharborfs-fskit-host`, `agentharborfs-winfsp-host`, `ah-fs-snapshots-daemon` are packaged alongside the CLI install.
- **SC27 cloud-VM base images** — `packaging/sc27-base-images/{nixos,ubuntu}/` produce Tart vmpackages and OCI image families. The Ubuntu build (`Dockerfile`, `Makefile`, systemd units `agentharborfs-daemon.service`, `ah-bootstrap-from-carrier.service`, `ah-server-enrollment-agent.service`) is the source of the base images consumed by `ah-cloud-bootstrap` (BI1) and validated by `ah-image-credential-guard` (BI4). The NixOS variant is driven from `nix/sc27-base-images.nix`.
- **SC28 devcontainer base images** — `packaging/devcontainers/{nixos-base,ubuntu-base,nix-on-ubuntu-base,agents-base}/` produce reusable devcontainer images. Each ships its own `vm-recipe.toml`. The `agents-base` image adds AH-specific hooks under `hooks/` (`ah-emit-session-moment.sh`, `claude/`, `codex/`). Flake outputs in `nix/sc28-devcontainer-images.nix`.
- **AppImage** — `packaging/appimage/` for portable Linux distribution.
- **NixOS modules** — `nix/nixos-modules/` exposes reusable modules (vm-recipes, test isolation, …) via the flake.
- **Emacs package** — `packaging/melpa/` for MELPA submission; `ide-plugins/emacs/` contains the package source.
- **Docker** — `packaging/docker/` and `deploy/docker/` for production container images; `deploy/{helm,kubernetes}` for orchestrated deployments; `deploy/postgres/` for the production DB.

### Test harnesses and fixtures

`tests/` contains both Rust crates (workspace members) and non-Rust harnesses:

- **End-to-end pipelines**:
  - `tests/unified-e2e/` — Unified E2E exercising the full production pipeline with only the LLM mocked.
  - `tests/ide-e2e/` — Scenario-driven editor E2E (only `LlmMockServer` is mocked):
    - `harness/` — Rust crate: `ScenarioHarness` + `EditorHost` trait + shared vt100 page objects.
    - `harness-macros/` — Helper proc macros.
    - `emacs/` — `EmacsHost` adapter + scenario tests.
    - `vim/` — `NeovimHost` + `Vim9Host` adapters + scenario tests.
    - `scenarios/` — Cross-language YAML scenarios (also consumed by `ide-plugins/vscode/test/wdio/`).
    - `retarget-probe/` — Linux live-retarget characterization probe.
  - `tests/e2e-tests/{acp-client-runs-scenario,agent-activity-integration,ask-expert-integration,claude-code-fork,launcher-commands,native-tui-mode,review-harness,task-executor-integration}` — Topic-specific E2E suites.
- **Fleet harnesses**:
  - `tests/fleet-connectivity-harness-local/` — Local-process harness (M3) for connectivity drivers.
  - `tests/fleet-container-harness/` — M4 container harness (incus + docker) built atop `ah-container-runtime`.
  - `tests/fleet-e2e/`, `tests/fleet-vm-e2e/` — Fleet orchestration E2E (mock + real VMs).
  - `tests/sc15-incus/` — SC15 incus-based testing of real substrates that run agent sessions (k3s, Nomad, KubeVirt, devcontainer): incus-profiles, nixos-configs, scenarios, scripts, ubuntu-images.
  - `tests/mock-cloud/` — host-process cloud-adapter wire-shape lanes (Moto + wiremock; no Incus): verify each SC13 adapter's create-VM request + BI1 carrier.
- **AgentHarborFS harnesses**:
  - `tests/agentharborfs-daemon-backstore-integration/` — Daemon backstore mode tests.
  - `tests/fs-snapshots-test-harness/` — Smoke tests for snapshot providers (AgentHarborFS, FSKit, git).
  - `tests/fskit/` — FSKit extension integration tests (shell-based, macOS).
- **Sandbox / enforcement**: `tests/cgroup-enforcement`, `tests/container-enforcement`, `tests/debugging-enforcement`, `tests/network-enforcement`, `tests/overlay-enforcement`, `tests/vm-enforcement`, `tests/sandbox-integration`.
- **Anti-halting**: `tests/anti-halting-v1-acceptance/` (M37 v1 acceptance), `tests/agent-matrix/{sandbox-modes,stuck-commands}` (M34), `tests/stuck-binaries/`.
- **Shim / hooks E2E**: `tests/e2e-shim-{a,b}`, `tests/e2e-call-real-shim`, `tests/e2e-auto-propagation-shim`, `tests/e2e-stackable-hooks{,-b}`.
- **Packaging / install**: `tests/appimage-linux-upgrade`, `tests/native-linux-package-upgrade`, `tests/nix-{darwin-switch,home-manager-switch,install-test,nixos-system-switch}`, `tests/portable-linux-upgrade`, `tests/package-activation-gate`, `tests/package-release-gate`, `tests/package-test-log-hygiene`.
- **Prepared-guest gating**: `tests/prepared-docker-guests`, `tests/prepared-incus-guests`, `tests/prepared-guest-capabilities`, `tests/prepared-guest-leases`.
- **Capture / replay**: `tests/mitmproxy_local_capture/` (Python-based mitmproxy capture rig).
- **Voice fixtures**: `tests/fixtures/voice/`.
- **Catalog + scenarios**: `tests/catalog/`, `tests/scenarios/{access-point,assertions,auth,basic,e2e,errors,event-types,examples,launcher,mock-agent,multimodal,perf,permissions,realistic,recorder,retry_after_long_wait,screenshots,session,side_effects,stuck-commands,task-workflows,terminal,webui-state,…}`.
- **Misc utilities**: `tests/agent-ttfb-tolerance` (version-pinned cache test for agent CLI TTFB), `tests/computer-use`, `tests/example-repos/python-hello-world`, `tests/golden/translation`.
- **Test tools** (`tests/tools/`):
  - `inspect_ahr.rs` — Tool for inspecting `.ahr` recording files.
  - `mock-agent/` — Python ACP mock agent (scenarios, agent-requests, examples, hooks, `replay-recording.sh`, `start_test_server.py`).
  - `mock-agent-acp/` — ACP mock-agent scenarios + runner script for stdio client checks.
  - `mock-cloud-agent-service/` — TypeScript chat/playwright mock for cloud-agent providers.
  - `mock-session-viewer/`, `mock-tui-dashboard/`, `session-browser/` — TUI debugging tools.
  - `e2e_macos_fskit/e2e_io_test.py` — FSKit IO E2E test.

### Electron GUI application architecture

`electron-app/` contains the **Agent Harbor GUI** — a cross-platform Electron application that provides the primary graphical interface on macOS, Windows, and Linux. It embeds the WebUI, manages browser automation for cloud agents, and provides native OS integrations.

GUI responsibilities:

- **WebUI process management** — launches and monitors the `ah webui` process. Critical optimization: the WebUI server runs via Electron's bundled Node.js using `ELECTRON_RUN_AS_NODE=1`, eliminating the need for a separate Node.js install (~50–80 MB saved).
- **Browser automation** — Playwright-based automation for cloud agents (Codex, Claude, etc.).
- **Native OS integration** — system tray, notifications, global shortcuts, URL-scheme handling.
- **CLI bundling** — packages the complete AH CLI toolchain for unified installation.

Key architecture decisions:

- Electron + TypeScript (Node.js main process + optional renderer).
- Bundled Chromium for consistent browser automation via Playwright.
- Rust native addons for process management / core logic (via N-API / neon-bindings) — the WebUI manager lives in `electron-app/src/main/webui-manager.ts` and replaces the deprecated `ah-gui-webui-manager` Rust addon (now removed).
- WebUI embedding: `BrowserWindow` loads the WebUI from `http://localhost:PORT`.
- See `docs/research/Electron-Packaging/Using-Electron-As-NodeJS.md` for the `ELECTRON_RUN_AS_NODE` implementation details.

Layout (selected):

```text
electron-app/
├─ src/main/
│  ├─ index.ts, window-manager.ts, webui-manager.ts, tray-manager.ts
│  ├─ notification-manager.ts, protocol-handler.ts, shortcut-manager.ts
│  ├─ ipc-handlers.ts
│  └─ browser-automation/{profile-manager,playwright-manager,codex-automation,selectors}.ts
├─ src/renderer/preload.ts
├─ assets/{icon.png,icon.icns,icon.ico,tray-icon-Template.png,tray-icon.png}
├─ resources/
│  ├─ webui/server.js          # SolidStart server entry (built from webui/app/)
│  └─ cli/                     # Bundled CLI binaries from the Rust workspace
├─ package.json
└─ electron-builder.yml
```

### macOS system-extension host app

`apps/macos/AgentHarbor/` is a separate native macOS app required by Apple for system-extension registration. It is **distinct** from the Electron GUI and serves a macOS-only purpose.

- **Extension hosting** — contains and manages the AgentHarborFSKitExtension (and any future system extensions).
- **Registration** — handles PlugInKit registration with the macOS System Extensions framework.
- **Lifecycle management** — loading, unloading, system-approval workflows.
- **Minimal UI** — status monitoring + approval prompts.

Build/distribution:

- Standard `.app` bundle with embedded `appex` (extension) bundles in `PlugIns/`.
- Requires code signing + notarization for system-extension approval.
- Universal binary (Intel + Apple Silicon).
- Extension source lives in `adapters/macos/xcode/AgentHarborFSKitExtension/`; compiled extensions are embedded into the host app's `PlugIns/` directory.
- `adapters/macos/system-extension-activator/` is a small Objective-C helper that triggers activation from the command line.

### WebUI structure

- `webui/app/` — Main SolidJS application with SSR via SolidStart.
- `webui/mock-server/` — Legacy TypeScript mock REST API (deprecated; superseded by the Rust `ah-rest-server`'s `mock_server` bin and `mock_control` module).
- `webui/e2e-tests/` — Playwright E2E suite with pre-scripted scenarios driving both mock server and UI interactions.
- `webui/shared/` — `@agent-harbor/webui-shared` — ViewModels, services, SolidJS components, types, consumed by:
  - `webui/app/` (original consumer)
  - `electron-app/` (transitively via the bundled WebUI server)
  - `ide-plugins/vscode/` (webview imports SolidJS components + ViewModels directly)
  - `ide-plugins/emacs/viewmodel-src/` and `ide-plugins/nvim/viewmodel-src/` (depend on shared ViewModel interfaces + test fixtures; their editor-specific TS ViewModels are codegen'd to Elisp / Lua).

### IDE plugins structure

`ide-plugins/` holds editor extensions. See `specs/Editor-Support/` for per-editor PRDs and the shared overview. Architectural cross-reference: [`docs/Component-Architecture.md` §1.5](../docs/Component-Architecture.md) enumerates each extension's activation events, module layout, and AHR-event consumption.

- `ide-plugins/shared/codegen/` — TS schema → Elisp `cl-defstruct` / Lua tables generator. Schemas from `webui/shared/` plus editor-specific ViewModels from `ide-plugins/{emacs,nvim}/viewmodel-src/` are compiled into each plugin's `src-generated/` / `lua-generated/`.
- `ide-plugins/shared/viewmodel-sidecar/` — Node/Bun runtime hosting editor-specific ViewModel _behaviour_ (not just schemas) for Emacs and Neovim, exposed over JSON-RPC. Neovim/Emacs runtime calls into it for non-hot-path logic.
- `ide-plugins/vscode/` — VS Code (and Cursor / Windsurf / VSCodium) extension. TypeScript; depends on `@agent-harbor/webui-shared`. Manifest `ide-plugins/vscode/package.json`, entry `ide-plugins/vscode/src/extension.ts`. Tested with WDIO + `wdio-vscode-service` because it is the only test platform that can step into VS Code's deeply nested webview iframes.
- `ide-plugins/emacs/` — GNU Emacs 29+ package (`agent-harbor.el`). Elisp; consumes generated `cl-defstruct`s and the viewmodel sidecar. Distribution adapters at `ide-plugins/emacs/{doom,spacemacs}/`; tests at `ide-plugins/emacs/tests/`.
- `ide-plugins/nvim/` — Neovim 0.10+ plugin (Lua) with a Vim 9 fallback shim (Vimscript). Lua modules under `ide-plugins/nvim/lua/agent-harbor/`; Vim 9 entry stubs under `ide-plugins/nvim/{plugin,autoload}/agent_harbor.vim`; filetype detection at `ide-plugins/nvim/ftplugin/agent-harbor.lua`. Consumes generated Lua tables and the viewmodel sidecar.

Tests live separately under `tests/ide-e2e/` and are scenario-driven — `LlmMockServer` plus a YAML scenario file is the only mocked component; the rest of the system runs end-to-end exactly as in production, mirroring the pattern established by `tests/unified-e2e/`.

### Multiplexer crates structure

We use the [subcrates design pattern](Subcrates-Pattern.md) with a **monolith + facades** strategy to reduce compile times while preserving optional tiny crates:

- `ah-mux-core` — Low-level, AH-agnostic trait + shared types (no OS bindings).
- `ah-mux` (monolith) — High-level AH adapter + all concrete backends as modules gated by cargo features (e.g. `tmux`, `wezterm`, `kitty`, `iterm2`, `tilix`, `winterm`, `vim`, `emacs`, `zellij`, `screen`). Only requested features compile.
- Optional facade crates can re-export per-backend slices when desired (e.g. an `ah-mux-tmux` facade would depend on `ah-mux` with `features=["tmux"]` and re-export `ah_mux::tmux::*`).
- `ah-mux-ah` — Native built-in multiplexer for users without an external multiplexer.

Why this helps:

- One heavy compilation unit: all codegen happens in `ah-mux` once even with multiple backends.
- Facades compile in milliseconds and maintain package boundaries when published.
- Flexible consumption: single-dep monolith or per-backend facades without N× compile cost.

Gotchas:

- Visibility changes: code moved under `ah-mux` modules; adjust `pub(crate)` / paths accordingly.
- Proc-macro crates cannot be merged (n/a here).
- Tests/examples may need to move into `ah-mux/tests/` or remain in facades if they rely on crate boundaries.

Extra compile-time wins: unify dependency versions/features (consider a workspace-hack crate); use sccache / `RUSTC_WRAPPER`; check `CARGO_BUILD_TIMINGS`.

See [CLI.md](CLI.md) for the command surface and [Sandbox-Profiles.md](Sandbox-Profiles.md) for isolation profiles.

### Cloud setup scripts (paths preserved)

The following helper scripts remain at the repository root for backwards compatibility with existing tooling and docs:

- `codex-setup`
- `copilot-setup`
- `jules-setup`
- `goose-setup`

They are external helpers and may call into Rust binaries as migration proceeds. New provider scripts should also live at the repository root for consistency.

### Legacy Ruby

`legacy/ruby/` retains the original Ruby implementation intact during the Rust migration. Tests continue to run under `legacy/ruby/test/` until replaced by Rust acceptance tests under `tests/`. Top-level `bin/` may host thin shims that exec Rust `ah` as features roll over.

### Testing and CI

- Unit tests live within each crate; cross-crate tests in `tests/` mirror acceptance plans in AgentHarborFS, CLI, fleet, sandbox, anti-halting, and packaging specs.
- CI fans out per crate (build/test/lint) and runs privileged lanes only where necessary (FUSE / WinFsp / FSKit / sandbox-net / fleet-vm-e2e).
- `cargo-test-catalog` builds a unified catalog of test metadata across the workspace, consumed by CI shard-distribution and reporting.
- `ci-skip-tracker` records and surfaces tests intentionally skipped in CI along with reasons.
- `ah lint` enforces structure on `.status.org`, `.plan.org`, and `.milestones.org` files used by the milestone/planning workflows.

### Note on renamed / removed crates

A few crates referenced in earlier revisions of this document have been removed or merged:

- `semantic-search` and `ah-doc-index` — folded into `ah-semantic-index` (hybrid BM25+vector search now incorporates AH-specific spec/doc parsing directly).
- `ah-audio` — folded into `ah-voice` (audio recording, transcription, domain error correction).
- `ah-state` — superseded by `ah-local-db` (SQLite-backed local state).
- `ah-notify` — notification delivery moved into `ah-notification-routing` (sink-based architecture replaces the standalone notify crate).
- `ah-fleet` (aggregator) — never split out; fleet primitives live in `ah-fleet-orchestrator`, `ah-fleetctl`, `ah-followerd`, `ah-access-pointd`, `ah-connectivity`.
- `ah-schemas` — JSON-schema loading is provided by each consuming crate using `ah-rest-api-contract` or domain-specific validators; `schemas/` remains the runtime asset directory.
- `ah-gui-core` — deprecated; the Electron app handles process management directly via TypeScript.
- `ah-gui-webui-manager` — deprecated; replaced by `electron-app/src/main/webui-manager.ts`.

## Repository Layout

This document is a **comprehensive inventory** of the agent-harbor monorepo as of SC34. It lists every directory at the top level, every crate in the Rust workspace, and the major non-Rust sub-projects (TypeScript packages, packaging trees, test harnesses, the commercial `platform/` submodule). It is intentionally long: the goal is for someone touching the repo for the first time to be able to locate any subsystem from this single file.

Cross-references: see [CLI.md](CLI.md) for the user-facing command surface, [Sandbox-Profiles.md](Sandbox-Profiles.md) for isolation profiles, [Cloud-VM-Bootstrap-Wire.plan.org](../milestones/Cloud-VM-Bootstrap-Wire.plan.org) for the bootstrap pipeline that SC13/BI1 — BI4 implement, [Multi-OS-Testing.md](Multi-OS-Testing.md) for the fleet stack, and `specs/Editor-Support/` for the IDE plugin layer.

### Principles

- Libraries first; binaries are thin entry points.
- Clear prefixes per domain: `ah-*` (application crates), `agentharborfs-*` (filesystem), `sandbox-*` (cross-platform sandbox primitives), `ah-sandbox-*` (per-OS sandbox providers), `ah-ampa-*` (Agent Messaging & Presence Adapters), `ah-cloud-*` (cloud-VM adapters), `ah-vault-*` (E2E credential vault), `ah-vm-*` (VM lifecycle / recipes / provisioning), `ah-fleet*` / `ah-followerd` / `ah-access-pointd` (Multi-OS testing fleet), `ah-scheduled-tasks-*` (scheduler), `ah-delegated-agent-*` (Delegated Agent Layer), `ah-command-trace-*` (R9 shim), `ah-mux*` (terminal multiplexer adapters), `ah-rest-*` (REST contract/client/server).
- Cross-platform adapters are minimal shims to a shared Rust core.
- Specs in `specs/` are authoritative; runtime JSON schemas live under `specs/Schemas/` for code to consume.
- Temporary coexistence: legacy Ruby kept intact under `legacy/ruby/` during transition.

### Top-level layout

```text
agent-harbor/
├─ Cargo.toml                    # [workspace] enumerating every crate under crates/, tests/, bins/
├─ Cargo.lock
├─ .cargo/config.toml            # linker/rpath, per-target cfgs
├─ Justfile                      # primary task runner
├─ flake.nix / flake.lock        # Nix dev shells, packages, NixOS modules; pins the Rust toolchain (nix/package-sets/rust-toolchain.nix)
├─ repro.nim                     # Reprobuild dev-environment declaration (`just` enters it via `repro exec` on native Windows)
├─ .config/                      # cargo-nextest profiles (nextest.toml, nextest-platform.toml)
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
├─ .vim/  .obsidian/             # Editor-specific config (checked in)
├─ specs/                        # Source-of-truth specs (this file lives here) + topic subdirectories (Editor-Support/, Sandboxing/, …)
│  ├─ Glossary.md                # Canonical definitions of Agent Harbor terms (the project glossary)
│  ├─ Internal/                  # Internal architecture notes (threading model, multi-OS VM infrastructure, …)
│  ├─ Schemas/                   # JSON schemas consumed at runtime (agentharborfs control, config, session events)
│  └─ Public                     # Compatibility symlink to specs/ itself, so old `specs/Public/…` links resolve
├─ milestones/                   # Execution ledgers (.plan.org / .milestones.org)
├─ issues/                       # Recorded defects and gaps (one .org file per issue)
├─ docs/                         # Developer docs (how-to, runbooks, M*-SEC review reports)
│  └─ research/                  # Investigative notes (formerly specs/Research/): platform APIs, session formats, Electron packaging, …
├─ ah-lib/                       # Standard-library assets shipped with AH (loaded by ah-lib-loader)
│  ├─ agents/                    # Built-in agent prompts (Manager-Agent, Implementation-Agent)
│  │  └─ manager/                # Manager situation prompts (Distill-Operator-Message.md, Executive-Trajectory-Review.md, …)
│  ├─ roles/                     # Role prompts and the default autonomy guide (default-autonomy.md)
│  ├─ review-agents/             # Built-in review-agent profiles
│  ├─ skills/                    # Reusable agent skills (Desktop-Automation, Onboard-Project-VM, …)
│  ├─ workflows/                 # `/cmd` workflow definitions
│  ├─ guides/                    # AI-Development-Guide and related authoring guides
│  └─ specs/                     # Feature-Catalog.md / Milestones-Files.md authoring specs + declarative Org schemas (milestones-file.schema.toml, manager-journal.schema.toml)
├─ platform/                     # GIT SUBMODULE — commercial layer (private repo)
│  └─ crates/
│     ├─ ah-auth/                # OAuth / password / email-verification for the hosted platform
│     ├─ ah-billing/             # Stripe integration
│     ├─ ah-platform-access-point/ # Hosted access-point server booting the DB-backed platform cell (forced-RLS Postgres)
│     ├─ ah-platform-analytics/  # Per-user token/activity attribution against the platform usage ledger
│     ├─ ah-platform-api/        # Hosted-platform REST endpoints
│     └─ ah-vault-sync/          # Blind relay + metadata authority for the E2E credential vault
├─ agent-harbor-public/          # GIT SUBMODULE — public-facing repo (README, docs site, OpenAPI, public ah-lib)
├─ crates/                       # All open-source Rust crates (see "Crate inventory" below)
├─ bins/                         # Binary-only crates with their own packaging assets
│  └─ cloud-worker/              # `cloud-worker` — browser-automation worker for cloud agents
├─ bin/                          # Hand-written shell entrypoints / launcher shims
│  ├─ agent-task                 # ah agent-task launcher
│  ├─ ah-fs-snapshots-daemon     # Wrapper exec'ing the Rust ah-fs-snapshots-daemon
│  ├─ download-internet-resources
│  ├─ get-task, install-extras, mock-agent, start-work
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
│  ├─ vscode/                    # VS Code / Cursor / Windsurf / VSCodium extension (TypeScript)
│  ├─ emacs/                     # GNU Emacs 29+ package (agent-harbor.el + agent-harbor-*.el modules)
│  └─ nvim/                      # Neovim 0.10+ plugin (Lua) + Vim 9 shim
├─ electron-app/                 # Cross-platform Electron GUI (see dedicated section below)
├─ apps/                         # Platform-specific app bundles + marketing/docs sites
│  ├─ agent-harbor.com/          # Marketing site (Next.js + Storybook)
│  ├─ docs.agent-harbor.com/     # Docs site (Next.js)
│  └─ macos/AgentHarbor/         # Native macOS host app for the FSKit system extension (XcodeGen project.yml + Package.swift)
├─ adapters/
│  └─ macos/
│     ├─ xcode/AgentHarborFSKitExtension/      # FSKit extension Swift source (consumes agentharborfs-fskit-unified)
│     └─ system-extension-activator/     # Tiny Obj-C helper that triggers system-extension activation
├─ js-libs/                      # Published TypeScript libraries
│  ├─ rest-client/               # `@agent-harbor/rest-client` — TS client for the REST API
│  ├─ sdk/                       # `@agent-harbor/sdk` — TaskOrchestrationSDK for manager agents
│  ├─ sse-client/                # `@agent-harbor/sse-client` — SSE event consumer
│  ├─ milestones-file/           # `@agent-harbor/milestones-file` — milestone Org parser/writer
│  ├─ embed/                     # `@agent-harbor/embed` — site-facing embed SDK for BYOS third-party web integration
│  ├─ embed-protocol/            # `@agent-harbor/embed-protocol` — SDK↔embed postMessage protocol
│  ├─ platform-contract/         # `@agent-harbor/platform-contract` — platform API contract with open-source stubs
│  └─ plugin-host/               # `@agent-harbor/plugin-host` — experimental JS Plugin Host for the Plugin Framework
├─ packages/                     # Yarn-workspace TS harnesses (legacy / experimental)
│  ├─ coding-agent-harness/      # Old TS coding-agent harness (being superseded by Rust)
│  ├─ delegating-agent-harness/  # Delegating-agent shim
│  ├─ loop-driver/               # TS loop driver PoC sibling of loop-driver-poc
│  ├─ workflow-sdk/              # `@agent-harbor/workflow-sdk` — TS CLI framework for defining workflows
│  └─ workspace-manager-harness/
├─ python-libs/
│  └─ agent-harbor-sdk/          # Python SDK published to PyPI
├─ packaging/                    # Build/packaging assets (see dedicated section below)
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
├─ install/                      # Install scripts: posix-entry.sh, install.sh, install-native.sh and lib/ (Linux and macOS, served at /); install.ps1 (Windows, served at /windows)
├─ nix/                          # Nix packaging definitions
│  ├─ ah-linux-nixos-base.nix    # Base NixOS module
│  ├─ darwin-module.nix
│  ├─ devshell.nix, packages.nix, package-sets/
│  ├─ home-manager-module.nix
│  ├─ linux-background.nix       # Linux Background Process: native (beside `ah`) and portable (Electron) builds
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
├─ fixtures/, test-fixtures/, test-runs/               # Test data & ephemeral state (test-runs/ is gitignored)
├─ images/, assets/, resources/, configs/, config/      # Static assets
├─ third_party/winfsp-sys/       # Vendored WinFsp sys bindings
├─ vendor/agent-client-protocol-schema/ # Vendored ACP schema crate (path dependency in Cargo.toml)
├─ spack/                        # Spack package definitions (experimental reprobuild integration)
├─ legacy/ruby/                  # Original Ruby implementation (frozen during the Rust migration)
├─ codex-setup, copilot-setup, jules-setup, goose-setup, open-hands-setup, claude-code-setup # Cloud-agent provider helper scripts
├─ common-pre-setup, common-setup-env, common-agent-instructions, common-materialize-extras, common-post-setup # Shared helpers they source
└─ README.md, AGENTS.md   # AGENTS.md is the agent instructions file; no CLAUDE.md (it would shadow AGENTS.md)
```

A handful of additional top-level directories (`.agentharborfs-runtime/`, `.agents/`, `.direnv/`, `.claude/`, `.opencode/`, `.playwright-mcp/`, `.tmp/`, `.vale/`, `.yarn/`, `nix-out/`, `nix-shell-tests/`, `repomix/`, `setup-tests/`, `notes/`, `manual-tests/`, `local-docs/`, `bench/`, `agent-requests/`, `scratch/`) hold caches, transient state, vendored runtime caches, and curated agent inputs/outputs. They are intentionally omitted from the tree above to keep it readable.

### Crate inventory (every workspace crate)

The workspace contains **199 crates** under `crates/` (its members there, as `cargo metadata --no-deps` lists them). Four further crate directories under `crates/` are not members and are not counted: `ah-agent-claude`, `ah-agent-codex`, and `ah-tui-test` are commented out of `[workspace] members`, and `ah-acp-mock-client` is not listed there at all. The inventory still lists those four, each marked as not a workspace member. The workspace also includes the dedicated `bins/cloud-worker` binary, four of the commercial submodule's eight `platform/crates/*` crates (`ah-auth`, `ah-billing`, `ah-platform-api`, `ah-vault-sync`, which are members because `crates/*` depend on them by path; all eight belong to the submodule's own Cargo workspace, and the other four are not: no `crates/*` crate depends on `ah-admin-api`, `ah-migrate-hosted`, `ah-platform-access-point` or `ah-platform-analytics`. The first three are nonetheless built from this repository, as generated-only members overlaid into the Nix build source by `nix/packages.nix`; `ah-platform-analytics` is not built here at all), and the test-only crates under `tests/*` (see the "Test harnesses" section). Each entry below has a one-line description sourced from the crate's `Cargo.toml` description field or its `//!` lib.rs header.

#### 1. CLI & front-end (`ah` binary surface)

- `ah-cli` — **Bin** `ah`: the main Clap-driven CLI. Subcommand surface spans `acp`, `agent`, `ask`, `branch`, `browser-profiles`, `cloud-coding`, `code`, `completions`, `config`, `credentials`, `editor` (+ `editor-mux`), `executor`, `feedback`, `gc`, `health`, `implement`, `lint`, `login`/`logout` (including enrollment management), `manager`, `messages`, `milestone`, `onboard`, `open`, `parallel-query`, `plan`, `predictive-echo`, `provider-discovery`, `record-snapshot`, `repo`, `research`, `rest-branch`, `rest`, `review`, `sandbox`, `scheduled-task`, `search`, `server` (start, stop, status, activate-installed-version, cleanup-installed-version, footprint, autostart, remote-tasks, install, perm-setup, in-vm services, pull-RPC dispatcher, enrollment IPC/pool, service-activator, bootstrap-from-carrier, drop-privs-exec, run-as-user), `session`, `show-execution`, `snapshot`, `spec`, `starting-points`, `system`, `task`, `transport`, `tui`, `use`, `version`, `vm` (recipe), `voice`, `webui`, `workspace`. Includes the `enroll` module behind the enrollment forms of `ah login` and `ah logout --enrollment` (control-protocol, daemon-config, paths).
- `ah-tui` — Ratatui-based terminal UI: dashboard loop, ACP client, agent-session loop, scheduled-tasks view, session-viewer dependencies, golden-test harness, replay/record helpers.
- `ah-tui-multiplexer` — AH-specific multiplexer abstractions on top of `ah-mux-core` (standard layouts, task management).
- `ah-tui-test` — **Bin** test driver for TUI scenarios. Not a workspace member: commented out of `[workspace] members` until it is updated for the new TUI architecture.
- `tui-testing` — TUI testing framework with ZeroMQ IPC for screenshot capture.
- `ah-client-api` — Client API trait shared between the TUI and `ah-rest-client`.
- `ah-background` — **Bin** the Background Process (Tier 1, formerly `ah-tier1`): always-running per-user process that owns the tray icon (animated activity icon, feedback requests, fleet machines), the global launcher and hold-to-talk shortcuts, the Slint composer launcher (Task/Chat modes, `@`/`/` sigil autocomplete), voice dictation and always-on listening, and feedback notifications. Ships inside the GUI on macOS as `Agent Harbor Background Process.app` (`crates/ah-background/macos/`); the GUI starts it. See [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md) and [Auto-Daemonization.md](Auto-Daemonization.md) §_Tier 1_.
- `ah-macos-launcher` — **Lib + Bin** macOS sandbox launcher.
- `ah-bundled-oq` — No code: its one dependency keeps `org-query-cli`, the CLI package of the `oq` that every package bundles beside `ah`, in `Cargo.lock`, so Nix builds that `oq` from the workspace lock under the shared Cargo registry policy (operator decision 2026-11-19, [Packaging.md § Package Components](Packaging.md)).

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
- `ah-project-materializer` — Project materializer protocol (`specs/Workspace-Repositories.md`): versioned JSON Schema, client, preparer with the checks every adapter is held to (plan validation, result verification, durable invocation keys, atomic publish), descriptor registry, adapter-side `serve`, and the conformance suite (**bin** `ah-materializer-conformance`).
- `ah-git-materializer` — Plain Git project materializer, the protocol's reference adapter (**bin** `ah-git-materializer`; `ah` serves the same adapter itself as its built-in `plain-git`); **bin** `ah-materializer-fixture` is its fault-injecting test fixture.
- `ah-workflows` — Workflow expansion engine for `/cmd` directives and `@agents-setup` environment directives.
- `ah-workspace-delta` — Cross-environment workspace delta computation + ancestor-commit search.
- `ah-starting-point` — Layer-2 starting-point management on top of the `FsSnapshotProvider` trait.
- `ah-snapshot-service` — Shared snapshot orchestration (provider selection + recorder IPC) reused by CLI/REST/ACP.
- `ah-lib-loader` — Loader for the `ah-lib/` standard library (review agents, skills, agent prompts, workflows).
- `ah-file-ref` — Shared file-reference resolver for configuration values: `ah-db://` virtual files, `ah-lib://` assets, and per-host plain paths (Configuration-System Reform CFG7).
- `ah-db-migrations` — Shared schema-migration runner for every product database (SQLite + PostgreSQL): normalized-SQL checksums, forward-only planning, per-consumer tracking tables, legacy-database recreation (policy in `docs/Database-Migrations.md`).
- `ah-migrate` — **Lib + Bin** one-shot hosted database migrator and serving-credential preflight; the binary is a thin entry point over the library.
- `ah-org-context` — Pure org-context RBAC resolver for `.ah/org/org.toml` (roles, people, grants) — see `specs/Organizational-Context.md`.
- `ah-extensions` — Extensions (user-defined agent capability bundles of skills, MCP servers, plugins, and credentials): source-format-neutral manifest (`extension.toml`, legacy `extra.toml`), typed model, content addressing, and effective-set resolver — see `specs/Extensions.md`.
- `ah-plugin-protocol` — Shared, versioned Plugin Protocol contract (typed messages + JSON Schema validator) and core-side compositing/relay helpers for the experimental Plugin Framework — see `specs/Plugin-Framework.md`.
- `ah-analytics` — Session-analytics foundation: typed metric store, generic event-stream metric processor, session activity model, and session/project/global rollups — see `specs/Session-Analytics.md`.

#### 3. REST server, REST client, and ACP gateway

- `ah-rest-api-contract` — Schema types + input validation shared between the production server and mock clients.
- `ah-rest-server` — **Bin + lib** Axum-based REST server. Modules include `acp` (gateway/translator/transport/notify/recorder), `acp_bridge`, `acp_client`, `agentharborfs_snapshots`, `auth`, `auto_snapshot`, `bot_supervisor`, `channel_inbound`, `chat_rbac`, `conversation_export`, `editor_retarget`, `enrollment` (iid/pickup/svid/tokens), `executor` (incl. `executor_presence`, `executor_routing`), `fleet_assignment`, multiple inbound bridges (`email_inbound`, `github_inbound`, `gitlab_inbound`, `irc_inbound`, `linear_inbound`, `matrix_inbound`, `slack_inbound`, `whatsapp_inbound`, `zulip_inbound`), `group_attention`, `milestone_parser`, `mock_control` (+ store), `mock_dependencies`, `notification_routes`, `quic_recording_ingest`, `sandbox_defaults`, `scheduled_task_system_handlers`, `sdk_auth`, `security_audit`, `service_activator`, `task_socket`, `tray_metrics`, `vm_session_launcher`, `webui_assets`. Handlers cover agentharborfs, branches, capabilities, chat (install-placement, onboarding, projects, rbac, rooms, test, tools, webhook), context-files, delegated agents (drafts, inbound, quotas, sessions), delta, drafts, editor-support, executors (+ enrollment + features), feedback, file-content, OAuth handlers for all chat platforms, health, hosted-platform, manager-agent + manager-channels + manager-thinking, messages, metrics, milestones, onboard, openapi, platform, projects, recording, repositories, running-agent, scheduled-tasks, sdk, semantic-search, sessions, snapshots, starting-points, tasks, telegram-branded, user, vm-sessions, voice, workspaces. Middleware covers rate-limit + tenant validation.
- `ah-rest-client` — REST client for remote mode (used by CLI/TUI/IDE plugins).
- `ah-rest-client-mock` — Mock REST client backed by scenarios.
- `ah-rest-mock-client` — Mock REST client implementing the TaskManager trait for testing (separate from the scenario-backed variant).
- `ah-acp-bridge` — Shared ACP↔AH translation helpers (parsing, status-classifier, translation) reused by the REST gateway, CLI access-point bridge, and TUI clients.
- `ah-acp-mock-client` — Mock ACP client for testing ACP agents. Not a workspace member: absent from `[workspace] members`.
- `ah-admin-api` — **Not under `crates/`.** The multi-tenant admin dashboard backend (tenant management, quotas, API keys, usage stats, audit-log querying) is commercial and lives in the submodule's own Cargo workspace at `platform/crates/ah-admin-api`; it is listed here because the `ah-admin-api` Nix package, the NixOS module (`nix/nixos-modules/ah-admin-api.nix`), the Docker image and the WebUI e2e server launcher are all in this repository and resolve the same binary name.

#### 4. Agent execution (RunningAgent + per-agent impls)

- `ah-running-agent` — Unified `RunningAgent` trait abstracting ACP, PTY, and remote agent execution (SC32). Surfaces `RemoteRunningAgent`; mock variant available.
- `ah-agents` — AI coding-agent abstraction layer (Claude Code, Codex CLI, Gemini CLI, …); hosts `AcpRunningAgent` and `PtyRunningAgent`.
- `ah-agent-claude` — Lightweight facade for the Claude Code agent. Not a workspace member: commented out of `[workspace] members`.
- `ah-agent-codex` — Lightweight facade for the Codex CLI agent. Not a workspace member: commented out of `[workspace] members`.
- `mock-agent` — Scenario-driven ACP mock agent (library + binary).
- `ah-session-supervision` — Executable inventories and formal-model tooling for Agent Session Supervision (M0), with **Bins** `ah-session-supervision-capabilities` and `ah-session-supervision-model-check` — see `specs/Agent-Session-Supervision.md`.

#### 5. Recording stack (`ah agent record`, PassthroughRecorder, AHR, MITM)

- `ah-recorder` — **Bin + lib** `ah agent record` implementation. Modules: `format` (.ahr file format with Brotli + record serialization), `viewer` (Ratatui viewer from vt100 model), `ipc` (instruction-injection server with SSZ), `pty`, `passthrough_recorder`, `event_fusion`, `ahr_events`, `snapshots` (+ `snapshot_association`, `snapshot_payload`), `terminal_state`, `replay`, `reader`, `writer`, `non_interactive`.
- `ah-passthrough-protocol` — Transport-agnostic session-socket protocol for the passthrough recorder's follower channel.
- `ah-command-trace-shim` — Cross-platform DYLD/LD_PRELOAD interpose shim (R9) for command capture; submodules `hook_safe_io`, `net_redirect`, `passthrough`, per-platform implementations.
- `ah-command-trace-proto` — SSZ protocol types for shim↔recorder communication.
- `ah-command-trace-server` — Tokio-based server for the command trace protocol.
- `ah-command-trace-client` — High-level client for the command trace server.
- `ah-command-trace-e2e-tests` — End-to-end tests for shim injection (kept separate to prevent `cargo test` contamination).
- `ah-command-trace-shim-static` — Zero-`DT_NEEDED`, `no_std`, no-libc cdylib build variant of the command-trace shim's runtime foundation (SBI-M1 of `specs/Static-Binary-Command-Interception.md`).
- `ah-static-inject` — `ptrace` suspended-start driver that injects a PIC blob into statically linked (`LD_PRELOAD`-immune) targets on x86_64 Linux (SBI-M2).
- `ah-es-observer` — **Lib + Bin** Tier-3 macOS EndpointSecurity `AUTH_EXEC` observer: authorizes each exec against the shared command-trace allowlist and denies a disallowed one (it can observe, allow, or deny, but not rewrite).
- `ah-cmdtrace-allowlist` — Shared per-command allowlist for proxy-driven command routing, read by the command-trace shim and written by the ACP client in `ah-agents` — see `specs/Proxy-Driven-Command-Routing.md`.
- `llm-api-proxy` — LLM API proxy library used by the WebUI (API translation, routing, metrics, scenario playback, anti-halting, browser backend).
- `ah-active-proxy` — Active Proxy provider-neutral logical items (tool calls, text, file-write candidates) and the item-scoped JSON/SSE/HTTP/2/WebSocket assembler, correction transactions, cancellation, and re-encoder — see `specs/Active-Proxy.md`.
- `ah-active-proxy-bench` — Active Proxy M0 architecture contract and platform-tagged subprocess cost harness, with **Bins** `active-proxy-cost-bench` and `active-proxy-bench-fixture`.
- `amp-poc-backend` — **Lib + Bin** reusable amp thread-actor protocol server core (reverse-engineered from the amp CLI) that drives a real amp CLI to its native approval surface with only the LLM mocked; `llm-api-proxy` serves the same endpoints from the library.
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
- `ah-win-short-names` — Windows 8.3 short-name resolution for AgentHarborFS path classification, shared by the interpose shim and the WinFsp adapter.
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
- `ah-win-device-map` — Windows per-process DOS device-map primitives shared by the sandbox launcher and the AgentHarborFS interpose shim.
- `ah-win-image` — Windows PE-image inspection and launcher-stub resolution, so the sandbox launcher and its interpose shim make the same can-inject decision.
- `stackable-hooks` — Process-level interposition helpers with stackable hook dispatch (used by AgentHarborFS and the sandbox).

Privilege and egress brokers (cross-platform):

- `ah-sudo-broker` — **Lib + Bin** policy engine and broker for scoped, audited, on-the-fly sudo access for agents; its socket also carries domain (egress) requests — see `specs/Sandboxing/Sudo-Broker.md`.
- `ah-egress-broker` — Sandbox-aware wiring for human-approved dynamic network-domain (egress) grants: applies an approved grant to the in-netns filtering resolver and implements the `ah agent request-domain` client — see `specs/Sandboxing/Egress-Broker.md`.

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
- `ah-m15-substrate` — **Lib + Bin** M15 Tart + Incus local substrate harness: one portable Incus-container API for macOS (via a Tart Linux guest) and Linux CI.
- `ah-source-snapshot` — Hardened, bounded Git source-state snapshots (fresh checkout of `HEAD` + index state, never the host's Git directory) for isolated execution such as `test-in-vm` and image builds.
- `ah-vm-computer-use` — **Lib + Bin** VM-powered Computer Use: a minimal RFB 3.8 / VNC client capturing a guest framebuffer (Tart `--vnc-experimental`), plus a CLI for screenshot, OCR, click, type, and key verbs.

#### 11. Devcontainer + container runtime

- `ah-container-runtime` — Shared container-runtime abstraction (Docker/Podman/Incus) reused by sandboxes, devcontainers, and harnesses; Incus proxy devices for port forwarding.
- `ah-devcontainer` — Devcontainer lifecycle manager.

#### 12. Identity, vault, credentials, authenticator

- `ah-identity-provider` — `IdentityProvider` trait + implementations: `spiffe_provider`, `vault_provider`, `exec_provider`, with `rotation` support — SC20.
- `ah-credentials` — Library-first multi-account credential storage (registry, secure file layout, validation, rotation, health, selection).
- `ah-credentials-tests` — Shared fixtures + mock-agent harnesses for credentials integration tests.
- `ah-cred-test-server` — **Lib + Bin** hermetic mock credential-provider server (password, TOTP, WebAuthn, OAuth, email-link login pages + token minting) and live-account secret plumbing for the Credential-Automation test harness (M0).
- `ah-vault` — Local single-user vault (UMK lifecycle, identity keypairs, sealed credentials, in-memory unlock cache).
- `ah-vault-crypto` — Pure, I/O-free crypto foundation (envelope encryption, key-committing AEAD, X25519/Ed25519, Argon2id 2SKD, HKDF, Shamir).
- `ah-vault-sync-client` — M4 vault-sync client (push/pull encrypted objects to the platform blind relay, last-writer-wins, SSE invalidation).
- `ah-authenticator` — M10 `AuthenticatorService` trait + Human-attention, TOTP (RFC 6238), WebAuthn implementations; mandatory audit on every 2FA-secret decryption.
- `ah-automation-pacing` — Human-cadence sampling primitives (typing, idle send-windows) for `ah browser`, `ah desktop`, and AMPA adapters.

#### 13. Bootstrap + enrollment (SC2 / SC20 / M15 stack)

- `ah-enroll-config` — Enrollment registry (`$STATE/agent-harbor/enrollment-daemon/enrollments.toml`).
- `ah-executor-control-proto` — Executor-resident pull-RPC protocol carried over the enrollment QUIC channel (M15).
- `ah-execution-profiles` — Shared execution profiles (`specs/Execution-Profiles.md`): layered resolution with intersected grants, inline-launch normalization, child narrowing, immutable content-addressed revisions and the pure preview.
- `ah-executor-features` — Per-host feature probes for executor capability advertisement.
- `ah-device-id` — Stable per-host, per-user device identity for fleet membership (BLAKE3 over the OS machine id and user id, with a persisted random fallback), with a probe **Bin** `device_id_probe` — see `specs/Executor-Enrollment.md` §2.4.3.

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
- `ah-remote-session` — Client-side orchestrator for SSH remote sessions: connect, deploy and launch the remote-session daemon, and forward its sockets — see `specs/SSH-Remote-Sessions.md`.
- `ah-remote-session-daemon` — **Lib + Bin** daemon the remote host runs during `ah task --remote`, bundling an embedded AgentHarborFS service and a command-exec service.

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
- `ah-browser-detect` — Cross-platform browser installation and cookie-store discovery (executables, default browser, profiles, OSCrypt classification) for session acquisition.
- `ah-automation-sessions` — Session lifecycle primitives shared by `ah browser` and `ah desktop`: process-tree ancestor walk, on-disk entity registry, attach handoff, idle reaping — see `specs/Automation-Session-Lifecycle.md`.
- `bins/cloud-worker` — **Bin** browser-automation worker binary that consumes `cloud-automation-core` + `cloud-providers`.

#### 22. Test scaffolding and tooling

- `ah-test-scenarios` — Scenario model + loader for TUI tests.
- `ah-scenario-format` — Scenario-Format parser and playback utilities (shared across mock-server, mock-agent, recording-tests).
- `loop-driver-poc` — **Bin** rudimentary M0 agent-loop proof-of-concept.
- `cargo-test-catalog` — **Bin** cargo subcommand for building/managing a test catalog from Rust test metadata.
- `ci-skip-tracker` — Helper crate for tracking tests skipped in CI with reasons.
- `ah lint` — `ah-cli` subcommand for AH `.status.org`, `.plan.org`, and `.milestones.org` files.
- `ah-test-paths` — Resolves workspace build artifacts (sibling packages' binaries, cdylib shims) for integration tests that Cargo gives no `CARGO_BIN_EXE_<name>` for.
- `ah-test-process-tree` — Tears down every process an integration test started (its roots' process groups, their descendants by parent links, and every process carrying the test's environment marker, with the process groups those lead) on success, failure, panic and test-runner termination signals (Unix).
- `ah-test-private-daemon` — Gives an integration test's `ah` launches a local daemon of their own (pid file, sockets and database under the test's directory) and stops it on drop, by the pid it published, after checking that the process is the test's (its `AH_HOME`).
- `ah-mixed-version-check` — **Bin** implementation-independent mixed-version QUIC probe client run against an exact release executor-gateway artifact (links only public wire types).
- `ah-m0-hosted-cell-check` — **Bin** in-VM driver for the platform M0 minimal-hosted-cell multi-node NixOS test.
- `ah-m5-failover-check` — **Bin** Durable-Execution-State-and-HA M5 harness driving the real stores against a shared Postgres for the two-replica failover NixOS test.
- `ah-m8-faults-check` — **Bin** Durable-Execution-State-and-HA M8 fault-injection gate harness; each subcommand is one gate scenario against the real durable-HA machinery.
- `ah-m16-redteam-check` — **Lib + Bin** platform M16 hosted-cell harness and adversarial-agent penetration tests (attack-brief catalog per security guarantee; the binary is the in-VM driver).

#### 23. Third-Party Web Integration (TPWI) trust chain and egress

- `ah-credential-broker` — Out-of-TCB BYOS credential broker (TPWI M18): the credential never enters the agent's security context, and provider auth is injected at egress after destination validation; **Bin** `ah-credential-broker-isolation-probe`.
- `ah-mcp-egress` — MCP egress model (TPWI M16): every outbound third-party JSON-RPC frame is an egress sink, with structural egress isolation and the irreversible relay-boundary shielding scan.
- `ah-native-root` — Non-replaceable native root of trust (TPWI M23, `local_native_operator_private`): external measurement of the running artifact, transparency-log inclusion against a locally pinned checkpoint, and a pin/verifier policy store a deployment cannot rewrite.
- `ah-native-root-gate-probe` — **Bins** `ah-native-root-gate-probe` and `ah-native-root-launch-probe` proving that `ah-native-root`'s test-support fixture is absent from its default build (the library is deliberately empty).
- `ah-transparency-log` — RFC 6962 append-only Merkle transparency log with inclusion and consistency proofs, shared by the native root of trust (TPWI M23) and the platform SDK release path (TPWI M13).
- `ah-iwa-executor` — Verifiable-client browser executor (TPWI M24, `browser_iwa_operator_private`): Signed Web Bundle format and Ed25519 integrity block, `isolated-app://` origin derivation, content-addressed distribution, and the downgrade-resistance chain.

### Build, packaging, and bundled OS images

Production artifacts produced from this workspace:

- **Native CLI/daemon installs** — `packaging/nfpm/*.yaml` produces the `.deb`, `.rpm`, `.apk` and Arch packages: `agent-harbor` (the CLI and the Electron app) and its components `agent-harbor-fs` and `agent-harbor-ai-tools`. `packaging/homebrew/agent-harbor.rb.cask` is the Homebrew cask; the CLI-only formula is retired. `packaging/portable/ah-launcher` is the portable launcher. `install/` holds the script-based installers: the POSIX bundle's sources for Linux and macOS (`posix-entry.sh`, `install.sh`, `install-native.sh`, `lib/common.sh`), and `install.ps1` for Windows. <!-- IS-M11 RL1, approved by Zahary Karadjov on 2026-11-23 (bpp-answers-2026-11-23.md Part 6). --> `packaging/macos/com.agent-harbor.*.plist` are the launchd units for the production daemon. `packaging/systemd/` ships the Linux units. `packaging/linux/postinstall.sh` is the .deb/.rpm post-install hook.
- **Electron GUI** — `electron-app/` builds via `electron-builder.yml` to `.dmg`/`.pkg` (macOS), NSIS/MSI (Windows), and the AppImage (Linux; the Linux `.deb`/`.rpm`/`.apk`/Arch packages are nFPM's `agent-harbor`). Each bundle embeds the CLI tools (`cli/`) and the `ah-lib/` standard library as extra resources; the WebUI is served by the daemon that the bundled CLI starts.
- **macOS host app** — `apps/macos/AgentHarbor/` (Xcode project generated from `project.yml` by XcodeGen) builds a SwiftUI host app under `packaging/dmg/` (.dmg layout). The host app embeds `PlugIns/AgentHarborFSKitExtension.appex/` built from `adapters/macos/xcode/AgentHarborFSKitExtension/` and statically links `agentharborfs-fskit-unified`.
- **AgentHarborFS daemon + helpers** — `agentharborfs-daemon`, `agentharborfs-fuse`, `agentharborfs-fskit-host`, `agentharborfs-winfsp-host`, `ah-fs-snapshots-daemon` are packaged alongside the CLI install.
- **SC27 cloud-VM base images** — `packaging/sc27-base-images/{nixos,ubuntu}/` produce Tart vmpackages and OCI image families. The Ubuntu build (`Dockerfile`, `Makefile`, systemd units `agentharborfs-daemon.service`, `ah-bootstrap-from-carrier.service`, `ah-server-enrollment-agent.service`) is the source of the base images consumed by `ah-cloud-bootstrap` (BI1) and validated by `ah-image-credential-guard` (BI4). The NixOS variant is driven from `nix/sc27-base-images.nix`.
- **SC28 devcontainer base images** — `packaging/devcontainers/{nixos-base,ubuntu-base,nix-on-ubuntu-base,agents-base}/` produce reusable devcontainer images. Each ships its own `vm-recipe.toml`. The `agents-base` image adds AH-specific hooks under `hooks/` (`ah-emit-session-moment.sh`, `claude/`, `codex/`). Flake outputs in `nix/sc28-devcontainer-images.nix`.
- **AppImage** — the Linux AppImage is the Electron app's (see the Electron GUI bullet above); nothing in `packaging/` builds an AppImage. The CLI AppImage activation channel and its tests were retired on 2026-11-18.
- **NixOS modules** — `nix/nixos-modules/` exposes reusable modules (vm-recipes, test isolation, …) via the flake.
- **Emacs package** — `packaging/melpa/` for MELPA submission; `ide-plugins/emacs/` contains the package source, published to the `agent-harbor/agent-harbor.el` mirror that the recipe points at (see `ide-plugins/mirrors/`).
- **Deployment** — `deploy/docker/` (the PostgreSQL compose file) and `deploy/kubernetes/` for the production DB; `deploy/postgres/` for its configuration. `deploy/helm/agent-harbor` is unpublished and does not run ([Packaging.md § Discontinued: the Docker image](Packaging.md#discontinued-the-docker-image)).
  <!-- Amended for the end-user Docker image discontinuation (D1–D3), approved by Zahary Karadjov, 2026-11-21. -->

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
- **Packaging / install**: `tests/native-linux-package-upgrade`, `tests/nix-{darwin-switch,home-manager-switch,install-test,nixos-system-switch}`, `tests/portable-linux-upgrade`, `tests/package-activation-gate`, `tests/package-release-gate`, `tests/package-test-log-hygiene`.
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

- **WebUI process management** — reuses a running `ah webui` (found through its PID file and a health check) or spawns one from the bundled CLI, and terminates it on exit only if it spawned it. `ah webui` ensures the unified daemon is running; the daemon's REST server serves the WebUI assets embedded in the binary (`ah-rest-server`'s `webui_assets` module).
- **Browser automation** — Playwright-based automation for cloud agents (Codex, Claude, etc.).
- **Native OS integration** — system tray, notifications, global shortcuts, URL-scheme handling.
- **CLI bundling** — packages the complete AH CLI toolchain for unified installation.

Key architecture decisions:

- Electron + TypeScript (Node.js main process + optional renderer).
- Bundled Chromium for consistent browser automation via Playwright.
- Process management stays in TypeScript: `electron-app/src/main/ah-webui-subprocess.ts` manages the `ah webui` subprocess and replaces the deprecated `ah-gui-webui-manager` Rust addon (now removed).
- WebUI embedding: `BrowserWindow` loads the WebUI from the URL `ah webui` reports on `127.0.0.1`.
- See `docs/research/Electron-Packaging/` for the packaging research, including `Using-Electron-As-NodeJS.md` on reusing Electron's bundled Node.js runtime.

Layout (selected):

```text
electron-app/
├─ src/main/
│  ├─ index.ts, menu.ts, config.ts, build-info.ts
│  ├─ ah-webui-subprocess.ts   # Reuse-or-spawn manager for `ah webui`
│  ├─ tray.ts, tray-activity.ts, tray-feedback-feed.ts, tray-metrics-feed.ts
│  ├─ notifications.ts, protocol-handler.ts, shortcuts.ts
│  ├─ cli-symlink.ts, daemon-installer.ts, fskit-extension.ts, automation-rpc.ts
│  ├─ onboarding-wizard/       # First-run onboarding flow (main-process side)
│  └─ browser-automation/      # playwright-manager.ts, automation-shell.ts, adapters/{chatgpt,claude,gemini,grok,…}
├─ src/renderer/               # preload.ts + onboarding/ screens
├─ assets/                     # icon.{png,icns,ico,svg} + icons/ size set
├─ build-resources/            # electron-builder hooks, entitlements, installer scripts, bundled daemons
├─ package.json
└─ electron-builder.yml        # extraResources bundle the CLI (cli/) and the ah-lib/ standard library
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

### IDE plugins structure

`ide-plugins/` holds editor extensions. See `specs/Editor-Support/` for per-editor PRDs and the shared overview. `ide-plugins/mirrors/` holds the templates and documentation for publishing the Neovim and Emacs plugins to their own generated repositories (`agent-harbor/agent-harbor.nvim`, `agent-harbor/agent-harbor.el`), which is how a plugin manager or MELPA installs them without cloning this repository; `scripts/ide-publish-editor-mirrors.cjs` is the publisher and `nix/editor-plugins.nix` exposes both as flake packages. Architectural cross-reference: [`docs/Component-Architecture.md` §1.5](../docs/Component-Architecture.md) enumerates each extension's activation events, module layout, and AHR-event consumption.

- `ide-plugins/vscode/` — VS Code (and Cursor / Windsurf / VSCodium) extension. TypeScript; depends on `@agent-harbor/webui-shared`. Manifest `ide-plugins/vscode/package.json`, entry `ide-plugins/vscode/src/extension.ts`. Tested with WDIO + `wdio-vscode-service` because it is the only test platform that can step into VS Code's deeply nested webview iframes.
- `ide-plugins/emacs/` — GNU Emacs 29+ package (`agent-harbor.el` plus `agent-harbor-*.el` modules). Elisp; `agent-harbor-models.el` hand-mirrors the shared REST Task, Session, and Activity shapes (a generated replacement is planned). Distribution adapters at `ide-plugins/emacs/{doom,spacemacs}/`; tests at `ide-plugins/emacs/tests/`.
- `ide-plugins/nvim/` — Neovim 0.10+ plugin (Lua) with a Vim 9 fallback shim (Vimscript). Lua modules under `ide-plugins/nvim/lua/agent-harbor/`; Vim 9 entry stubs under `ide-plugins/nvim/{plugin,autoload}/agent_harbor.vim`; filetype detection at `ide-plugins/nvim/ftplugin/agent-harbor.lua`. `lua/agent-harbor/models.lua` hand-mirrors the shared REST schema from `js-libs/rest-client/` and `webui/shared/`.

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
- `open-hands-setup`
- `claude-code-setup` (+ `claude-code-session-start`, its SessionStart hook; see [docs/Claude-Code-Cloud-Setup.md](../docs/Claude-Code-Cloud-Setup.md))

They share setup logic through the `common-pre-setup`, `common-setup-env`, `common-agent-instructions`, `common-materialize-extras`, and `common-post-setup` scripts beside them. They are external helpers and may call into Rust binaries as migration proceeds. New provider scripts should also live at the repository root for consistency.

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
- `ah-schemas` — JSON-schema loading is provided by each consuming crate using `ah-rest-api-contract` or domain-specific validators; `specs/Schemas/` holds the runtime schema assets.
- `ah-gui-core` — deprecated; the Electron app handles process management directly via TypeScript.
- `ah-gui-webui-manager` — deprecated; replaced by `electron-app/src/main/ah-webui-subprocess.ts`.

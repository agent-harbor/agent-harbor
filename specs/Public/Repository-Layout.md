## Repository Layout (post‑Rust migration)

This document defines the ideal repository structure after the migration to Rust, aligning with CLI and sandbox specs in [CLI.md](CLI.md) and [Sandbox-Profiles.md](Sandbox-Profiles.md). It emphasizes library‑first design, thin binaries, strong testability, and clear platform boundaries, while temporarily preserving the existing Ruby implementation under `legacy/` and keeping current cloud setup scripts at their present paths.

### Principles

- Libraries first; binaries are thin entry points.
- Clear prefixes per domain: `ah-*` (application), `agentfs-*` (filesystem), `sandbox-*` (isolation).
- Cross‑platform adapters are minimal shims to a shared Rust core.
- Specs remain authoritative in `specs/`; runtime JSON schemas are vendored under `schemas/` for code to consume.
- Temporary coexistence: legacy Ruby kept intact under `legacy/` during transition.

### Top‑level layout

```text
agent-harbor/
├─ Cargo.toml                  # [workspace] with all crates
├─ rust-toolchain.toml         # pinned toolchain
├─ .cargo/config.toml          # linker/rpath, per-target cfgs
├─ Justfile
├─ flake.nix / flake.lock      # Nix dev shells and CI builds
├─ .devcontainer/              # Devcontainer definitions
├─ .github/workflows/          # CI: build, test, lint, package
├─ specs/                      # Product/spec documents (source of truth)
│  └─ Public/
├─ docs/                       # Developer docs (how-to, runbooks)
├─ scripts/                    # Small repo scripts (non-build)
├─ schemas/                    # JSON schemas used at runtime (mirrors specs/Public/Schemas)
│  └─ agentfs/
├─ tests/                      # Cross-crate integration & acceptance tests
│  ├─ integration/
│  │  └─ recording/              # `ah agent record` integration tests with Scenario-Format.md
│  ├─ acceptance/
│  ├─ fixtures/
│  ├─ agentfs-daemon-backstore-integration/ # Integration tests for agentfs-daemon backstore modes
│  ├─ fs-snapshots-test-harness/ # Smoke tests for snapshot providers (AgentFS, FSKit, git)
│  ├─ fskit/                     # FSKit extension integration tests (shell-based, macOS)
│  ├─ fleet-connectivity-harness-local/ # M3 local-process harness crate (test-only)
│  ├─ fleet-container-harness/          # M4 container harness tests (incus/docker) built atop ah-container-runtime
│  ├─ unified-e2e/                      # Unified E2E test exercising the full production pipeline with only the LLM mocked
│  ├─ ide-e2e/                          # Scenario-driven editor E2E tests (LlmMockServer is the only mock)
│  │  ├─ harness/                       # Rust crate: ScenarioHarness + EditorHost trait + shared page objects
│  │  ├─ emacs/                         # Rust crate: EmacsHost adapter + scenario tests (consumes harness)
│  │  ├─ vim/                           # Rust crate: NeovimHost + Vim9Host adapters + scenario tests (consumes harness)
│  │  └─ scenarios/                     # Cross-language scenario YAML files consumed by ide-e2e and by ide-plugins/vscode/test/wdio/
│  └─ tools/                     # Testing and debugging utilities
│     ├─ inspect_ahr.rs          # Tool for inspecting .ahr recording files
│     └─ mock-agent-acp/         # ACP mock-agent scenarios + runner script for stdio client checks
├─ examples/                   # Small runnable examples per subsystem
├─ electron-app/               # Electron GUI application (cross-platform)
│  ├─ package.json             # Node.js dependencies and scripts
│  ├─ electron-builder.yml     # Packaging configuration for all platforms
│  ├─ src/
│  │  ├─ main/                 # Electron main process (Node.js)
│  │  │  ├─ index.ts           # Main process entry point
│  │  │  ├─ window-manager.ts  # Window lifecycle management
│  │  │  ├─ webui-manager.ts   # WebUI process management (spawns via ELECTRON_RUN_AS_NODE)
│  │  │  ├─ tray-manager.ts    # System tray integration
│  │  │  ├─ notification-manager.ts # Native notifications
│  │  │  ├─ protocol-handler.ts # agent-harbor:// URL scheme
│  │  │  ├─ shortcut-manager.ts # Global keyboard shortcuts
│  │  │  ├─ browser-automation/ # Browser automation subsystem
│  │  │  │  ├─ profile-manager.ts   # Agent browser profile management
│  │  │  │  ├─ playwright-manager.ts # Playwright integration
│  │  │  │  ├─ codex-automation.ts  # Codex browser automation
│  │  │  │  └─ selectors.ts         # UI selectors for automation
│  │  │  └─ ipc-handlers.ts    # IPC API for renderer processes
│  │  └─ renderer/             # Electron renderer process (optional, WebUI handles most UI)
│  │     └─ preload.ts         # Preload script for secure IPC
│  ├─ assets/                  # Application icons and resources
│  │  ├─ icon.png / icon.icns / icon.ico
│  │  ├─ tray-icon-Template.png    # macOS menu bar icon
│  │  └─ tray-icon.png             # Windows/Linux tray icon
│  └─ resources/               # Bundled resources (packed by electron-builder)
│     ├─ webui/                # WebUI server files (runs via ELECTRON_RUN_AS_NODE=1)
│     │  └─ server.js          # SolidStart server entry point (built from webui/app/)
│     └─ cli/                  # Bundled CLI tools (from Rust workspace)
├─ apps/                       # Platform-specific application bundles
│  └─ macos/
│     └─ AgentHarbor/              # Native macOS app for system extension hosting
│        ├─ AgentHarbor.xcodeproj/ # Xcode project for native host app
│        ├─ AgentHarbor/           # Host app source (SwiftUI/AppKit)
│        │  ├─ AppDelegate.swift
│        │  ├─ MainMenu.xib
│        │  └─ Info.plist
│        └─ PlugIns/                  # Embedded system extensions (PlugIns/)
│           └─ AgentFSKitExtension.appex/ # FSKit filesystem extension bundle
├─ adapters/
│  └─ macos/
│     └─ xcode/
│        ├─ AgentFSKitExtension/      # FSKit filesystem extension source code
│        │  ├─ AgentFSKitExtension/   # Extension source files
│        │  │  ├─ AgentFsUnary.swift
│        │  │  ├─ AgentFsVolume.swift
│        │  │  ├─ AgentFsItem.swift
│        │  │  └─ Constants.swift
│        │  ├─ Package.swift          # Swift Package Manager configuration
│        │  └─ build.sh               # Build script for Rust FFI integration
│        └─ (legacy Swift package artifacts and build scripts)
├─ webui/                      # WebUI and related JavaScript/Node.js projects
│  ├─ app/                     # Main SolidStart WebUI
│  ├─ mock-server/             # Mock REST API server for development/testing
│  ├─ e2e-tests/               # Playwright E2E test suite
│  └─ shared/                  # Shared frontend package — TypeScript ViewModels, services, components, and types consumed by the WebUI app, the Electron app's bundled WebUI, and the IDE plugins under ide-plugins/. Published as the yarn workspace package @agent-harbor/webui-shared.
├─ ide-plugins/                # Editor / IDE extensions surfacing agent-harbor inside the user's editor
│  ├─ shared/                  # Tooling shared across IDE plugins (codegen, viewmodel sidecar)
│  │  ├─ codegen/              # TypeScript schema → Elisp cl-defstruct / Lua tables generator
│  │  └─ viewmodel-sidecar/    # Node/Bun runtime hosting editor-specific TS ViewModels for Emacs/Vim
│  ├─ vscode/                  # VS Code / Cursor / Windsurf / VSCodium extension (TypeScript)
│  │  ├─ package.json          # Extension manifest + dependencies
│  │  ├─ vite.config.extension.ts  # Vite config for the extension-host bundle (node20, cjs)
│  │  ├─ vite.config.webview.ts    # Vite config for the webview bundle (browser, esm, SolidJS)
│  │  ├─ src/
│  │  │  ├─ extension.ts       # Extension host entry; activation; daemon discovery
│  │  │  ├─ webview/           # SolidJS app rendered into the sidebar webview (imports @agent-harbor/webui-shared)
│  │  │  ├─ viewmodel/         # VS Code-specific ViewModels (e.g. WorkspaceFoldersVM, SidebarSurfaceVM)
│  │  │  ├─ daemon-client.ts   # REST + SSE bridges proxied through the extension host
│  │  │  └─ ...
│  │  └─ test/wdio/            # WDIO + wdio-vscode-service test suite (page objects, specs)
│  ├─ emacs/                   # GNU Emacs 29+ package
│  │  ├─ agent-harbor.el       # Entry point + autoloads
│  │  ├─ agent-harbor-*.el     # Module files (daemon, rest, sse, sidebar, timeline, …)
│  │  ├─ viewmodel-src/        # TypeScript source for Emacs-specific ViewModels (vitest-tested)
│  │  └─ src-generated/        # cl-defstructs emitted by ide-plugins/shared/codegen
│  └─ vim/                     # Neovim 0.10+ (primary) and Vim 9 (best-effort) plugin
│     ├─ lua/agent-harbor/     # Lua module tree
│     ├─ plugin/agent-harbor.lua  # Commands + default keymaps
│     ├─ ftplugin/             # agent-harbor / agent-harbor-reply filetypes
│     ├─ autoload/agent_harbor.vim # Vim 9 shim (reduced feature set)
│     ├─ viewmodel-src/        # TypeScript source for Vim-specific ViewModels (vitest-tested)
│     └─ lua-generated/        # Lua tables emitted by ide-plugins/shared/codegen
├─ bins/                       # Packaging assets/manifests per final binary
│  ├─ ah/                      # CLI packaging, completions, manpages
│  ├─ agentfs-fuse/            # FUSE host packaging (Linux/macOS dev)
│  ├─ agentfs-winfsp/          # WinFsp host packaging (Windows)
│  └─ sbx-helper/              # Sandbox helper packaging
├─ crates/                     # All Rust crates
│  ├─ ah-cli/                  # Bin: `ah` (Clap subcommands; TUI glue, logging integration)
│  ├─ ah-tui/                  # TUI widgets/flows (Ratatui)
│  ├─ tui-testing/             # TUI testing framework with ZeroMQ IPC
│  ├─ ah-core/                 # Task/session lifecycle orchestration
│  ├─ ah-domain-types/         # Shared domain types (CLI args, task states, enums)
│  ├─ ah-logging/              # Centralized logging utilities with format selection and platform paths
│  ├─ ah-mux-core/             # Low-level, AH-agnostic multiplexer trait + shared types
│  ├─ ah-mux/                  # Monolith crate: AH adapter + all backends as feature-gated modules
│  ├─ config-core/             # Generic config engine (schema/validation/merging)
│  ├─ ah-config-types/         # Distributed strongly-typed config structs
│  ├─ ah-state/                # Local state (SQLite models, migrations)
│  ├─ ah-repo/                 # VCS operations (Git/Hg/Bzr/Fossil)
│  ├─ ah-rest-api-contract/    # Schema types, input validation, etc (shared between mock servers and production server)
│  ├─ ah-rest-client/          # Client for remote REST mode
│  ├─ ah-rest-server/          # Agent Harbor REST service (lib + mock_server binary)
│  ├─ ah-scenario-format/      # Scenario-Format.md parser and playback utilities
│  ├─ mock-agent/              # Scenario-driven ACP mock agent (library + binary + SDK example)
│  ├─ ah-connectivity/         # SSH, relays, followers, rendezvous
│  ├─ ah-notify/               # Cross-platform notifications
│  ├─ ah-fleet/                # Multi-OS fleet orchestration primitives
│  ├─ ah-workflows/            # Workflow expansion engine (`/cmd`, dynamic instructions)
│  ├─ ah-schemas/              # Load/validate JSON schemas (e.g., AgentFS control)
│  ├─ ah-container-runtime/    # Shared container runtime abstraction (docker/podman/incus) for sandboxes/devcontainers/harnesses
│  ├─ agentfs-core/            # Core FS: VFS, CoW, snapshots/branches, locks, xattrs/ADS
│  ├─ agentfs-proto/           # Control plane types + validators
│  ├─ agentfs-client/          # High-level daemon client (handshake/config + control RPCs)
│  ├─ agentfs-daemon/          # Bin: agentfs-daemon (socket-based backend server)
│  ├─ agentfs-fuse/            # Lib: FUSE filesystem implementation
│  ├─ agentfs-fuse-host/       # Bin: libfuse host → `agentfs-core`
│  ├─ agentfs-fuse-stress/     # Bin: FUSE stress test tool
│  ├─ agentfs-winfsp-host/     # Bin: WinFsp host → `agentfs-core`
│  ├─ agentfs-ffi/             # C ABI (FFI) for FSKit/Swift bridging
│  ├─ agentfs-fskit-sys/       # Lib: Raw FSKit FFI bindings (macOS)
│  ├─ agentfs-fskit-bridge/    # Lib: Swift↔Rust bridge for FSKit extension
│  ├─ agentfs-fskit-host/      # Bin: FSKit filesystem host (macOS)
│  ├─ agentfs-fskit-unified/   # Lib: Unified FSKit library (static lib for Swift linking)
│  ├─ agentfs-backstore-macos/ # Lib: macOS backstore (APFS snapshots, reflink) → `agentfs-core`
│  ├─ agentfs-interpose-shim/  # Lib: DYLD_INSERT_LIBRARIES interpose shim for syscall capture
│  ├─ agentfs-control-cli/     # Bin: CLI for AgentFS control plane operations
│  ├─ agentfs-test-helper/     # Lib: Shared test utilities for AgentFS tests
│  ├─ agentfs/                 # Lib: High-level client with transport abstraction (interpose/FUSE/FSKit)
│  ├─ agentfs-e2e-tests/       # Lib/bin: Filesystem-agnostic e2e tests for all transports (interpose, FUSE, FSKit, WinFsp)
│  ├─ agentfs-concurrency-stress-tests/ # Lib: Concurrency stress tests for AgentFS core
│  ├─ sandbox-core/            # Namespaces/lifecycle/exec
│  ├─ sandbox-fs/              # Mount planning (RO seal, overlays)
│  ├─ sandbox-seccomp/         # Dynamic read allow-list (seccomp notify)
│  ├─ sandbox-cgroups/         # cgroup v2 limits + metrics
│  ├─ sandbox-net/             # Loopback/slirp/veth; nftables glue
│  ├─ sandbox-proto/           # Helper⇄supervisor protocol types
│  ├─ sbx-helper/              # Bin: PID 1 inside sandbox; composes sandbox-* crates
│  ├─ ah-command-trace-shim/   # Lib: Cross-platform interpose shim for command capture (DYLD/LD_PRELOAD)
│  ├─ ah-command-trace-proto/  # Lib: SSZ protocol types for shim↔recorder communication
│  ├─ ah-command-trace-server/ # Lib: Tokio-based server for command trace protocol
│  ├─ ah-command-trace-e2e-tests/ # Lib/bin: End-to-end tests for shim injection (prevents cargo test contamination)
│  ├─ ah-recorder/             # Bin/lib: `ah agent record` implementation
│  │  ├─ src/format.rs         # .ahr file format with Brotli compression and record serialization
│  │  ├─ src/viewer.rs         # Ratatui viewer rendering from vt100 model
│  │  ├─ src/ipc.rs            # IPC server for instruction injection with SSZ marshaling
│  │  └─ src/lib.rs            # Core recording functionality (PTY capture, vt100 parsing)
│  ├─ ah-snapshot-service/     # Lib: shared snapshot orchestration (provider selection + recorder IPC) reused by CLI/REST/ACP
│  ├─ ah-gui-webui-manager/    # Lib: WebUI process lifecycle management (native addon)
│  ├─ semantic-search/         # Lib: project-agnostic hybrid BM25+vector search (SQLite FTS5 + sqlite-vec, RRF, embeddings)
│  ├─ ah-doc-index/            # Lib: AH-specific document indexing (spec/status parsers, heading-aware chunking, cross-ref graph)
│  ├─ ah-audio/                # Lib: shared audio processing (ASR, domain error correction, TTS, VAD)
│  └─ platform-helpers/        # Per-OS helpers (paths, perms, names)
├─ legacy/                     # Temporary home for the Ruby implementation
│  └─ ruby/
│     ├─ bin/                  # existing Ruby entrypoints (kept intact)
│     ├─ lib/
│     ├─ test/
│     ├─ Gemfile / *.gemspec
│     └─ README.md
├─ bin/                        # Thin wrappers/launchers (may exec Rust bins)
└─ (root scripts preserved; see below)
```

### Electron GUI Application Architecture

The `electron-app/` directory contains the **Agent Harbor GUI** - a cross-platform Electron application that provides the primary graphical interface for Agent Harbor on macOS, Windows, and Linux. This GUI embeds the WebUI, manages browser automation for cloud agents, and provides native OS integrations.

#### GUI Responsibilities

- **WebUI Process Management**: Launches and monitors the `ah webui` process
  - **Key Optimization**: WebUI server runs via Electron's bundled Node.js using `ELECTRON_RUN_AS_NODE=1`
  - Eliminates need for separate Node.js installation (~50-80MB saved)
- **Browser Automation**: Provides Playwright-based automation for cloud agents (Codex, Claude, etc.)
- **Native OS Integration**: System tray, notifications, global shortcuts, URL scheme handling
- **CLI Bundling**: Packages complete AH CLI toolchain for unified installation

#### Key Architecture Decisions

- **Electron + TypeScript**: Cross-platform GUI framework with Node.js main process
- **Bundled Chromium**: Provides consistent browser automation environment via Playwright
- **Rust Native Addons**: Process management and core logic via N-API/neon-bindings
- **WebUI Embedding**: BrowserWindow loads WebUI from `http://localhost:PORT`
- **Node.js Runtime Reuse**: WebUI server executes via `ELECTRON_RUN_AS_NODE=1` environment variable
  - See [Using-Electron-As-NodeJS.md](../../specs/Research/Electron-Packaging/Using-Electron-As-NodeJS.md) for implementation details

### macOS System Extension Host Application Architecture

The `apps/macos/AgentHarbor/` directory contains a separate **native macOS host application** required by Apple for system extension registration. This is distinct from the Electron GUI and serves a specific macOS-only purpose.

#### Host App Responsibilities (macOS-specific)

- **Extension Hosting**: Contains and manages system extensions (AgentFSKitExtension)
- **Extension Registration**: Handles PlugInKit registration with macOS System Extensions framework
- **Lifecycle Management**: Manages extension loading, unloading, and system approval workflows
- **Minimal UI**: Provides basic UI for extension status monitoring and approval

#### Relationship to Electron GUI

- **Separate Applications**: Host app and Electron GUI are independent macOS applications
- **Distinct Purposes**: Host app for system extensions only; Electron GUI for main user interface
- **Optional IPC**: Electron GUI can communicate with system extension via IPC when needed
- **Distribution**: Can be bundled together or distributed separately

#### Extension Architecture

- **AgentFSKitExtension**: FSKit-based filesystem extension for user-space AgentFS implementation
- **Extension Sources**: Extension source code is developed in `adapters/macos/xcode/AgentFSKitExtension/`
- **Built Extensions**: Compiled extensions are embedded in the host app's `PlugIns/` directory
- **Future Extensions**: Additional system extensions (network filters, device drivers, etc.) will follow the same pattern

#### Build and Distribution

- Built as a standard macOS application bundle with embedded appex (extension) bundles
- Requires code signing and notarization for system extension approval
- Distributed as a single `.app` bundle containing all extensions
- Uses universal binaries for Intel + Apple Silicon compatibility

### Crate mapping (selected)

- CLI/TUI: `ah-cli`, `ah-tui`, `tui-testing`, `ah-core`, `ah-domain-types`, `ah-logging`, `config-core`, `ah-config-types`, `ah-state`, `ah-repo`, `ah-workflows`, `ah-rest-client`, `ah-rest-server`, `ah-scenario-format`, `ah-notify`, `ah-fleet`, `ah-agents`, `ah-agent-claude`, `ah-agent-codex`, `ah-schemas`.
- Testing Tools: `cargo-test-catalog` (cargo subcommand for building and managing test catalogs from Rust test metadata), `ah-milestone-lint` (linter for `.milestones.org` files). The `ah lint` CLI command dispatches to format-specific linter crates via `ah-core`.
- GUI (Electron native addons): `ah-gui-webui-manager`. (`ah-gui-core` deprecated)
- AgentFS: `agentfs` (high-level client with transport abstraction), `agentfs-core`, `agentfs-proto`, `agentfs-client`, `agentfs-daemon`, `agentfs-fuse`, `agentfs-fuse-host`, `agentfs-fuse-stress`, `agentfs-winfsp-host`, `agentfs-ffi`, `agentfs-fskit-sys`, `agentfs-fskit-bridge`, `agentfs-fskit-host`, `agentfs-fskit-unified`, `agentfs-backstore-macos`, `agentfs-interpose-shim`, `agentfs-control-cli`, `agentfs-test-helper`, `agentfs-e2e-tests` (filesystem-agnostic integration tests for all transports), `agentfs-concurrency-stress-tests`.
- Sandbox (Local profile): `sandbox-core`, `sandbox-fs`, `sandbox-seccomp`, `sandbox-cgroups`, `sandbox-net`, `sandbox-proto`, `sbx-helper`.
- Command Trace (R9): `ah-command-trace-shim`, `ah-command-trace-proto`, `ah-command-trace-server`, `ah-command-trace-e2e-tests`.
- Search & Knowledge: `semantic-search` (project-agnostic hybrid BM25+vector search), `ah-doc-index` (AH-specific spec/doc indexing, cross-reference graph). Agent Memory is a module in `ah-core`.
- Audio: `ah-audio` (transcription, domain error correction, TTS, VAD — shared across TUI, WebUI, Electron, IDE plugins, and communication channels).
- IDE-plugin testing (Rust, test-only, under `tests/ide-e2e/`): `harness` (ScenarioHarness wrapping daemon + LlmMockServer + executors; `EditorHost` trait; shared vt100 page objects for the agent-harbor sidebar that's rendered byte-identical in Emacs and Vim), `emacs` (consumes harness; `EmacsHost` adapter), `vim` (consumes harness; `NeovimHost` + `Vim9Host` adapters).

### Electron GUI structure

- `electron-app/` — Cross-platform Electron GUI application
  - `src/main/` — Main process (Node.js): window management, WebUI process lifecycle, browser automation, native OS integrations
  - `src/renderer/` — Renderer process: preload scripts for secure IPC
  - `assets/` — Application icons and tray icons
  - `resources/webui/` — WebUI server files (executed via `ELECTRON_RUN_AS_NODE=1`)
    - **Key Optimization**: Reuses Electron's bundled Node.js runtime
    - Eliminates need for separate Node.js installation (~50-80MB saved)
  - `resources/cli/` — Bundled CLI binaries from Rust workspace
  - `package.json` — Node.js dependencies (Electron, Playwright, electron-builder)
  - `electron-builder.yml` — Packaging configuration for .pkg, MSI, .deb, .rpm, AppImage

### WebUI structure

- `webui/app/` — Main SolidJS application with server-side rendering support through SolidStart
- `webui/mock-server/` — Legacy TypeScript mock REST API server (deprecated in favor of Rust mock_server binary)
- `webui/e2e-tests/` — Playwright E2E test suite with pre-scripted scenarios controlling both mock server and UI interactions
- `webui/shared/` — Shared frontend package — ViewModels, services, components, and types. Published as the yarn workspace `@agent-harbor/webui-shared` and consumed by:
  - `webui/app/` — the SolidStart WebUI (original consumer)
  - `electron-app/` — transitively, via the bundled WebUI server (`resources/webui/`)
  - `ide-plugins/vscode/` — the VS Code extension's webview imports SolidJS components and ViewModels directly
  - `ide-plugins/emacs/viewmodel-src/` and `ide-plugins/vim/viewmodel-src/` — depend on the shared package's ViewModel interfaces and reusable test fixtures; their editor-specific ViewModels are TypeScript that is then codegen'd to Elisp / Lua for the editor runtime

  Refactoring history: this directory originally hosted only WebUI-internal helpers; with the introduction of editor extensions it became the canonical home for the cross-frontend ViewModel layer.

### IDE plugins structure

The `ide-plugins/` top-level directory holds editor extensions that surface agent-harbor inside the user's editor. See `specs/Public/Editor-Support/` for the per-editor PRDs and the shared overview.

- `ide-plugins/shared/codegen/` — TypeScript schemas in `webui/shared/` plus editor-specific ViewModels under `ide-plugins/{emacs,vim}/viewmodel-src/` are compiled by this tool into Elisp `cl-defstruct`s and Lua tables, which land in each plugin's `src-generated/` / `lua-generated/` directory.
- `ide-plugins/shared/viewmodel-sidecar/` — Node/Bun runtime that hosts editor-specific ViewModel _behaviour_ (not just schemas) for Emacs and Vim, exposed over JSON-RPC. Vim/Emacs runtime calls into it for non-hot-path logic; hand-ported equivalents validate against the TS reference for hot paths.
- `ide-plugins/vscode/` — VS Code (and Cursor / Windsurf / VSCodium) extension. TypeScript; depends on `@agent-harbor/webui-shared` for ViewModels, services, and SolidJS components rendered into the sidebar webview. Tested with [WDIO](https://webdriver.io/) + `wdio-vscode-service` because that is the only test platform that can step into VS Code's deeply nested webview iframes.
- `ide-plugins/emacs/` — GNU Emacs 29+ package (`agent-harbor.el`). Elisp; consumes generated `cl-defstruct`s and the viewmodel sidecar.
- `ide-plugins/vim/` — Neovim 0.10+ plugin with a Vim 9 fallback shim. Lua + Vimscript; consumes generated Lua tables and the viewmodel sidecar.

Tests live separately under `tests/ide-e2e/` (Rust crates that drive the editors externally via PTY for terminal editors and via the daemon harness for all three). The bulk of test logic is _scenario-driven_ — `LlmMockServer` plus a YAML scenario file is the only mocked component; the rest of the system (`ah webui` daemon, loop driver, AgentFS branches, fleet executors, communication channels) runs end-to-end exactly as in production. This mirrors the pattern established by `tests/unified-e2e/`.

### Multiplexer crates structure

We use the [subcrates design pattern](Subcrates-Pattern.md) with a **monolith + facades strategy** to reduce compile times while preserving optional tiny crates:

- `ah-mux-core` — low‑level AH‑agnostic trait and shared types (no OS bindings).
- `ah-mux` (monolith) — contains the high‑level AH adapter and all concrete backends as modules gated by cargo features (e.g., `tmux`, `wezterm`, `kitty`, `iterm2`, `tilix`, `winterm`, `vim`, `emacs`). Only requested features are compiled.
- Optional facade crates (tiny re‑exports) to keep per‑backend packages when desired:
  - `ah-mux-tmux` depends on `ah-mux` with `features=["tmux"]` and `default-features=false`, then `pub use ah_mux::tmux::*;`
  - Same for `ah-mux-wezterm`, `ah-mux-kitty`, …

Usage

- Apps can depend directly on `ah-mux` and request the union of backends they need, compiling the monolith once.
- Or depend on multiple facades; cargo feature unification compiles `ah-mux` once with the union of features.

Why this helps

- One heavy compilation unit: all codegen happens in `ah-mux` once, even if multiple backends are used together.
- Keep or publish tiny crates: facades compile in milliseconds and maintain package boundaries.
- Flexible consumption: choose single‑dep monolith or per‑backend facades without N× compile cost.

Gotchas

- Visibility changes: code moved under `ah-mux` modules; adjust `pub(crate)`/paths accordingly.
- Proc‑macro crates cannot be merged; not applicable here.
- Tests/examples may need to move into `ah-mux/tests/` or remain in facades if they rely on crate boundaries.

Extra compile‑time wins

- Unify dependency versions/features across the workspace (consider a workspace‑hack crate).
- Use sccache/`RUSTC_WRAPPER` and check `CARGO_BUILD_TIMINGS` to validate improvements.

See [CLI.md](CLI.md) for command surface and [Sandbox-Profiles.md](Sandbox-Profiles.md) for isolation profiles and behavior.

### Cloud setup scripts (paths preserved)

The following existing setup scripts remain at the repository root to preserve current tooling and docs:

- `codex-setup`
- `copilot-setup`
- `jules-setup`
- `goose-setup`

Notes:

- These scripts are considered external helpers and may call into Rust binaries as migration proceeds.
- Additional provider scripts (if added later) should also live at the repository root for consistency.

### Legacy Ruby

- All current Ruby code is retained under `legacy/ruby/` without restructuring to minimize churn during migration.
- Existing Ruby `bin/` entrypoints are duplicated here; top‑level `bin/` may be thin shims that exec Rust `ah` as features roll over.
- Tests continue to run under `legacy/ruby/test/` until replaced by Rust acceptance tests under `tests/`.

### Testing and CI

- Unit tests live within each crate; cross‑crate tests in `tests/` mirror acceptance plans in AgentFS and CLI specs.
- CI fans out per crate (build/test/lint) and runs privileged lanes only where necessary (FUSE/WinFsp/FSKit).

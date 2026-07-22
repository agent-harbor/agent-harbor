# Configuration Keys Inventory

This document contains a comprehensive inventory of all configuration keys mentioned across Agent Harbor specifications, organized by subsystem/crate based on Repository-Layout.md.

## Inventory Methodology

- Systematically scanned all spec files in `specs/Public/` directory
- Extracted keys from Configuration.md, CLI.md command options, JSON schema definitions, and other relevant specs
- Mapped keys to subsystems based on Repository-Layout.md crate responsibilities
- Identified primary crate ownership for each configuration subsystem
- Included source file references for each configuration key

## Configuration Keys by Subsystem

### 1. Startup Configuration (ah-cli crate)

**Primary Crate**: `ah-cli` (early startup decisions)

Configuration keys:

- `ui` (string: "tui"|"webui") - Default UI to launch (consulted before UI initialization)
  - **Sources**: Configuration.md (lines 35, 67, 163), CLI.md (lines 65, 127, 372), Handling-AH-URL-Scheme.md (line 314)
- `remote-server` (string) - Remote server name/URL (determines local vs remote mode)
  - **Sources**: Configuration.md (lines 72, 123, 161), CLI.md (lines 67, 88, 372)

**Subsystem Config Type**: `StartupConfig`

### 2. UI/Interface Configuration (ah-tui crate)

**Primary Crate**: `ah-tui` (TUI-specific config)

Configuration keys:

- `multiplexer` (string: "tmux"|"zellij"|"screen") - Terminal multiplexer
  - **Sources**: Configuration.md (lines 197, 199), CLI.md (line 70)
- `editor` (string) - Default editor command
  - **Sources**: Configuration.md (line 199)
- `tui-font-style` (string: "nerdfont"|"unicode"|"ascii") - TUI symbol style
  - **Sources**: Configuration.md (line 73), TUI-PRD.md (line 100)
- `tui-font` (string) - TUI font name
  - **Sources**: Configuration.md (line 74)

**Subsystem Config Type**: `TuiConfig`

### 3. Repository/Project Configuration (ah-cli crate)

**Primary Crate**: `ah-cli` (repo initialization behavior)

Configuration keys:

- `repo.supported-agents` (string|"all"|array) - Supported agent types
  - **Sources**: Configuration.md (lines 212, 224)
- `repo.init.vcs` (string: "git"|"hg"|"bzr"|"fossil") - Version control system
  - **Sources**: Configuration.md (line 215)
- `repo.init.devenv` (string: "nix"|"spack"|"bazel"|"none"|"no"|"custom") - Development environment
  - **Sources**: Configuration.md (line 216)
- `repo.init.devcontainer` (boolean) - Enable devcontainer
  - **Sources**: Configuration.md (line 217)
- `repo.init.direnv` (boolean) - Enable direnv
  - **Sources**: Configuration.md (line 218)
- `repo.init.task-runner` (string: "just"|"make") - Task runner tool
  - **Sources**: Configuration.md (line 219)

**Subsystem Config Type**: `RepoInitConfig`

### 3. Browser Automation Configuration (ah-cli with browser automation)

**Primary Crate**: `ah-cli` (integrates browser automation features)

Configuration keys:

- `browser-automation` (boolean) - Enable/disable browser automation
  - **Sources**: Configuration.md (lines 68, 204), CLI.md (lines 115, 449, 1290, 1734, 1743)
- `browser-profile` (string) - Browser profile name
  - **Sources**: Configuration.md (lines 69, 205), CLI.md (line 116)
- `chatgpt-username` (string) - ChatGPT username for profile discovery
  - **Sources**: Configuration.md (lines 70, 206), CLI.md (line 117)
- `codex-workspace` (string) - Codex workspace identifier
  - **Sources**: Configuration.md (lines 71, 209), CLI.md (lines 118, 170)

**Subsystem Config Type**: `BrowserAutomationConfig`

### 4. Filesystem/Sandbox Configuration (agentfs-_, sandbox-_ crates)

**Primary Crates**: `agentfs-core`, `sandbox-core`

Configuration keys:

- `fs-snapshots` (string: "auto"|"zfs"|"btrfs"|"agentfs"|"git"|"disable") - Filesystem snapshot provider
  - **Sources**: Configuration.md (lines 172, 183), CLI.md (line 77)
- `working-copy` (string: "auto"|"cow-overlay"|"worktree"|"in-place") - Working copy strategy
  - **Sources**: Configuration.md (lines 173, 184), CLI.md (line 78)

**Subsystem Config Types**: `FsSnapshotsConfig`, `SandboxConfig`

### 4a. Sudo Broker Configuration (ah-sudo-broker, ah-cli crates)

**Primary Crates**: `ah-sudo-broker`, `ah-cli`

Configuration keys (under the `[sudo]` section):

- `sudo.allow-dynamic` (bool) - Permit runtime `ah agent request-sudo` requests; arms the broker.
  - **CLI**: `--allow-dynamic-sudo` · **Env**: `AH_SUDO_ALLOW_DYNAMIC`
  - **Sources**: Sudo-Broker.md ("Configuration", "Agent-facing interface")
- `sudo.allowed-commands` (string) - Comma-separated glob allowlist of pre-approved privileged commands; a non-empty value arms the broker.
  - **CLI**: `--allowed-sudo-commands <pats>` · **Env**: `AH_SUDO_ALLOWED_COMMANDS`
  - **Sources**: Sudo-Broker.md ("Configuration", "Agent-facing interface")
- `sudo.run-as` (string, default "root") - Default elevation identity for approved commands.
  - **CLI**: `--sudo-run-as <user>` · **Env**: `AH_SUDO_RUN_AS`
  - **Sources**: Sudo-Broker.md ("Configuration", "Agent-facing interface")
- `sudo.use-daemon` (bool, default true) - Use the privileged-daemon backend when available; `--no-sudo-daemon` forces the `sudo -v` backend.
  - **CLI**: `--no-sudo-daemon` (sets false) · **Env**: `AH_SUDO_USE_DAEMON`
  - **Sources**: Sudo-Broker.md ("Configuration", "Agent-facing interface")
- `sudo.keepalive-secs` (int, default 60) - Keepalive interval for the fallback `sudo -n -v` backend.
  - **Env**: `AH_SUDO_KEEPALIVE_SECS`
  - **Sources**: Sudo-Broker.md ("Configuration")

Precedence: CLI flags > env vars > config file (system/user/repo/...). Either
`allow-dynamic` or a non-empty `allowed-commands` arms the broker; supplying
neither leaves `sudo` unavailable (the default, unchanged behavior).

**Subsystem Config Type**: `SudoConfig`

### 4a-egress. Egress Broker Configuration (ah-egress-broker, ah-cli crates)

**Primary Crates**: `ah-egress-broker`, `ah-cli`

Configuration keys (under the `[network]` section):

- `network.allow-dynamic-domains` (bool, default false) - Permit the agent to
  request runtime access to a network domain via `ah agent request-domain`; arms
  the egress broker. **Security-critical / monotonic policy floor**: because
  granting a domain widens egress, this key participates in the monotonic policy
  floor — a lower-trust scope (repo/repo-user) may turn it _off_ (narrow) but may
  not self-grant the dynamic-domain capability above the user/org floor. It is in
  `SECURITY_CRITICAL_KEYS` (`network.allow-dynamic-domains`) and reported by
  `ah config --explain-security`.
  - **CLI**: `--allow-dynamic-domains` · **Env**: `AH_NET_ALLOW_DYNAMIC_DOMAINS`
  - **Sources**: Sandboxing/Egress-Broker.md ("The config knob", "Session
    modification"), Configuration.md ("Security-critical keys and the monotonic
    policy floor")

Precedence: CLI flag > env var > config file (system/user/repo/...), then clamped
by the monotonic policy floor. Supplying nothing leaves the dynamic-domain request
path unavailable (the default, unchanged behavior).

**Subsystem Config Type**: `NetworkAccessConfig`

### 4b. Manager Autonomy Configuration (ah-manager-agent, ah-cli crates)

**Primary Crates**: `ah-manager-agent`, `ah-cli`

Configuration keys (under the `[manager]` section):

- `manager.auto-answer` (array of enum strings: `questions`|`permissions`|`feedback`|`product-decisions`|`all`|`none`) - Which classes of interaction Agent Harbor answers automatically (via the Manager) instead of asking a human. Compiled into the Manager's `ConsentBoundary`.
  - **CLI**: `--auto-answer <comma-set>` · **Env**: `AH_AUTO_ANSWER` · **REST**: `manager.autoAnswer` on `CreateTaskRequest`
  - **Default**: engine-derived, applied after merge — `all` for engines `agent-harbor`/`manager-harness`, `none` for `native`.
  - **Sources**: Configuration.md ("[manager] Section"), Agent-Question-Automation.md ("Answering Policy"), Manager-Agent.md ("Manager Decision-Making and Autonomy")

Precedence: CLI flag > `AH_AUTO_ANSWER` env > config file (repo-user/repo/user/system).
Declared as `Option<Vec<…>>` in clap (no `default_value`); the engine-derived default is
applied after configuration is merged and the execution engine resolved.

**Subsystem Config Type**: `ManagerConfig`

### 4c. Extras Configuration (ah-config-types, ah-cli, ah-extras crates)

**Primary Crates**: `ah-config-types`, `ah-cli`, `ah-extras`

Configuration keys (under the `[extras]` section):

- `extras.default` (array of `name[@version]` reference strings) - The default set of Extras (skills/MCP servers/plugins + their credentials) for the scope, resolved after merge like `manager.auto-answer`. The repo-scope `.agents/config.toml` default is inherited by every workspace including the repo (Repo scope IS the workspace-inheritance mechanism). **Security-critical / monotonic policy floor**: because Extras carry code execution, network egress, and secret access, this key participates in the monotonic policy floor — a lower-trust scope (repo/repo-user) may remove/narrow freely, but may only _add_ a **privileged** Extra (one carrying a credential, an MCP server, or a plugin) that the trusted user/org floor already permits; a privileged addition outside the floor is clamped (dropped) with a diagnostic, while a non-privileged (skills-only) Extra a repo may freely add. Reported by `ah config --explain-security` (`extras.default` is in `SECURITY_CRITICAL_KEYS`).
  - **CLI**: `--with <extra>` / `--without <extra>` (per-task launch overrides on `ah <agent>` / `ah agent start`, resolved after merge) · **REST**: `extras` (`{ with: [...], without: [...] }`) on `CreateTaskRequest`
  - **Default**: none — `None` when no layer set it; the effective set is composed after merge under the monotonic floor, then `--with`/`--without` apply: `effective = (layered_default ∪ with) \ without` (order-preserving, dedup by name).
  - **Sources**: Extras.md ("Layering, Defaults & Per-Task Overrides"), Configuration.md ("Security-critical keys and the monotonic policy floor"), Extras.milestones.org ("EX3")

- `extras.trust.unsigned` (enum `refuse` | `warn` | `allow`) - The install-time trust policy (EX7) for an **unsigned/untrusted** Extra source (a local `--from` directory, or a Marketplace artifact lacking a valid trust-anchored signature). `refuse` fails the install closed; `warn` installs but surfaces a warning (populated on `MutationOutcome.trust_warning`); `allow` installs silently. A **signed** Extra fetched from a Marketplace registry is verified against the registry's `publishers.toml` trust anchor regardless of this key — the policy only governs the unsigned path, and the always-verify Marketplace path is never weakened. **Security-critical**: relaxing the policy weakens the trust posture, so it is in `SECURITY_CRITICAL_KEYS` (`extras.trust.unsigned`) and a lower-trust scope may only tighten it. Classified downstream into `ah_extras::manage::TrustPolicy` (this crate keeps `ah-config-types` free of an `ah-extras` dependency).
  - **CLI**: `ah extras install|add [--yes]` (a `--yes` / interactive confirm gate applies for a privileged, unsigned source under `warn`) · **REST**: read from the merged `[extras.trust]` config
  - **Default**: `warn` — the engine default when no layer sets it (`TrustPolicy::default()`); honest but non-blocking, preserving the local `--from` developer workflow.
  - **Sources**: Extras.md ("Extras Marketplace" → Trust), Extras.milestones.org ("EX7")
- `extras.trust.require-signature` (bool) - When `true`, every install must carry a trust-anchored signature: an unsigned source is refused regardless of `extras.trust.unsigned`. **Security-critical** (`extras.trust.require-signature` is in `SECURITY_CRITICAL_KEYS`); a lower-trust scope may only tighten (set it true), never relax it.
  - **Default**: `false`.
  - **Sources**: Extras.md ("Extras Marketplace" → Trust), Extras.milestones.org ("EX7")
- `extras.marketplace` (path/dir) - The signed filesystem registry directory the Marketplace catalog is scanned from (`--marketplace <DIR>` / `AH_EXTRAS_MARKETPLACE`). An admin-managed **offered set** layers over it, and the general admin-gated config reload (`POST /api/v1/config/reload`, CLI `ah config reload [--subsystem marketplace]`) re-scans both live — as its `marketplace` subsystem — and returns an added/removed catalog diff (no server restart). This key selects a source directory only; it is not security-critical (install-time trust is governed by `extras.trust.*`).
  - **Default**: none (no local Marketplace registry configured).
  - **Sources**: Extras.md ("Extras Marketplace" → Catalog management via the general config reload), Extras.milestones.org ("EX15")

Per-role Extras (under `[[review_agents]]` and the session-loop role config, not `[extras]`):

- `review_agents.<name>.extras` / `.with` / `.without` (arrays of `name[@version]` references) - A review role's own Extra set, unioned with and overridable against the task's session-affecting Extras (EX14). A general per-role Extras config attaches the same to the session-loop roles (planning/implementation/reviewer/…). Only `affects_sessions=true` Extras are eligible per-role; a `[[ui_plugins]]`-only Extra named for a role is a reported error. **Security-critical grant dimension**: a role's additions obey the same monotonic policy floor as `extras.default`.
  - **CLI/REST**: per-role Extra selection carried at launch.
  - **Default**: none — a role with no Extras field runs with only the task's session-affecting set.
  - **Sources**: Extras.md ("Per-Role & Sub-Agent Extras"), Extras.milestones.org ("EX14")

**Database-authoritative enablement (not config keys).** The authoritative enabled set, per-extra **options**, and per-scope defaults live in the database (`tenant_extras` + `workspace_extra_defaults` + `repo_extra_defaults`; EX11), not in config. The effective set is `UNION(tenant, workspace, repo defaults)` clamped by the floor + entitlement + disabled-state (EX12). The `[extras] default` config layer remains the OSS-local/bootstrap seed and is reconciled with the database, which is authoritative when present; the config file never re-enables a database-disabled Extra. Per-extra **options** are stored in the database `options` columns and edited via `ah extras options <name> --set key=value [--scope tenant|workspace|repo]` (EX13) or per-task `--with <name>:key=value`; a `secret-ref` option resolves to a vault credential, never a plaintext config value.

Precedence: for ordinary resolution, CLI/`--with`/`--without` > config file (repo-user/repo/user/system); for the security-critical grant dimension, the monotonic policy floor overrides ordinary precedence (a lower-trust scope may narrow but not silently grant a privileged Extra, and may only tighten the trust policy). `extras.default` is declared as `Option<Vec<String>>` (no `default_value`); the effective set and the floor clamp are applied after configuration is merged (`ah-cli` `extras_resolve`), because privilege classification requires `ah-extras` (on which `ah-config-types` does not depend). `[extras.trust]` is `Option<ExtrasTrustConfig>` (no `default_value`); the runtime `TrustPolicy` defaults to `warn` when unset.

**Subsystem Config Type**: `ExtrasConfig` (with nested `ExtrasTrustConfig`)

### 5. Logging/Debug Configuration (ah-logging crate)

**Primary Crate**: `ah-logging`

Configuration keys:

- `log-level` (string: "debug"|"info"|"warn"|"error") - Logging verbosity level
  - **Sources**: Configuration.md (lines 195, 228), CLI.md (line 75)

**Subsystem Config Type**: `LoggingConfig`

## Fleet and Server Configuration

Additional configuration structures for multi-environment setups:

### Fleet Configuration

- `[[fleet]]` entries with name and member arrays
- Each member has `type` ("container"|"remote"), `profile` (sandbox profile name), `url` (remote server URL)

### Server Configuration

- `[[server]]` entries with name and url for remote server aliases

## Implementation Notes

1. **Configuration Loading**: The `ah-cli` crate is responsible for loading configuration from all layers (system, user, repo, repo-user, environment, CLI flags) and creating the unified `Config` struct.

2. **Subsystem Distribution**: Each subsystem receives its typed configuration object during initialization, ensuring type safety and encapsulation.

3. **Schema Validation**: All configuration is validated against the JSON schema in `specs/schemas/config.schema.json`.

4. **Environment Variables**: All keys support `AH_*` prefixed environment variables with underscores instead of dots/dashes.

5. **CLI Flags**: Most keys support `--flag-name` equivalents for command-line override.

## Next Steps

This inventory should be used to:

1. Update the JSON schema if any keys are missing
2. Create the subsystem-specific configuration types in `ah-config-types`
3. Implement configuration loading and distribution in `ah-cli`
4. Add validation and error handling for each subsystem's config

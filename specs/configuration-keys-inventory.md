# Configuration Keys Inventory

<!-- cspell:words openpgp -->

This document contains a comprehensive inventory of all configuration keys mentioned across Agent Harbor specifications, organized by subsystem/crate based on Repository-Layout.md.

## Inventory Methodology

- Systematically scanned all spec files in `specs/` directory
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
- `agent-session-user` (string) - M13: the OS account agent sessions are spawned as; the
  first and most authoritative of the three identity sources. Security-critical; no CLI
  flag by design. ENV: `AH_AGENT_SESSION_USER`.
  - **Sources**: Configuration.md §"Agent session identity", Executor-Enrollment.md §2.3.3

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

### 4. Filesystem/Sandbox Configuration (agentharborfs-_, sandbox-_ crates)

**Primary Crates**: `agentharborfs-core`, `sandbox-core`

Configuration keys:

- `fs-snapshots` (string: "auto"|"zfs"|"btrfs"|"agentharborfs"|"git"|"disable") - Filesystem snapshot provider; a provider name also opts into continuous (per-tool-call) snapshots, which are off by default (`auto` does not opt in)
  - **Sources**: Configuration.md (lines 172, 183), CLI.md (line 77)
- `working-copy` (string: "auto"|"cow-overlay"|"worktree"|"in-place") - Working copy strategy
  - **Sources**: Configuration.md (lines 173, 184), CLI.md (line 78)
- `execution-environment` (string: "auto"|"host"|"devcontainer"|"vm-guest") - Where Agent Harbor runs; selects the devcontainer or VM-guest provider rules. VM guest images set `vm-guest` at system scope, enforced
  - **Sources**: Configuration.md (§ Filesystem Snapshots), CLI-FS-Snapshot-Provider-Selection.md (§ Inside a devcontainer, § Inside a VM guest)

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

Precedence: CLI flags > env vars > configuration. A workspace or repository layer,
from a file or from the database, may not set these keys
([Configuration.md § `[sudo]` Section](Configuration.md#sudo-section)). Either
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

- `manager.auto-answer` (array of enum strings: `questions`|`permissions`|`feedback`|`product-decisions`|`safety-prompts`|`continue`|`all`|`none`) - Which classes of interaction Agent Harbor answers automatically (via the Manager) instead of asking a human. Compiled into the Manager's `ConsentBoundary`, except `safety-prompts`, which maps to no boundary flag.
  - **Layers**: the Manager's mandate — not a launch setting (_Approved 2026-12-27 by ZK (Manager mandate)._); its Manager categories are read only from the `configured` trust tier (system and user files, database layers, the workspace file at its enrolled revision; never the managed file). `--auto-answer`, `AH_AUTO_ANSWER` and REST `manager.autoAnswer` set only `safety-prompts`; their Manager categories are ignored with a warning (approval: pending: the layer list and the warning).
  - **Default**: ☐ open (approval: pending); `none` until settled, applied after merge. Since `all` excludes `safety-prompts`, no default of this key turns that category on.
  - **Sources**: Configuration.md ("[manager] Section"), Agent-Question-Automation.md ("Answering Policy"), Manager-Agent.md ("Manager Decision-Making and Autonomy"), Agent-Safety-Prompts.md ("Auto-accepting safety prompts")
- `manager.auto-answer-timing` (enum string: `elapsed`|`cache-deadline`|`earliest`) - When the Manager evaluates a waiting item: on the elapsed-time schedule, at the session's prompt-cache deadline minus the fire margin (when that deadline applies), or at whichever comes first.
  - **CLI**: `--auto-answer-timing <mode>` on `ah task` · **Env**: `AH_AUTO_ANSWER_TIMING` · **REST**: `manager.autoAnswerTiming` on `CreateTaskRequest`
  - **Default**: `elapsed`, applied after merge. An invalid value is an error naming its layer.
  - **Sources**: Inbox-Prioritization.md ("Deadline-anchored timing"), Agent-Question-Automation.md ("The answering timeline")

Precedence (`auto-answer-timing`): CLI flag > `--config` file > `AH_AUTO_ANSWER_TIMING` env > config file (repo-user/repo/user/system). `auto-answer` resolves over its trusted layers only.
Declared as `Option<Vec<…>>` in clap (no `default_value`); defaults are applied after
configuration is merged.

**Subsystem Config Type**: `ManagerConfig`

### 4b-inbox. Inbox Configuration (ah-config-types, ah-cli crates)

**Primary Crates**: `ah-config-types`, `ah-cli`

Configuration keys (under the `[inbox]` section):

- `inbox.default-priority` (enum string: `urgent`|`high`|`normal`|`low`) - Priority of a session created without one. Forks and child sessions inherit their parent's level instead.
  - **CLI**: `--priority <level>` on `ah task`, `ah agent start`, `ah session new` and the direct launchers · **Env**: `AH_PRIORITY` · **REST**: `priority` on `CreateTaskRequest`
  - **Default**: `normal`, applied after merge.
  - **Sources**: Configuration.md ("[inbox] Section"), Inbox-Prioritization.md ("Session Priority")

Precedence: CLI flag > `AH_PRIORITY` env > config file (repo-user/repo/user/system).
Declared as `Option<SessionPriority>` in clap (no `default_value`). The schema types the
value as a string; `crate::session_priority` in `ah-cli` validates every layer and names
the layer that holds an invalid level.

The next-item selector's keys, read by the server that orders `GET /api/v1/inbox`
(`ah_rest_server::inbox::InboxSettings::from_config`, resolved by the daemon at its
start). No CLI flag or environment variable maps to them; an unusable value is logged
naming its key and the section's defaults apply.

- `inbox.cache-boost` (boolean) - Apply the cache-warm boost. **Default**: `true`.
- `inbox.boost-threshold` (integer, token equivalents) - Minimum stake for a cache-warm boost. **Default**: `25000`.
- `inbox.local-boost-threshold` (duration string) - Minimum expected prefill time for a cache-warm boost on local inference. **Default**: `10s`.
- `inbox.recency-window` (duration string or `off`) - How long a session that just stopped stays boosted. **Default**: `10m`.
- `inbox.reach-margin` (duration string or `auto`) - Time an operator needs to answer an item; also the warmth estimate's warm / expiring boundary. **Default**: `auto` (60 s for caches of 10 minutes or less, 3 minutes above).
- `inbox.notify-before` (duration string or `off`) - Raise `SessionCacheExpiring` this long before a boosted cache deadline. **Default**: `off`.
- `inbox.familiarity-window` (duration string) - How long after the operator's last interaction a session counts as familiar (`familiar` on an inbox item). **Default**: `2h`.
- `inbox.familiarity-dwell` (duration string) - Foreground time on a session's page (a run of viewing heartbeats) that counts as an interaction. **Default**: `20s`.
  - **Sources**: Configuration.md ("[inbox] Section"), Inbox-Prioritization.md ("Next-Item Selector", "The Operator's Memory of a Session", "Configuration")

**Subsystem Config Type**: `InboxConfig`

### 4b-import. Session Import Configuration (ah-config-types, ah-cli crates)

**Primary Crates**: `ah-config-types`, `ah-cli`

Configuration keys (under the `[import]` section), read by `ah session import --upload`:

- `import.upload` (bool, default `true`) - `false`: this host uploads nothing.
- `import.server` (string) - The server to import into (`[servers.<name>]` name or URL).
  - **CLI**: `--server` overrides it. **Default**: the default enrollment's server.
- `import.exclude` (array of strings) - Native session paths (and what is under them) or glob patterns never imported; `~/` is the home directory.
- `import.concurrency` (integer 1-16, default 2) - Sessions converted and uploaded at once.
- `import.max-upload-bytes-per-second` (integer, default 4194304; 0 unlimited) - The upload rate limit.
- `import.low-priority` (bool, default `true`) - Idle IO class and lowered CPU priority.
- `import.conversion-time-limit-secs` (integer, default 600; 0 no limit) - The longest one session's conversion may take; a session still converting then is reported unconvertible and retried by a later run.
- **Sources**: Configuration.md ("`[import]` Section"), Fleet-Session-Archive.md (§3 "Bulk import")

**Subsystem Config Type**: `ImportConfig`

### 4c. Extensions Configuration (ah-config-types, ah-cli, ah-extensions crates)

**Primary Crates**: `ah-config-types`, `ah-cli`, `ah-extensions`

Configuration keys (under the `[extensions]` section):

- `extensions.<name>.enabled` (bool) — enablement of one [Extension](Extensions.md) at the scope. Sourced from the `extensions` config fragment across the database scopes (`tenant` | `team` | `workspace` | `repo`) and the config-file layers, and merged by the general configuration engine. Because the keys are **per-extension** and namespace-disjoint, the effective default set is the UNION of every scope's enabled Extensions **by construction** — different scopes enabling different Extensions accumulate with no bespoke union pass; a conflict on the same Extension resolves by layer precedence (repo-scope enablement is inherited by every workspace including the repo; a database repo fragment above the in-tree repo scope resolves database-wins with a warning). **Security-critical / pin-governed**: because Extensions carry code execution, network egress, and secret access, a tenant/team admin enforces policy by **pinning** `extensions.<name>.enabled` (mandatory `true` / forbidden `false`) in the fragment's `enforced` array — the reform's generalized [non-overridable pins](Configuration.md#non-overridable-pins-generalized) replace the bespoke monotonic floor for Extensions. Reported by `ah config <key> --explain` (owning `extensions` fragment + pin state) and `ah config --explain-security`.
  - **CLI**: `ah extensions add|remove <name> [--scope tenant|team|workspace|repo]` (writes the key) · per-task `--with <ext>` / `--without <ext>` launch overrides on `ah <agent>` / `ah agent start`, resolved after merge · **REST**: `extensions` (`{ with: [...], without: [...] }`) on `CreateTaskRequest`; `PUT /api/v1/extensions/defaults`.
  - **Default**: none — an Extension with no `extensions.<name>.enabled` key set is off; per-task `--with`/`--without` apply after merge: `effective = (merged_enabled ∪ with) \ without` (order-preserving, dedup by name).
  - **Sources**: Extensions.md ("Layering, Defaults & Per-Task Overrides", "Configuration-Backed Enablement"), Configuration.md ("`[extensions]` Section", "Non-overridable pins (generalized)"), 2026-09-25-Extensions.milestones.org
- `extensions.<name>.options.<key>` (typed by the manifest `[[options]]` schema: string | bool | int | enum | secret-ref) — a user-settable option value for one Extension, stored in the `extensions` fragment at the chosen scope and interpolated into the Extension's pieces via `${options.<key>}`. A `secret-ref` value resolves through the **vault**, never a plaintext config value (secrets are excluded from the reform's virtual files). Not itself grant-bearing, but travels with the enablement it configures.
  - **CLI**: `ah extensions options <name> --set key=value [--scope tenant|team|workspace|repo]` · per-task `--with <name>:key=value` · **REST**: `PUT /api/v1/extensions/{name}/options?scope=…`; structured `ExtensionsRequest.with = {name, version?, options?}`.
  - **Default**: the manifest option's `default` seeds the value when unset.
  - **Sources**: Extensions.md ("Options & Schema-Driven Dialogs")
- `extensions.<name>.disabled` (bool) — the admin disabled marker for one Extension: `true` means an admin removed the offered Extension, so the resolver excludes it from sessions (never injected) and a UI-plugin Extension renders a remediation card instead of its live surface. Disabled state is **configuration** (an admin's removal is a configuration act that drives the server's in-memory state and the end-user surface), written at the scope the admin manages (typically tenant/team) and **pinned** in the fragment's `enforced` array so no higher-precedence layer can resurrect a removed Extension — the pin is the fail-safe. Companion keys carry the human context: `extensions.<name>.disabled-reason` (string), an inline `extensions.<name>.remediation` message string, and `extensions.<name>.remediation-file` (a file reference the admin may set instead of or alongside the inline string — an `ah-db://$org|$team/<name>` virtual file, an `ah-lib://<path>` asset, or a repo-relative path — rendered as markdown when set, else the inline `remediation` string). Re-adding the Extension clears these keys.
  - **CLI/REST**: written by the removal flow behind the general config reload (`ah config reload` / `POST /api/v1/config/reload`, `marketplace` subsystem); surfaced by `ah extensions list|info` and the disabled card.
  - **Default**: unset — an Extension with no `extensions.<name>.disabled` key is not disabled.
  - **Sources**: Extensions.md ("Removal → Disabled State & Remediation")

- `extensions.trust.unsigned` (enum `refuse` | `warn` | `allow`) - The install-time trust policy for an **unsigned/untrusted** Extension source (a local `--from` directory, or a Marketplace artifact lacking a valid trust-anchored signature). `refuse` fails the install closed; `warn` installs but surfaces a warning (populated on `MutationOutcome.trust_warning`); `allow` installs silently. A **signed** Extension fetched from a Marketplace registry is verified against the registry's `publishers.toml` trust anchor regardless of this key — the policy only governs the unsigned path, and the always-verify Marketplace path is never weakened. **Security-critical**: relaxing the policy weakens the trust posture, so it is in `SECURITY_CRITICAL_KEYS` (`extensions.trust.unsigned`) and a lower-trust scope may only tighten it. Classified downstream into `ah_extensions::manage::TrustPolicy` (this crate keeps `ah-config-types` free of an `ah-extensions` dependency).
  - **CLI**: `ah extensions install|add [--yes]` (a `--yes` / interactive confirm gate applies for a privileged, unsigned source under `warn`) · **REST**: read from the merged `[extensions.trust]` config
  - **Default**: `warn` — the engine default when no layer sets it (`TrustPolicy::default()`); honest but non-blocking, preserving the local `--from` developer workflow.
  - **Sources**: Extensions.md ("Extensions Marketplace" → Trust)
- `extensions.trust.require-signature` (bool) - When `true`, every install must carry a trust-anchored signature: an unsigned source is refused regardless of `extensions.trust.unsigned`. **Security-critical** (`extensions.trust.require-signature` is in `SECURITY_CRITICAL_KEYS`); a lower-trust scope may only tighten (set it true), never relax it.
  - **Default**: `false`.
  - **Sources**: Extensions.md ("Extensions Marketplace" → Trust)
- `extensions.marketplace` (path/dir) - The signed filesystem registry directory the Marketplace catalog is scanned from (`--marketplace <DIR>` / `AH_EXTENSIONS_MARKETPLACE`). An admin-managed **offered set** layers over it, and the general admin-gated config reload (`POST /api/v1/config/reload`, CLI `ah config reload [--subsystem marketplace]`) re-scans both live — as its `marketplace` subsystem — and returns an added/removed catalog diff (no server restart). This key selects a source directory only; it is not security-critical (install-time trust is governed by `extensions.trust.*`).
  - **Default**: none (no local Marketplace registry configured).
  - **Sources**: Extensions.md ("Extensions Marketplace" → Catalog management via the general config reload)

Per-role Extensions (under `[[review_agents]]` and the session-loop role config, not `[extensions]`):

- `review_agents.<name>.extensions` / `.with` / `.without` (arrays of `name[@version]` references) - A review role's own Extension set, unioned with and overridable against the task's session-affecting Extensions. A general per-role Extensions config attaches the same to the session-loop roles (planning/implementation/reviewer/…). Only `affects_sessions=true` Extensions are eligible per-role; a `[[ui_plugins]]`-only Extension named for a role is a reported error. **Security-critical grant dimension**: a role's additions are governed by the same `extensions.<name>.enabled` fragment pins as ordinary enablement.
  - **CLI/REST**: per-role Extension selection carried at launch.
  - **Default**: none — a role with no Extensions field runs with only the task's session-affecting set.
  - **Sources**: Extensions.md ("Per-Role & Sub-Agent Extensions")

**All Extensions state is configuration (config keys, not tables).** The `extensions.<name>.enabled`, `extensions.<name>.options.<key>`, and disabled-state (`extensions.<name>.disabled` / `extensions.<name>.disabled-reason` / `extensions.<name>.remediation` / `extensions.<name>.remediation-file`) keys above live in the reform's `config_fragments` table as the `extensions` fragment across the `tenant` | `team` | `workspace` | `repo` scopes AND in the config-file layers; the general engine merges them. The former `tenant_extras` / `workspace_extra_defaults` / `repo_extra_defaults` tables are removed and **Extensions adds no bespoke tables at all**. The effective set is the union of the scopes' enabled Extensions by construction, then per-task `--with`/`--without`, then the entitlement gate + disabled-state clamp; grants are enforced by fragment pins during the merge, not a post-merge floor. Disabled/remediation state is configuration too — an admin's removal sets and **pins** `extensions.<name>.disabled` at the tenant/team scope (the fail-safe), and the resolver reads it from the same merged configuration. A `secret-ref` option resolves to a vault credential, never a plaintext config value.

Precedence: for ordinary resolution the standard layer precedence applies (CLI/`--with`/`--without` > config file / database fragments by scope position); for the security-critical grant dimension a fragment `enforced` **pin** on `extensions.<name>.enabled` binds the higher-precedence layers (a lower-trust scope may narrow but a pin forces a mandated/forbidden Extension, and the trust policy may only be tightened). `[extensions.trust]` is `Option<ExtensionsTrustConfig>` (no `default_value`); the runtime `TrustPolicy` defaults to `warn` when unset.

**Subsystem Config Type**: `ExtensionsConfig` (with nested `ExtensionsTrustConfig`)

### 4c-sac. Shared Agent Configuration (ah-config-types, config-core, ah-cli crates)

**Primary Crates**: `ah-config-types` (`agent_config`: the per-layer schema, its validation and
`resolve_agent_config`), `config-core` (loads and validates each layer, `Resolved::agent_config`),
`ah-cli` (`agent_config_consent`: the consent store lookup and the `--explain-security` block)
(SAC-M1)

Every key is **task-scoped**. The section is merged by its own resolver, not the generic deep
merge; every key, type and merge rule is specified in
[Shared-Agent-Configuration/](Shared-Agent-Configuration/README.md), which this list indexes
rather than restates:

- `agent-config.commands.<name>.*` (`description`, `prompt`, `prompt-file`, `argument-hint`,
  `arguments`, `model`, `subagent`, `agents`, `enabled`, `required`) - user-defined slash
  commands; `prompt` is **security-critical** when it uses `!{…}`
  - **Sources**: Shared-Agent-Configuration/Commands.md § Keys, § Template language
- `agent-config.instructions.*` (`text`, `files`, `agents-md`, `inherit`) and
  `agent-config.rules.<name>.*` (`text`, `file`, `apply`, `paths`, `description`, `agents`,
  `enabled`, `required`)
  - **Sources**: Shared-Agent-Configuration/Instructions-and-Rules.md § Keys
- `agent-config.skills.<name>.*` (`path`, `enabled`, `required`) and
  `agent-config.mcp-servers.<name>.*` (`type`, `url`, `command`, `args`, `env`, `headers`,
  `enabled`, `required`); `command` and `url` are **security-critical**
  - **Sources**: Shared-Agent-Configuration/README.md § Skills and MCP servers
- `agent-config.subagents.<name>.*` (`description`, `prompt`, `prompt-file`, `tools`,
  `disallowed-tools`, `read-only`, `model`, `effort`, `max-turns`, `skills`, `mcp-servers`,
  `agents`, `enabled`, `required`)
  - **Sources**: Shared-Agent-Configuration/Subagents.md § Keys
- `[[agent-config.hooks]]` (`id`, `event`, `matcher`, `command`, `timeout-secs`, `on-failure`,
  `agents`, `enabled`) - **security-critical**
  - **Sources**: Shared-Agent-Configuration/Hooks.md § Keys
- `agent-config.permissions.*` (`allow`, `ask`, `deny`, `approval-mode`, `strict`) -
  **security-critical**, monotonic
  - **Sources**: Shared-Agent-Configuration/Permissions.md § Keys, § Merge and trust
- `agent-config.effort`, `agent-config.agents.<agent>.{model,effort}`,
  `agent-config.model-tiers.<tier>.<agent>`, `agent-config.env.<NAME>` (**security-critical**),
  `agent-config.context.{ignore,respect-gitignore}`, `agent-config.telemetry`,
  `agent-config.auto-memory`, `agent-config.commit-attribution`,
  `agent-config.ui.{theme,notifications,status-line}` (user layers only)
  - **Sources**: Shared-Agent-Configuration/Session-Settings.md
- `agent-config.{checkpointing,compaction.auto,compaction.threshold,context-window,max-turns,
headless-timeout,session-retention-days,prompt-history,session-titles,ask-user,output-style}`,
  `agent-config.output-styles.<name>.*`, `agent-config.context.read-other-agents`,
  `agent-config.{disabled-tools,subagent-delegation,web-search,web-fetch,shell-timeout-secs}`,
  `agent-config.{shell,tool-environment,additional-directories}` (**security-critical**),
  `agent-config.dangerous-command-guard` (**security-critical**, monotonic),
  `agent-config.agents.<agent>.{fallback-models,secondary-model,keymap}`,
  `agent-config.ui.{vim-mode,editor,screen,show-thinking,transcript-detail,show-costs,tips}`
  (user layers only)
  - **Sources**: Shared-Agent-Configuration/Session-Settings.md § Session behaviour, § Tools and
    shell, § Terminal presentation
- `agent-config.agent-sandbox.*` (`enabled`, `filesystem`, `writable-paths`, `denied-paths`,
  `network`, `allowed-domains`, `denied-domains`, `auto-allow-shell`, `strict`) -
  **security-critical**, monotonic
  - **Sources**: Shared-Agent-Configuration/Agent-Sandbox.md
- `agent-config.lsp.enabled`, `agent-config.lsp.servers.<name>.*` (`command`, `env`, `languages`,
  `agents`, `enabled`, `required`) - servers **security-critical**
  - **Sources**: Shared-Agent-Configuration/LSP.md
- `agent-config.agents.<agent>.<key>`: the per-agent form of every shared key (same type and
  rules; beats the shared value for that agent), the single-agent keys (those marked SC are
  **security-critical**), `agent-config.agents.<agent>.native` and `.native-files.<id>` (the
  native pass-through, every leaf **security-critical**)
  - **Sources**: Shared-Agent-Configuration/README.md § Per-agent forms and precedence;
    Shared-Agent-Configuration/Agent-Specific.md

The security-critical classes are `ah_config_types::policy_floor::SecurityCriticalKey`'s
`AgentConfig*` entries. A repository or workspace layer's value of one is withheld until the user
consents (the `HookConsentStore` record `branch.post-create` uses), except `deny` and `ask` rules,
a stricter `approval-mode` and `strict = true`, which apply at once; under a third-party grant such
values are refused (`third_party_repo_agent_config_forbidden`, `third_party_repo_hook_forbidden`).

- **CLI**: `ah config <key> --explain` (the layer of each item), `ah config --explain-security`
  (each security-critical value and its consent state); ☐ `ah agent-config preview`,
  `ah <agent> --show-agent-config` ([CLI/agent-config.md](CLI/agent-config.md), SAC-M2)

**Subsystem Config Type**: `AgentConfigSection` (per layer) → `AgentConfigResolution` (effective)

### 4d. Project Materializers (ah-config-types, ah-project-materializer, ah-cli crates)

**Primary Crates**: `ah-config-types`, `ah-project-materializer`, `ah-cli`

- `project-materializers.<id>.argv` (array of strings), `.protocol-version` (integer), `.required-capabilities` (array of strings), `.config` (table) — a registered [project materializer](Workspace-Repositories.md#project-materializer-protocol) descriptor. **Security-critical (executable)**: the registry honours an entry only when every one of its keys comes from a configured-tier layer (System, User, database layers, the workspace file at its enrolled revision); an entry any repository scope, unenrolled workspace file, environment variable, `--config` file or flag declared or changed is refused and reported. `argv` runs directly, never through a shell. `plain-git` is built in.
  - **CLI**: `ah workspace materialize --materializer <id>` selects one (default `plain-git`).
  - **Default**: none besides the built-in `plain-git`.
  - **Sources**: Configuration.md ("`[project-materializers.<id>]` Sections"), Workspace-Repositories.md ("Project materializer protocol")

**Subsystem Config Type**: `ProjectMaterializers` (map of `ProjectMaterializerEntry`)

### 4e. Execution Profiles (ah-config-types, ah-execution-profiles, ah-cli, ah-rest-server crates)

**Primary Crates**: `ah-config-types`, `ah-execution-profiles`, `ah-cli`, `ah-rest-server`

- `execution-profiles.<name>.*` — a shared [execution profile](Execution-Profiles.md): `workspace`, `snapshot-preference`, `projects`, `repositories`, `repository-source`, `workspace-path`, `sandbox-profile`, `sandbox`, `sudo`, `secret-shielding`, `starting-point`, `working-copy-mode`, `agent`, `model`, `agents`, `task-executor`, `extensions` (formerly `extras`, still read with an `ah config` warning), `auto-answer`, `workspace-template`, `capabilities`, `credential-refs`, `tools.*`, `network`, `allow-lower-tier-sandbox`, `allow-wildcard-egress`, `runtime`, `executor.*`, `budget`, `max-runtime`, `delivery`, `sub-sessions`, `description`. Merged field by field across layers (including the `execution-profiles` database fragment): `repositories`, `capabilities`, `credential-refs` and the `tools` lists are **grants**, intersected across every contributing layer and never unioned; `network`, `budget`, `max-runtime` and the permission flags narrow; executor requirements accumulate. No `concurrency` key.
  - **CLI**: `ah execution-profile preview|publish|revision`.
  - **Default**: none.
  - **Sources**: Configuration.md ("`[execution-profiles.<name>]` Sections"), Execution-Profiles.md ("Profile schema", "Merge and narrowing rules")

**Subsystem Config Type**: `ExecutionProfileBody` (map entries of `[execution-profiles]`)

### 4f. Intents (☐ not implemented yet; the plan's M9c)

**Primary Crates**: `ah-config-types` and the intents resolver, read by `ah-url-handler`, `ah open` and the Electron app

- `intents.from-links.session-popup` (string: `"open"` or `"ask"`, default `"open"`;
  **security-critical**, `Ladder(["open", "ask"])`) - Whether a
  `agent-harbor://session/<id>/popup/<popup>` link from the operating system's URL handler
  or `ah open` asks before it opens the popup. Its layer is the user's own file; the system
  and managed files may set or pin it; a lower-trust layer may only make it `"ask"`
  - **CLI**: `ah config set intents.from-links.session-popup ask`
  - **Sources**: Intents.md ("Open a session popup", INT-REQ4)

### 5. Logging/Debug Configuration (ah-logging crate)

**Primary Crate**: `ah-logging`

Configuration keys:

- `log-level` (string: "debug"|"info"|"warn"|"error") - Logging verbosity level
  - **Sources**: Configuration.md (lines 195, 228), CLI.md (line 75)

**Subsystem Config Type**: `LoggingConfig`

### 6. Prompts and System Prompt Delivery Configuration (ah-agents / ah-cli crates)

**Primary Crate**: `ah-agents` / `ah-cli`

Configuration keys:

- `prompts.system-prompt-mode` (string: "auto"|"lite"|"full"|"assembly") - Global default system prompt delivery mode
  - **Sources**: Configuration.md (§`[prompts]` Section)
- `prompts.lite-prompt` (string/URI) - Fallback lite role prompt for roles that set no `lite-prompt` of their own (default: unset, so each role uses its built-in `roles/<role>/lite-prompt.md`). Not the base prompt; the planned `prompts.base-lite-prompt` is (Configuration.md §Planned Changes: Enabled Practices)
  - **Sources**: Configuration.md (§`[prompts]` Section)
- `prompts.full-prompt` (string/URI) - Fallback full role prompt for roles that set no `full-prompt` of their own (default: unset, so each role uses its built-in `roles/<role>/full-prompt.md`). Not the base prompt; the planned `prompts.base-full-prompt` is (Configuration.md §Planned Changes: Enabled Practices)
  - **Sources**: Configuration.md (§`[prompts]` Section)
- `prompts.roles.<role>.system-prompt-mode` (string: "auto"|"lite"|"full"|"assembly") - Per-role mode override (supervisor, implementation, reviewer, coordinator, research, planning)
  - **Sources**: Configuration.md (§`[prompts]` Section)
- `prompts.roles.<role>.lite-prompt` (string/URI) - Per-role lite system prompt path/URI
  - **Sources**: Configuration.md (§`[prompts]` Section)
- `prompts.roles.<role>.full-prompt` (string/URI) - Per-role full system prompt path/URI
  - **Sources**: Configuration.md (§`[prompts]` Section)

**Subsystem Config Type**: `PromptsConfig`

## Fleet and Server Configuration

Additional configuration structures for multi-environment setups:

### 6a. Remote LLM Proxy Configuration (ah-config-types, ah-cli crates)

**Primary Crate**: `ah-config-types` (`LlmProxyConfig`, `select_llm_proxy_mode`);
consumed by `ah-cli` (`llm_proxy_client::RemoteProxyClient`)

Configuration keys:

- `llm-proxy.url` (string: `https://host[:port]`) - The remote LLM proxy's origin;
  setting it turns remote mode on for agent launches. `--llm-api-proxy-url` overrides it, and
  selects remote mode also when only `server` or `ca-sha256` is configured; with none of the
  section's keys set, a bare `--llm-api-proxy-url` keeps its `/prepare-session` behaviour
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", Remote-LLM-Proxy-Launch.md §"Client side"
- `llm-proxy.server` (string: catalog name or URL) - The Agent Harbor server that issues the
  device proxy token and reports the proxy's CA fingerprint (default: the server `ah login`
  resolves)
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", Remote-LLM-Proxy-Launch.md §"Client side"
- `llm-proxy.ca-sha256` (string: 64 hex digits) - Optional pin of the proxy CA's SHA-256
  fingerprint; must agree with the server's report
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", Remote-LLM-Proxy-Trust.md
    §"Certificate distribution"
- `llm-proxy.allow-plain-http` (boolean, default `false`) - Allow requesting a device or service
  proxy token from a non-loopback `http://` server URL (the issue response carries the token);
  setting only this key does not turn remote mode on
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", Remote-LLM-Proxy-Trust.md
    §"Device authentication" (decision Q29)
- `llm-proxy.direct-agents` (array of agent names, default `[]`) - Agents that launch directly
  with the device's own login even in remote mode, announced on stderr
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", Remote-LLM-Proxy-Launch.md
    §"Which agents remote mode applies to" (decision Q31)
- `llm-proxy.unserved-agents` (string: `fail` | `direct`, default `fail`) - Whether a launch the
  proxy answers with `remote_proxy_no_account` (no account of the agent on the proxy host, no
  `--account`) falls back to a direct launch, announced on stderr
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", Remote-LLM-Proxy-Launch.md
    §"Which agents remote mode applies to" (decision Q31)

**Subsystem Config Type**: `LlmProxyConfig`

### 6b. Account Limits Refresh Scheduler (ah-config-types, ah-rest-server, ah-cli crates)

**Primary Crate**: `ah-config-types` (`AccountLimitsConfig`, `UsageRefreshAliasConfig`,
`AccountLimitsSettings`); consumed by `ah-rest-server`
(`account_limits::scheduler::AccountLimitsScheduler`) in the device daemon that `ah-cli`'s
daemon runtime starts

Configuration keys (re-read on every scheduler tick):

- `credentials.account-limits.refresh-enabled` (boolean or `"true"`/`"false"`, default
  `false`) - Unattended refresh by this device's daemon; never runs in `ah server start`
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Refresh scheduler"
- `credentials.account-limits.base-interval` (duration, default `"30m"`) - The adaptive
  interval's starting point
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section"
- `credentials.account-limits.min-interval` / `max-interval` (duration, defaults `"2m"` /
  `"4h"`; at least 1 minute) - The interval's clamp
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section"
- `credentials.account-limits.collectors` (array of `"provider_api"` | `"agent_screen"` |
  `"browser_page"`, default all three) - Collector classes this device may run, cheapest
  first
  - **Sources**: Account-Limits-Dashboard.md §"Refresh scheduler"
- `credentials.account-limits.browser-enabled` (boolean, default `false`) - The browser
  collector may run
  - **Sources**: Account-Limits-Dashboard.md §"Refresh scheduler"
- `credentials.account-limits.agent-screen-enabled` (boolean or `"true"`/`"false"`, default
  `false`) - The agent-screen collector may run: it starts the agents' own processes,
  headless and behind the capture proxy in collection mode, to read their usage screens
  (milestone AL19)
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Rank 3, active: the agents' own usage screens"
- `credentials.account-limits.sync-server` (string, default empty) - The `[servers.<name>]`
  this device syncs observations with (milestone AL16): **the hub**, whose fleet view every
  display surface reads from milestone AL40 (the daemon's account limits routes relay it). User
  configuration only; a catalog name, never a URL
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Multi-device synchronization", §"Hub as the source of truth"
- `credentials.account-limits.hub-timeout` (duration, default `"3s"`; 1 s to 60 s; any scope) -
  How long a display read waits for the hub before it serves the local copy, marked (milestone
  AL40)
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"The local fallback copy", §"Configuration"
- `credentials.account-limits.fallback-max-age` (duration, default `"24h"`; at least 1 s; any
  scope) - The oldest merged fleet copy the local fallback shows; older (or never merged), the
  fallback holds this device's own rows only (`scope: own_device`; milestone AL40)
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"The local fallback copy", §"Configuration"
- `credentials.account-limits.fallback-exercise.device-class` (`"production"` |
  `"development"`, default `"production"`; **security-critical**, ladder `development` <
  `production`) - This device's class; never inferred. A repository scope may only set
  `production` (milestone AL23)
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Fallback exercise"
- `credentials.account-limits.fallback-exercise.ratio` (number or string in `[0, 1]`, default
  0 on a production device and 0.2 on a development device; **security-critical**,
  `TrustedScopesOnly`) - The probability that a successful scheduled refresh also exercises one
  fallback collector; a value outside `[0, 1]` is reported and resolves to 0; a repository
  scope's value is ignored and reported
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Fallback exercise"
- `credentials.account-limits.fallback-exercise.max-per-day` (whole number or string, default 12) - At most this many exercise runs per device per rolling day
  - **Sources**: Account-Limits-Dashboard.md §"Fallback exercise"
- `credentials.account-limits.auto-refresh` (boolean or `"true"`/`"false"`, default `true`) -
  A stale reading triggers a refresh through the account's quota-free path, whether or not
  `refresh-enabled` is on (milestone AL25)
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.account-limits.auto-refresh-after` (duration, default `"15m"`; at least 1
  minute) - A stale reading triggers a refresh once its newest window is this old, and a path
  is tried again for the account no sooner than this
  - **Sources**: Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.account-limits.probe.enabled` (boolean or string; unset: `false` on a production
  device, `true` on a development device; **security-critical**, `BoolSafe(false)`) -
  Unattended setup-token probes; an explicit refresh may probe either way. A repository scope may
  only turn it off
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section",
    Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.account-limits.probe.min-interval` (duration; unset: `"1h"` production, `"15m"`
  development; at least 1 minute; **security-critical**, `TrustedScopesOnly`) - The least
  time between two probes of one account, explicit refreshes included
  - **Sources**: Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.account-limits.probe.stale-after` (duration; unset: `"6h"` production, `"1h"`
  development; at least 1 minute; **security-critical**, `TrustedScopesOnly`) - An unattended
  probe runs only when the account's newest window is this old, or it has none
  - **Sources**: Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.account-limits.probe.max-per-day` (whole number or string; unset: 4 production,
  48 development; **security-critical**, `TrustedScopesOnly`) - At most this many unattended
  probes per device per rolling day
  - **Sources**: Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.account-limits.probe.exclude-accounts` (array of `"claude:<name>"` or bare names,
  default empty; **security-critical**, `GrowIsTightening`) - Accounts never probed, not even
  on an explicit refresh; a repository scope may only add entries
  - **Sources**: Account-Limits-Dashboard.md §"Staleness-triggered refresh and the setup-token probe"
- `credentials.usage-refresh.enabled` / `interval-seconds` - Aliases of `refresh-enabled` and
  `base-interval`, also read by `ah credentials refresh-usage`
  - **Sources**: Configuration.md §"`[credentials.account-limits]` Section"

**Subsystem Config Type**: `AccountLimitsConfig`

### 6b-cloud. Cloud-Session Registry (ah-config-types, ah-cli crates)

**Primary Crate**: `ah-config-types` (`cloud::CloudConfig`); read by `ah-cli`'s
`cloud::registry` (`configured_registry_server`, `configured_cloud_section`) and `cloud::watch`

- `cloud.registry-server` (string, default empty) - The `[servers.<name>]` whose cloud-session
  registry (`/api/v1/cloud-sessions`) this device shares its records with; empty is local only.
  User configuration only; a catalog name, never a URL
  - **Sources**: Configuration.md §"`[cloud]` Section", 3rd-Party-Agents/Claude-Code-Web.md
    §"Registry (CLD-REQ1)"
- `cloud.events.silent-after` (duration, default `30m`) - How long a running cloud session may show
  no new event before `ah cloud watch` publishes `cloud.silent`. User configuration only
- `cloud.events.coordinator-command` (array of strings, default `ai --record-event …` when `ai` is
  on `PATH`; `[]` is off) - The coordinator sink: run once per watcher event with no shell, the
  event JSON on stdin. User configuration only
- `cloud.events.attention-log` (string path, default none) - The fleet-attention sink: an
  `events.log` the watcher appends routed events to. User configuration only
- `cloud.events.limit-follow-up` (boolean, default `true`) - Whether a `waiting-limit` session gets
  the follow-up message once its reset time passed
- `cloud.approval.rules` (array of tables `{repo, tools, commands, auto}`, default none) - The
  repository policy of `ah cloud approve` and of the watcher's automatic answers. User
  configuration only
  - **Sources**: Configuration.md §"`[cloud]` Section", 3rd-Party-Agents/Claude-Code-Web.md
    §"Design: events and waiting states (CLD-M4)"
- `cloud.preflight.canary-repository` (string `owner/name`, default none) - The GitHub repository
  the preflight's canary pushes and deletes `claude/canary-<account>` in; unset or malformed fails
  the `canary` check closed, naming the key. User configuration only
- `cloud.launch.preflight-max-age`, `cloud.launch.canary-timeout`, `cloud.launch.min-spacing`,
  `cloud.launch.launch-timeout` (durations, defaults `6h`, `15m`, `20s`, `3m`) - The preflight's
  validity, the canary's bound, the spacing between launches on a host and one run's bound
- `cloud.launch.provision-wait` (duration, default `60s`) - How long a launch follows its new
  session until the sandbox is provisioned or refused
- `cloud.launch.max-in-flight` (integer, default 1), `cloud.launch.max-load` (number, default the
  logical CPU count) - The host gate's concurrency and load threshold
- `cloud.launch.clones-dir` (string path, default `<state dir>/cloud-clones`) - The
  shared clones, one per repository per host
- `cloud.launch.headroom-floor`, `cloud.launch.session-share` (numbers, defaults `0.05`, `0.003`) -
  The usage floor and the per-session share of the weekly window
- `cloud.launch.drain-horizon` (duration, default `24h`), `cloud.launch.max-running-per-account`
  (integer, default 4) - Banked resets expiring within the horizon drain first; the cap on one
  account's running sessions
- `cloud.launch.environment` (string, an environment id or name, default none) - The cloud
  environment launched sessions run in (Claude Code's `remote.defaultEnvironmentId`)
- `cloud.accounts.<label>` (table `{claude-config-dir, limits-account, headroom-floor,
session-share, max-running, environment, browser-profile}`) - One account the launcher may use, its config dir and its overrides
  - **Sources**: Configuration.md §"`[cloud]` Section", 3rd-Party-Agents/Claude-Code-Web.md
    §"Design: preflight, launcher and depletion policy (CLD-M3)"

**Subsystem Config Type**: `CloudConfig`

### 6c. Breakage Reports (ah-config-types, ah-breakage-report crates)

**Primary Crate**: `ah-config-types` (`BreakageReportsConfig`, `resolve_breakage_reports`);
consumed only by `ah-breakage-report`'s `client` feature (`client::ConsentGate`), which the
device daemon runs (milestone BI5b)

Configuration keys (all security-critical; a repository scope may only make them stricter):

- `breakage-reports.enabled` (boolean, default `false`) - Send breakage reports to the Agent
  Harbor maintainers; needs the operator's consent receipt as well. Pinnable off with
  `enforced = ["breakage-reports.enabled"]`
  - **Sources**: Breakage-Ingestion-API.md §"Configuration keys", Configuration.md
    §"`[breakage-reports]` Section"
- `breakage-reports.dry-run` (boolean, default `false`) - Build, aggregate and log, never send
  - **Sources**: Breakage-Ingestion-API.md §"Configuration keys"
- `breakage-reports.endpoint` (string, no default yet) - The ingest report route; trusted
  scopes only
  - **Sources**: Breakage-Ingestion-API.md §"Configuration keys", §"Open Questions" (1)
- `breakage-reports.subsystems` (array of strings, default every registered subsystem) -
  Subsystems allowed to report
  - **Sources**: Breakage-Ingestion-API.md §"Configuration keys"
- ENV (read by hand, disable only): `AH_DISABLE_BREAKAGE_REPORTS` (any value), `DO_NOT_TRACK=1`

**Subsystem Config Type**: `BreakageReportsConfig`

### 6d. Screen Activity Capture (ah-config-types, ah-screen-activity, ah-cli crates)

**Primary Crate**: `ah-config-types` (`ScreenActivityConfig`,
`CaptureExclusionConfig::from_layers`); consumed by `ah desktop snapshot` and
`ah desktop detect-windows` (`ah-cli`), which build an
`ah_screen_activity::exclusions::ExclusionPolicy` from it (milestone SDS15)

Configuration keys (all security-critical; a repository or workspace scope may only make them
stricter):

- `screen-activity.paused` (boolean, default `false`; `BoolSafe(true)`) - No capture building
  block reads the screen while true
  - **Sources**: Screen-Activity-Archive.md §"Capture building blocks as implemented (SDS15)",
    Configuration.md §"`[screen-activity]` Section"
- `screen-activity.exclusions.deny-apps` (array of strings, default empty; `GrowIsTightening`) -
  Applications never captured
  - **Sources**: Screen-Activity-Archive.md §"Capture building blocks as implemented (SDS15)"
- `screen-activity.exclusions.deny-urls` (array of strings, default empty; `GrowIsTightening`) -
  Browser windows never captured, by URL pattern
  - **Sources**: Screen-Activity-Archive.md §"Capture building blocks as implemented (SDS15)"

**Subsystem Config Type**: `ScreenActivityConfig`

### 6e. LLM Traffic Capture in AHR (ah-config-types, llm-api-proxy, ah-cli, ah-tui crates)

**Primary Crate**: `ah-config-types` (`MonitoringConfig`, `AhrTrafficCapture::resolve`);
read through the policy floor by `ah-cli`'s capture launcher, enforced by `llm-api-proxy`
(`traffic_capture`), written by the recorder (`ah agent record`)

Configuration keys (under `[monitoring]`; both security-critical):

- `monitoring.record-llm-traffic-in-ahr` (boolean, default `false`) - Keep every request and
  response the agent exchanges through the LLM proxy, redacted, in the session's AHR file,
  linked to its `LlmRequest` events. Only a trusted scope can turn it on; refused under a
  third-party grant with `ahr_raw_body_capture_forbidden`
  - **CLI** (proxy): `--record-llm-traffic-in-ahr`
  - **Sources**: Halt-Discovery.md §"LLM traffic capture in AHR", Configuration.md
    §"`[monitoring]` Section"
- `monitoring.llm-traffic-max-bytes` (byte size, default `"2GiB"`) - Per-session cap on the
  capture; reaching it stops the capture and records an `LlmTrafficCapReached` notice
  - **CLI** (proxy): `--llm-traffic-max-bytes`
  - **Sources**: Halt-Discovery.md §"LLM traffic capture in AHR"

**Subsystem Config Type**: `MonitoringConfig`

### 6f. Session Silence Detection (ah-command-trace-server, llm-api-proxy, ah-tui crates)

**Primary Crate**: `ah-command-trace-server` (`ProxySilenceSettings`, `settings_notices`);
passed to the proxy by `ah-cli`'s capture launcher, detected by `llm-api-proxy`
(`silence`), decided and recorded by the recorder (`ah agent record`)

Configuration keys (under `[anti_halting.proxy_silence]`; `on_silence` is
security-critical, the other three are not). The underscore spelling is the only
one accepted, because the policy floor matches the literal dotted path:

- `anti_halting.proxy_silence.enabled` (boolean, default `true`, Halt-Discovery HD-REQ8) -
  Watch the session for silence: when the proxy has seen no LLM request for `threshold`,
  classify the silence by how the last exchange ended and raise one incident per silent
  period
  - **CLI** (proxy): `--proxy-silence-threshold` (its presence is the switch)
  - **Sources**: Halt-Discovery.md §"Session silence detection", Configuration.md
    §"`[anti_halting.proxy_silence]` Section"
- `anti_halting.proxy_silence.threshold` (duration text, default `"10m"`) - How long without
  an LLM request before the session counts as silent; needs a unit, a bare number is refused
  - **CLI** (proxy): `--proxy-silence-threshold`
  - **Sources**: Halt-Discovery.md §"Session silence detection"
- `anti_halting.proxy_silence.on_silence` (`"notify"` | `"investigate"`, default `"notify"`) -
  What to do with a silence incident; `investigate` launches an investigating session
  (Halt-Discovery H4). **Security-critical**: the lattice is `investigate` → `notify`
  with `notify` the safe rung, so only a trusted scope may ask for `investigate`
  - **CLI** (proxy): `--proxy-silence-on` (passed only for an action this build performs)
  - **Sources**: Halt-Discovery.md §"Session silence detection", §"Investigation of
    silent sessions", Configuration.md §"Security-critical keys and the monotonic policy
    floor"
- `anti_halting.proxy_silence.unattended_only` (boolean, default `true`) - Suppress a
  `turn_ended` silence in an attended session; a human who typed after the turn ended
  suppresses it in any case
  - **CLI** (proxy): `--proxy-silence-unattended-only`
  - **Sources**: Halt-Discovery.md §"Session silence detection"

Configuration keys under `[anti_halting.proxy_silence.investigator]`, read only when
`on_silence = "investigate"` and therefore behind that key's floor. The **whole subsection**
is read from trusted scopes only — the `repo`, `repo-user` and un-enrolled workspace-file
layers are dropped from it — rather than each key carrying a floor, so a key added here
later is covered on the day it is added. That is the subsection's rule because each of these
keys shapes what `on_silence`'s floor exists to bound: `issue_repository` becomes a
writable sandbox carve-out, `agent` decides what runs, and `max_concurrent`, `cooldown`
and `time_budget` can each suppress the investigation outright. Underscores only, for the
same reason as the parent table. They do not travel through the proxy — the launcher
resolves and floors them and passes them to the recorder, which owns the launch:

- `anti_halting.proxy_silence.investigator.agent` (string, default `"claude"`) - The agent
  that investigates; an allowlist of the direct launchers (`claude`, `codex`, `goose`,
  `grok`, `muse`, `opencode`), each sandboxed by default. A value outside it falls back to
  the default; `ah agent start` is deliberately not on the list
  - **CLI** (recorder): `--silence-investigator` (the whole table, as JSON)
  - **Sources**: Halt-Discovery.md §"Investigation of silent sessions"
- `anti_halting.proxy_silence.investigator.model` (string, default `""`) - The model it
  runs; empty leaves the agent's own
  - **CLI** (recorder): `--silence-investigator`
  - **Sources**: Halt-Discovery.md §"Investigation of silent sessions"
- `anti_halting.proxy_silence.investigator.max_concurrent` (integer, default `1`) - How many
  investigations of **one** stalled session may run at once
  - **CLI** (recorder): `--silence-investigator`
  - **Sources**: Halt-Discovery.md §"Investigation of silent sessions"
- `anti_halting.proxy_silence.investigator.cooldown` (duration text, default `"1h"`) - How
  long after an investigation of this session before another may start; needs a unit
  - **CLI** (recorder): `--silence-investigator`
  - **Sources**: Halt-Discovery.md §"Investigation of silent sessions"
- `anti_halting.proxy_silence.investigator.time_budget` (duration text, default `"30m"`) -
  How long an investigation may run before it is stopped and recorded as `inconclusive`;
  needs a unit
  - **CLI** (recorder): `--silence-investigator`
  - **Sources**: Halt-Discovery.md §"Investigation of silent sessions"
- `anti_halting.proxy_silence.investigator.issue_repository` (string, default `""`) - Where
  bug reports are filed; empty files none rather than guessing a repository. Tilde-expanded,
  and required to be absolute after expansion — the value becomes a writable carve-out, and
  a relative one would point the carve-out and the task at different places
  - **CLI** (recorder): `--silence-investigator`
  - **Sources**: Halt-Discovery.md §"Investigation of silent sessions",
    ah-lib/guides/Recording-Issues.md
- `anti_halting.proxy_silence.investigator.prompt_file` (string, default `""`,
  Halt-Discovery HD-REQ9) - A file of the operator's instructions, added to the
  investigation's task after Agent Harbor's own (which it does not lift); empty adds none.
  Tilde-expanded and absolute; a regular UTF-8 file with no NUL byte, not only whitespace,
  at most 32 KiB. Read by the
  launcher at launch, where an unusable file is reported naming the key and the session's
  silences are only notified, and by the recorder for each investigation
  - **CLI** (recorder): `--silence-investigator`
  - **Sources**: Halt-Discovery.md §"The operator's prompt file"

**Subsystem Config Type**: `ProxySilenceSettings` and `InvestigatorSettings` (inside
`AntiHaltingSettings`)

### 6f1. Overload Resume (ah-command-trace-server, ah-recorder, ah-cli, ah-tui crates)

**Primary Crate**: `ah-command-trace-server` (`OverloadResumeSettings`, `settings_notices`);
handed to the recorder by `ah-cli` (`live_anti_halting::overload_resume_config`, for
`ah agent record` and the direct launchers) as `ah_recorder::overload_resume::OverloadResumeConfig`,
which the recorder's overload-resume rule runs under

Configuration keys (under `[anti_halting.overload_resume]`; `max_attempts`, `prompt` and
`max_hold` are read from trusted scopes only by `ah-cli`'s `security_floor::floor_overload_resume`, the same
mechanism as the investigator subsection: a repository's value is ignored and reported). The
underscore spelling is the only one accepted, because the floor matches the literal dotted
path. A refused value makes `[anti_halting]` unusable, and the recorder then runs with the
defaults and says so:

- `anti_halting.overload_resume.max_attempts` (integer, default `1000`) - Scheduled wakes an
  overload-resume episode may take before it closes as `attempts_exhausted`; `0` disables
  overload resume, and a turn that ends after a hand-off then opens no episode. Trusted scopes
  only
  - **Sources**: Halt-Discovery.md §"Resuming after an overload the proxy could not absorb"
    (HD-REQ6), Configuration.md §"`[anti_halting.overload_resume]` Section"
- `anti_halting.overload_resume.first_interval` (duration text, default `"2m"`) - The first
  wait after the stopped turn; the wait doubles after each wake. Needs a unit (a bare number
  is refused) and must be longer than zero and no longer than `max_interval`
  - **Sources**: Halt-Discovery.md §"The recorder resumes the session" (Schedule)
- `anti_halting.overload_resume.max_interval` (duration text, default `"15m"`) - The longest
  wait; the schedule stays at it once the doubling reaches it. Needs a unit
  - **Sources**: Halt-Discovery.md §"The recorder resumes the session" (Schedule)
- `anti_halting.overload_resume.prompt` (string, default `"The session was interrupted due to
Codex server overload. Please resume all work. (Sent automatically by Agent Harbor.)"`) -
  What the recorder types into the session to resume it; must not be empty. Trusted scopes
  only
  - **Sources**: Halt-Discovery.md §"The recorder resumes the session" (Resume)
- `anti_halting.overload_resume.max_hold` (duration text, default `"60m"`) - The longest the
  capture proxy holds one agent turn in total on provider overloads, across the agent's
  re-sends; past it each overload is handed back at once and the resume schedule takes over.
  Counted afresh for each turn the recorder begins (its resume prompt, a human's input).
  Needs a unit and must be at least 1ms. Not read by the recorder's schedule: `ah agent
record` declares it to the capture proxy of the command it records
  (`AH_OVERLOAD_MAX_TURN_HOLD_MS`, `llm-api-proxy`'s `OverloadPolicy::max_turn_hold_ms`), and
  only while the resume is on. Trusted scopes only
  - **Sources**: Halt-Discovery.md §"One turn's hold is capped" (HD-REQ7)

**Subsystem Config Type**: `OverloadResumeSettings` (inside `AntiHaltingSettings`)

### 6g. Repository State Fetcher (ah-config-types, ah-repository-fetcher, ah-rest-server, ah-cli crates)

**Primary Crate**: `ah-config-types` (`RepositoryFetcherConfig`, its `validate`, and
`resolve_repository_fetcher`); applied to `ah_repository_fetcher::FetcherConfig` by
`ah_rest_server::repository_fetcher::apply_repository_fetcher_settings`, which both the REST
server's TOML file (`[repository-fetcher]`, unknown keys refused) and the daemon's own
configuration (`ah-cli` `repository_fetcher_config`) go through (milestone RSF-M1 stage 4)

Configuration keys (all security-critical, `TrustedScopesOnly`; `host` scope,
[Key scopes](#key-scopes): the loader admits the section only from the system, managed and user
files and reports every refused value in `ah config --explain-security`). Durations are
strings in the configuration duration syntax and must be positive:

- `repository-fetcher.enabled` (boolean, default `true`) - Background fetching; off, the
  model keeps its last state and `ah workspace repos` marks it as not being refreshed
- `repository-fetcher.interval` (duration, default `5m` daemon, `1m` server) - Round interval
  of an active remote
- `repository-fetcher.dormant-interval` (duration, default `1h`) - Round interval of a dormant
  remote
- `repository-fetcher.active-window` (duration, default `7d`) - How recently a checkout must
  have been used for its remotes to be active
- `repository-fetcher.max-concurrent` (integer ≥ 1, default `4`) - Rounds at once
- `repository-fetcher.max-per-host` (integer ≥ 1, default `2`) - Rounds at once against one
  host
- `repository-fetcher.probe-timeout` (duration, default `60s`) - Probe limit; also the longest
  wait for a Reprobuild pool's lock
- `repository-fetcher.fetch-timeout` (duration, default `10m`) - Fetch limit
- `repository-fetcher.max-backoff` (duration, default `1h`) - Longest wait after failures
- `repository-fetcher.filter` (`blob:none` | `none`, default `blob:none` daemon, `none`
  server) - Partial-clone filter of daemon-owned mirrors
- `repository-fetcher.exclude` (array of globs, default empty) - Remotes (canonical form) or
  local paths never fetched; each glob is compiled when the section is read
- `repository-fetcher.mirror-retention` (duration, default `30d`) - When an unused mirror, or
  the fetcher's refs in a Reprobuild pool, is deleted
- `repository-fetcher.mirror-location` (`daemon` | `reprobuild-clones`, default `daemon`) -
  Where remotes are fetched; a multi-tenant server refuses to start with `reprobuild-clones`
- `repository-fetcher.reprobuild-clones-root` (absolute path, default Reprobuild's cache-root
  resolution) - The `…/reprobuild/clones` directory
  - **Sources** (every key): Configuration.md §"`[repository-fetcher]` Section",
    Repository-State-Fetcher.md §"Configuration", §"Reprobuild clone-cache mode"

A malformed or out-of-range value stops the REST server; in the daemon it turns the fetcher
off (logged with the key) and the rest of the daemon runs.

**Subsystem Config Type**: `RepositoryFetcherConfig` → `RepositoryFetcherSettings` →
`ah_repository_fetcher::FetcherConfig` (`ServerConfig::repository_fetcher`)

### 6h. Periodic badge merge detector (ah-config-types, ah-rest-server, ah-cli crates)

**Primary Crate**: `ah-config-types` (`BadgesConfig`, its `validate`, `resolve_badges`, over the
shared machine-wide reader `host_section`); applied to
`ah_rest_server::badge_periodic_merge::DetectorSettings` by `with_badges_settings`, which the REST
server's TOML file (`[badges]`, unknown keys refused) and the daemon's own configuration
(`ah-cli` `badges_config`) both use (badge milestone M6, D7; approved 2026-11-26 by operator, relayed by fm-mgr)

Configuration keys (both security-critical, `TrustedScopesOnly`; `host` scope, [Key scopes](#key-scopes):
the loader admits the section only from the system, managed and user files):

- `badges.merge-detector-interval` (duration, default `1m`, at least `10s`) - Cadence of the
  detector's full pass, candidate refresh and delivery retries
- `badges.merge-detector-lookback` (duration, default `90d`, positive, at most `90d`) - The oldest
  request watched, by when a session first opened it
  - **Sources** (both keys): Configuration.md §"`[badges]` Section", Public-Telemetry-Badges.md §1
    item 5 "Periodic detection"

A malformed or out-of-range value stops the standalone REST server; in the daemon and `ah server
start` it turns only the detector off (logged with the key).

**Subsystem Config Type**: `BadgesConfig` → `BadgesSettings` → `DetectorSettings`
(`ServerConfig::badge_merge_detector`)

### 6i. VCS activity metrics (ah-config-types, ah-vcs-activity, ah-rest-server, ah-cli crates)

**Primary Crate**: `ah-config-types` (`VcsActivityMetricsConfig`, its `validate`,
`resolve_vcs_activity_metrics`, over the shared machine-wide reader `host_section`); applied to
`ah_vcs_activity::EngineSettings` by `with_config`, which the REST server's TOML file
(`[vcs-activity-metrics]`, unknown keys refused) and the daemon's own configuration (`ah-cli`
`vcs_activity_config`) both use (VAM-M1, VAM-M2, VAM-M3 and VAM-M4; approved 2026-11-29 by operator, relayed by fm-mgr)

Configuration keys (all security-critical, `TrustedScopesOnly`; `host` scope, [Key scopes](#key-scopes):
the loader admits the section only from the system, managed and user files):

- `vcs-activity-metrics.enabled` (bool, default `false`) - Count at all, the local report included
- `vcs-activity-metrics.include-repos` (array of globs, default `["**"]`) - Repositories counted
- `vcs-activity-metrics.exclude-repos` (array of globs, default `[]`) - Repositories never counted
- `vcs-activity-metrics.max-commits-per-pass` (integer 1 to 100000, default `2000`) - Commits a pass
  reads
- `vcs-activity-metrics.min-pass-interval` (duration, default `5m`, at least `10s`) - Least time
  between passes
- `vcs-activity-metrics.export` (array of `otlp`, default `[]`; `prometheus` refused until VAM-M5)
  - Surfaces the series go to (VAM-M2)
- `vcs-activity-metrics.refresh-interval` (duration, default `60s`, at least `5s`, below `5m`) -
  Re-recording interval of unchanged exported series (VAM-M2)
- `vcs-activity-metrics.max-series` (integer at least 1, default `20000`) - Per-author series
  exported (VAM-M2)
- `vcs-activity-metrics.unresolved-authors` (`email` | `other` | `drop`, default `email`) - Label of
  an author no registry entry names (VAM-M2)
- `vcs-activity-metrics.include-authors` (array of globs, default `["*"]`) - Author labels exported
  (VAM-M2)
- `vcs-activity-metrics.exclude-authors` (array of globs, default `[]`) - Author labels never
  exported (VAM-M2)
- `vcs-activity-metrics.authors.<key>` (table of `display-name`, `emails`, `openpgp-keys`,
  `ssh-keys`, `forge-accounts`; default none) - Authors of the registry's configuration source,
  normalized and checked by `VcsActivityAuthorConfig` (`ConfiguredAuthor`); one templated key
  `vcs-activity-metrics.authors.*`; layers merge author by author (VAM-M3)
- `vcs-activity-metrics.forge-import` (bool, default `false`) - The forge import of accounts, public
  signing keys and the token's verified emails (VAM-M4)
- `vcs-activity-metrics.forge-import-max-requests` (integer 1 to 5000, default `100`) - Requests one
  import run sends each forge (VAM-M4)
- `vcs-activity-metrics.forge-import-github-api-url`, `vcs-activity-metrics.forge-import-gitlab-api-url`
  (URL, `https://` or loopback `http://`, default the forge's API) - Where each forge's requests and
  token go (VAM-M4)
- `vcs-activity-metrics.forge-import-github-token-env`, `-github-token-file`,
  `vcs-activity-metrics.forge-import-gitlab-token-env`, `-gitlab-token-file` (variable name, or
  absolute or `~/` path; default none) - Each forge's token reference (`TokenReference`), at most one
  of the pair, the pair replaced whole by a higher layer (VAM-M4)
  - **Sources** (all keys): Configuration.md §"`[vcs-activity-metrics]` Section",
    VCS-Activity-Metrics.md § "Configuration"

A malformed or out-of-range value stops the standalone REST server; in the daemon and `ah server
start` it turns only the consumer off (logged with the key). A multi-tenant server refuses
`enabled = true` and `forge-import = true`.

**Subsystem Config Type**: `VcsActivityMetricsConfig` → `VcsActivityMetricsSettings` →
`EngineSettings` (`ServerConfig::vcs_activity_metrics`)

### 6j. Session Supervision (ah-session-supervision, ah-cli, ah-tui crates)

**Primary Crate**: `ah-session-supervision` (`runner_settings::RunnerSupervisionSettings`:
parsing, bounds and the runner flags); the daemon reads the `host` keys in `ah-cli`
(`daemon::supervision_settings`) and hands them to each runner it starts as `ah agent record`
flags (`ah-tui` `RecordArgs`); `supervision.launch` is read by `ah-cli`
(`supervised_cli_launch`); the four recovery keys are read by the daemon's supervisor, which
hands them to no runner. Spec: Configuration.md § "`[supervision]` Section",
Agent-Session-Supervision.md §3.2 and §3.3 (operator decision 2026-11-26), §4 and SS-19
(operator decisions 2026-12-09).

Configuration keys:

- `supervision.launch` (boolean, default `false`, target `true` on Linux (operator decision
  2026-12-10); scope `task`; flags `--supervised`, `--unsupervised`) - Launch a direct
  launcher's session through the daemon's supervised launch. Test:
  `supervised_cli_launch::tests::the_launch_key_is_read_as_a_boolean`
- `supervision.report-spool` (boolean, default `false`; scope `host`; runner flag
  `--report-spool`) - Spool runner reports to disk
- `supervision.report-spool-max-bytes` (integer, default `65536`; scope `host`; runner flag
  `--report-spool-max-bytes`) - The spool's cap, 4096 to 16777216
- `supervision.report-spool-dir` (absolute path, default beside the runner manifest; scope
  `host`; runner flag `--report-spool-dir`) - Where spool files live
- `supervision.heartbeat-interval` (duration, default `5s`; scope `host`; runner flag
  `--heartbeat-interval`) - Heartbeat cadence, 1 s to 30 s
- `supervision.stale-after` (duration, default three intervals; scope `host`; no flag) - When a
  runner is stale, at least two intervals and under 120 s
- `supervision.report-spool-retention` (duration, default `7d`; scope `host`; no flag) - Age
  after which rehydration removes an undelivered spool of a terminal session (manager
  decision 2026-11-26, not yet seen by the operator)
- `supervision.retain-one-off-keys` (boolean, default `true`; scope `host`; no flag) - The permit
  to hold a launch's one-off provider key in the vault for recovery; admin-pinnable (operator
  decision 2026-12-10; Agent-Session-Supervision.md §3.1 rule 3) and org-scoped (operator
  decision 2026-12-18). Not yet read by any crate (M4 deliverable 10)
- `supervision.recovery-max-attempts` (integer, default `3`; scope `host`; no flag) - Automatic
  recovery attempts in a row before recovery is blocked (Agent-Session-Supervision.md SS-19),
  1 to 20 (bounds proposed by sup-recover; the operator approved the defaults on 2026-12-09)
- `supervision.recovery-backoff-initial` (duration, default `5s`; scope `host`; no flag) - The
  delay after the first failed recovery attempt, doubled after each further one with full
  jitter (SS-19), 1 s to 5 min (bounds proposed by sup-recover; the operator approved the
  defaults on 2026-12-09)
- `supervision.recovery-backoff-max` (duration, default `5m`; scope `host`; no flag) - The cap on
  the recovery backoff, and how long a recovered execution stays live before its attempt count
  resets (SS-19), at least the initial delay and at most 1 h (bounds proposed by sup-recover;
  the operator approved the defaults on 2026-12-09)
- `supervision.reconcile-interval` (duration, default `30s`; scope `host`; no flag) - The
  periodic supervisor pass (Agent-Session-Supervision.md §4), 5 s to 10 min

Tests of the `host` keys: `runner_settings::tests` (defaults, each key, `ah config set` strings,
bounds, the flag round trip) and `ah-cli` `daemon::supervision_settings::tests`. Not a key: the
runner's `--execution-epoch`, the daemon-to-runner hand-off of the launch fence's epoch. The
four recovery keys have no reader or test yet (milestone M5a,
Agent-Session-Supervision.milestones.org deliverable 8).

### Fleet Configuration

- `[[fleet]]` entries with name and member arrays
- Each member has `type` ("container"|"remote"), `profile` (sandbox profile name), `url` (remote server URL)

### Server Configuration

- `[[server]]` entries with name and url for remote server aliases

### REST Server TOML (ah-rest-server crate)

**Primary Crate**: `ah-rest-server` (read from `ah-rest-server --config`, not the
layered `ah` configuration)

Configuration keys:

- `workspace-feed.fetch-allow` (array of strings: host names, IP addresses, CIDR
  networks) - Non-global destinations a multi-tenant workspace feed sweep may fetch
  tenant repositories from; empty by default, so only globally routable addresses are
  reached. A malformed entry stops the server.
  - **Sources**: Configuration.md §"`[workspace-feed]` Section (server)",
    Hosted-Tenant-Isolation.md §"The server's network position", Workspace-Feed.md
    §"What the feed carries"

**Subsystem Config Type**: `TomlWorkspaceFeedConfig` → `ServerConfig::workspace_feed_fetch_allow`

- `named-starting-points.state-dir` (absolute path; required to enable the section),
  `named-starting-points.environment` (identifier, default `local`) and
  `named-starting-points.refresh-cadence-secs` (positive integer, default 900) - Start the
  named starting-point maintenance worker, which keeps the named starting points of enrolled
  workspaces prepared and current; absent, no worker runs. A malformed value stops the server.
  - **Sources**: Configuration.md §"`[named-starting-points]` Section (server)",
    Named-Starting-Points.md §"Preparation" ("What triggers maintenance")

**Subsystem Config Type**: `TomlNamedStartingPointsConfig` → `ServerConfig::named_starting_points`

- `llm-proxy.allow-plain-http` (boolean, default `false`) - Issue device and service proxy
  tokens to requests that reached the server over plain HTTP from another host (otherwise
  `403 llm_proxy_plain_http_refused`). `ah-rest-server` reads it from its `--config` TOML file;
  `ah server start` from the system or user `ah` configuration, environment or command line
  (never from a repository, workspace or database layer)
  - **Sources**: Configuration.md §"`[llm-proxy]` Section (server)", Remote-LLM-Proxy-Trust.md
    §"Device authentication" (decision Q29), REST-Service/API.md §"Remote LLM Proxy"
- `llm-proxy.persist-usage` (boolean, default `false`) - Commit each usage record the remote
  proxy posts as a database row before answering the post, so a hub restart loses none; off,
  the records are kept in memory only. A highly available hub needs it on. Read from the same
  layers as `llm-proxy.allow-plain-http`
  - **Sources**: Configuration.md §"`[llm-proxy]` Section (server)", LLM-Request-Capture.md
    LRC-REQ7, REST-Service/API.md §"Remote LLM Proxy" (`POST /api/v1/llm-proxy/usage`)
- `llm-proxy.usage-retention-days` (integer ≥ 1, default 30) - With `persist-usage` on, the days
  a stored usage record is kept after it was written
  - **Sources**: Configuration.md §"`[llm-proxy]` Section (server)", LLM-Request-Capture.md
    LRC-REQ7

- `llm-proxy.capture-dir` (string, absolute path; default the user's cache directory,
  `~/.cache/agent-harbor/request-capture` on Linux) - The root of the local capture directories,
  one per session. Exported as `AH_REQUEST_CAPTURE_ROOT`. Read from the operator's layers only
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", LLM-Request-Capture.md LRC-REQ8
- `llm-proxy.capture-max-bytes` (integer ≥ 1, default 2147483648) - The cap on the bodies a
  session's capture directory keeps for the recorder's fallback; oldest evicted first, each
  logged. Exported as `AH_REQUEST_CAPTURE_MAX_BYTES`; passed as `raw-tls-mitm-launch
--capture-dir-max-bytes`. Read from the operator's layers only
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", LLM-Request-Capture.md LRC-REQ8
- `llm-proxy.capture-total-max-bytes` (integer ≥ 1, default 10737418240, pending the operator's
  decision) - The cap on every session's capture directory under the root together; past it
  each launch removes the oldest closed sessions' directories first, each logged, never a live
  one. Exported as `AH_REQUEST_CAPTURE_TOTAL_MAX_BYTES`. Read from the operator's layers only
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", LLM-Request-Capture.md LRC-REQ9
- `llm-proxy.capture-retention-days` (integer ≥ 1, default 30) - The days a closed session's
  capture directory is kept after its last write; the next launch removes it. Exported as
  `AH_REQUEST_CAPTURE_RETENTION_DAYS`. Read from the operator's layers only
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", LLM-Request-Capture.md LRC-REQ8
- `llm-proxy.request-fixtures` (boolean, default `false`) - Keep each request's whole body in
  the session's `requests.jsonl` (`raw-tls-mitm-launch --request-fixtures`), and write the
  per-request `plaintext/` files (`--plaintext-artifacts`), which an ordinary session never writes. Exported as
  `AH_REQUEST_FIXTURES`. Read from the operator's layers only; refused under a third-party grant
  - **Sources**: Configuration.md §"`[llm-proxy]` Section", LLM-Request-Capture.md LRC-REQ8,
    Agent-Request-Fixtures.md

**Subsystem Config Type**: `TomlLlmProxyConfig` → `ServerConfig::llm_proxy_allow_plain_http`,
`ServerConfig::llm_proxy_persist_usage`, `ServerConfig::llm_proxy_usage_retention_days`

- `usage-summary.keep-alive-millis` (integer, default `15000`, positive) - Retained for existing
  configuration files; it has no effect since the usage-summary stream was removed.
  `ah-rest-server` still reads it from its `--config` TOML file
  - **Sources**: Configuration.md §"`[usage-summary]` Section (server)", REST-Service/API.md
    §"Session watch streams"

**Subsystem Config Type**: `TomlUsageSummaryConfig` → `ServerConfig::usage_summary_keep_alive_millis`

## Key scopes

The scope of every configuration key
([Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys)),
as `ah_config_types::key_scopes::KEY_SCOPES` declares it. A row names a key
or a section; a key takes the row of the longest prefix that matches it, so a
section's row covers its keys unless a longer row names one, and a `*`
segment stands for one name of a table keyed by name. Process input (the
reading process's environment, `--config` and flags) applies to the `host`
and `host-narrowable` keys only. Every key the configuration schema describes
and every security-critical key matches a row (tested by `config-core`'s
`tests/key_scopes.rs`). (approval: pending: the classification.)

| Key or section                                      | Scope             | Process input                                   | Narrowing   | Org-scoped |
| --------------------------------------------------- | ----------------- | ----------------------------------------------- | ----------- | ---------- |
| `badges`                                            | `host`            | not admitted                                    | —           | —          |
| `cloud.aws`                                         | `host`            | not admitted                                    | —           | —          |
| `cloud.public-address`                              | `host`            | not admitted                                    | —           | —          |
| `credentials.account-limits`                        | `host`            | not admitted                                    | —           | —          |
| `credentials.account-limits.probe.enabled`          | `host-narrowable` | not admitted                                    | turn off    | yes        |
| `credentials.account-limits.probe.exclude-accounts` | `host-narrowable` | not admitted                                    | add entries | yes        |
| `daemon`                                            | `host`            | not admitted                                    | —           | —          |
| `daemon.idle-timeout-secs`                          | `host`            | admitted: `ah server start --idle-timeout` flag | —           | —          |
| `enrollment`                                        | `host`            | not admitted                                    | —           | —          |
| `fleet-balance`                                     | `host`            | admitted: AH*FLEET_BALANCE*\* environment       | —           | —          |
| `inbox`                                             | `host`            | not admitted                                    | —           | —          |
| `network.quic-handshake-timeout`                    | `host`            | not admitted                                    | —           | —          |
| `repository-fetcher`                                | `host`            | not admitted                                    | —           | —          |
| `repository-fetcher.enabled`                        | `host`            | not admitted                                    | —           | yes        |
| `repository-fetcher.exclude`                        | `host-narrowable` | not admitted                                    | add entries | yes        |
| `servers.*.device_name`                             | `host`            | not admitted                                    | —           | —          |
| `servers.*.enroll`                                  | `host`            | not admitted                                    | —           | —          |
| `servers.*.join_vault`                              | `host`            | not admitted                                    | —           | —          |
| `servers.*.vault_fingerprint`                       | `host`            | not admitted                                    | —           | —          |
| `supervision`                                       | `host`            | not admitted                                    | —           | —          |
| `supervision.retain-one-off-keys`                   | `host`            | not admitted                                    | —           | yes        |
| `user-config-location`                              | `host`            | admitted: AH_USER_CONFIG_LOCATION               | —           | —          |
| `vcs-activity-metrics`                              | `host`            | not admitted                                    | —           | —          |
| `agent-config`                                      | `task`            | —                                               | —           | —          |
| `agent-session-user`                                | `task`            | —                                               | —           | —          |
| `anti-halting`                                      | `task`            | —                                               | —           | —          |
| `anti_halting`                                      | `task`            | —                                               | —           | —          |
| `areq-ledger`                                       | `task`            | —                                               | —           | —          |
| `branch`                                            | `task`            | —                                               | —           | —          |
| `breakage-reports`                                  | `task`            | —                                               | —           | —          |
| `browser-automation`                                | `task`            | —                                               | —           | —          |
| `browser-profile`                                   | `task`            | —                                               | —           | —          |
| `capability_policy`                                 | `task`            | —                                               | —           | —          |
| `captcha-solver`                                    | `task`            | —                                               | —           | —          |
| `chatgpt-username`                                  | `task`            | —                                               | —           | —          |
| `cloud`                                             | `task`            | —                                               | —           | —          |
| `codex-workspace`                                   | `task`            | —                                               | —           | —          |
| `credentials`                                       | `task`            | —                                               | —           | —          |
| `data-sources`                                      | `task`            | —                                               | —           | —          |
| `default-agents`                                    | `task`            | —                                               | —           | —          |
| `enforced`                                          | `task`            | —                                               | —           | —          |
| `execution-profiles`                                | `task`            | —                                               | —           | —          |
| `execution-profiles.*.sudo`                         | `task`            | — (no workspace or repository layer)            | —           | —          |
| `execution-profiles.*.sandbox.sudo`                 | `task`            | — (no workspace or repository layer)            | —           | —          |
| `experimental`                                      | `task`            | —                                               | —           | —          |
| `experimental-features`                             | `task`            | —                                               | —           | —          |
| `extensions`                                        | `task`            | —                                               | —           | —          |
| `fleet`                                             | `task`            | —                                               | —           | —          |
| `fleet_manager`                                     | `task`            | —                                               | —           | —          |
| `history`                                           | `task`            | —                                               | —           | —          |
| `history-accounts`                                  | `task`            | —                                               | —           | —          |
| `import`                                            | `task`            | —                                               | —           | —          |
| `inbound-email`                                     | `task`            | —                                               | —           | —          |
| `inbox.default-priority`                            | `task`            | —                                               | —           | —          |
| `intents`                                           | `task`            | —                                               | —           | —          |
| `llm-provider`                                      | `task`            | —                                               | —           | —          |
| `llm-providers`                                     | `task`            | —                                               | —           | —          |
| `llm-proxy`                                         | `task`            | —                                               | —           | —          |
| `log-level`                                         | `task`            | —                                               | —           | —          |
| `manager`                                           | `task`            | —                                               | —           | —          |
| `manager_agent`                                     | `task`            | —                                               | —           | —          |
| `milestones`                                        | `task`            | —                                               | —           | —          |
| `monitoring`                                        | `task`            | —                                               | —           | —          |
| `network`                                           | `task`            | —                                               | —           | —          |
| `notifications`                                     | `task`            | —                                               | —           | —          |
| `org`                                               | `task`            | —                                               | —           | —          |
| `plugin-host`                                       | `task`            | —                                               | —           | —          |
| `project-materializers`                             | `task`            | —                                               | —           | —          |
| `remote-server`                                     | `task`            | —                                               | —           | —          |
| `rendezvous`                                        | `task`            | —                                               | —           | —          |
| `repo`                                              | `task`            | —                                               | —           | —          |
| `research`                                          | `task`            | —                                               | —           | —          |
| `sandbox`                                           | `task`            | —                                               | —           | —          |
| `sandbox.sudo`                                      | `task`            | — (no workspace or repository layer)            | —           | —          |
| `sandbox-profile`                                   | `task`            | —                                               | —           | —          |
| `sandbox-profiles`                                  | `task`            | —                                               | —           | —          |
| `screen-activity`                                   | `task`            | —                                               | —           | —          |
| `secret-shielding`                                  | `task`            | —                                               | —           | —          |
| `semantic-index`                                    | `task`            | —                                               | —           | —          |
| `server`                                            | `task`            | —                                               | —           | —          |
| `servers`                                           | `task`            | —                                               | —           | —          |
| `service-base-url`                                  | `task`            | —                                               | —           | —          |
| `session`                                           | `task`            | —                                               | —           | —          |
| `sharing`                                           | `task`            | —                                               | —           | —          |
| `spend`                                             | `task`            | —                                               | —           | —          |
| `starting-points`                                   | `task`            | —                                               | —           | —          |
| `step-up`                                           | `task`            | —                                               | —           | —          |
| `sudo`                                              | `task`            | — (no workspace or repository layer)            | —           | —          |
| `supervision.launch`                                | `task`            | —                                               | —           | —          |
| `task`                                              | `task`            | —                                               | —           | —          |
| `telemetry`                                         | `task`            | —                                               | —           | —          |
| `upgrades`                                          | `task`            | —                                               | —           | —          |
| `default-split-mode`                                | `invocation`      | —                                               | —           | —          |
| `editor`                                            | `invocation`      | —                                               | —           | —          |
| `editor-open-command`                               | `invocation`      | —                                               | —           | —          |
| `editor-placement`                                  | `invocation`      | —                                               | —           | —          |
| `fleet-followers`                                   | `invocation`      | —                                               | —           | —          |
| `fleetctl`                                          | `invocation`      | —                                               | —           | —          |
| `keymap`                                            | `invocation`      | —                                               | —           | —          |
| `l10n`                                              | `invocation`      | — (host files only)                             | —           | —          |
| `locale`                                            | `invocation`      | —                                               | —           | —          |
| `multiplexer-navigation`                            | `invocation`      | —                                               | —           | —          |
| `session-viewer`                                    | `invocation`      | —                                               | —           | —          |
| `terminal-multiplexer`                              | `invocation`      | —                                               | —           | —          |
| `tui`                                               | `invocation`      | —                                               | —           | —          |
| `tui-font`                                          | `invocation`      | —                                               | —           | —          |
| `tui-font-style`                                    | `invocation`      | —                                               | —           | —          |
| `tui-user-shell`                                    | `invocation`      | —                                               | —           | —          |
| `ui`                                                | `invocation`      | —                                               | —           | —          |
| `ui-default`                                        | `invocation`      | —                                               | —           | —          |
| `workspace-tools`                                   | `invocation`      | —                                               | —           | —          |

## Implementation Notes

1. **Configuration Loading**: The `ah-cli` crate is responsible for loading configuration from all layers (system, user, repo, repo-user, environment, CLI flags) and creating the unified `Config` struct.

2. **Subsystem Distribution**: Each subsystem receives its typed configuration object during initialization, ensuring type safety and encapsulation.

3. **Schema Validation**: All configuration is validated against the JSON schema in `specs/schemas/config.schema.json`.

4. **Environment Variables**: All keys support `AH_*` prefixed environment variables with underscores instead of dots/dashes, except that a `host` or `host-narrowable` key's environment value is refused unless its scope admits process input ([Key scopes](#key-scopes)).

5. **CLI Flags**: Most keys support `--flag-name` equivalents for command-line override.

## Next Steps

This inventory should be used to:

1. Update the JSON schema if any keys are missing
2. Create the subsystem-specific configuration types in `ah-config-types`
3. Implement configuration loading and distribution in `ah-cli`
4. Add validation and error handling for each subsystem's config

<!-- cspell:words unscannable -->

## AH Configuration

### Overview

- `ah config` subcommand with Git-like interface for reading and updating configuration.
- Schema validation on both config file loading and CLI-based modification.
- Precedence for `~/.config` over `%APPDATA%` on Windows only when both are present.
- Motivation and support for tracking the origin of each configuration value, with use cases such as: debug-level log reporting, enforced setting explanation, and editor pre-fill mes
  sages.

Layered configuration supports system, user, repo, and repo-user scopes. Values can also be supplied via environment variables and CLI flags. See [CLI](CLI.md) for flag mappings.

### Locations (by scope)

- System (OS‑level):
  - Linux: `/etc/agent-harbor/config.toml`
  - macOS: `/Library/Application Support/agent-harbor/config.toml`
  - Windows: `%ProgramData%/agent-harbor/config.toml`
- User:
  - Linux: `$XDG_CONFIG_HOME/agent-harbor/config.toml` or `$HOME/.config/agent-harbor/config.toml`
  - macOS: `$HOME/Library/Application Support/agent-harbor/config.toml`
  - Windows: `%APPDATA%/agent-harbor/config.toml` (precedence is given to `~/.config` when both exist as noted below)
  - Custom (when `AH_HOME` is set): `$AH_HOME/config.toml`
- Repo: `<repo>/.agents/config.toml`
- Repo‑user: `<repo>/.agents/config.user.toml` (ignored by VCS; add to `.gitignore`)

Paths are illustrative; the CLI prints the exact search order in `ah config --explain` and logs them at debug level.

The `AH_HOME` environment variable can override the default user configuration and data directory locations. When set, it changes the user configuration file to `$AH_HOME/config.toml` and the local SQLite database to `$AH_HOME/state.db` (see [State-Persistence.md](State-Persistence.md)).

### Admin‑enforced values

Enterprise deployments may enforce specific keys at the System scope. Enforced values are read‑only to lower scopes. The CLI surfaces enforcement in `ah config <key> --explain` output and prevents writes with a clear error. See the initial rationale in [Configuration](../Initial-Developer-Input/Configuration.md).

Use a single key `ui` (not `ui.default`) to control the default UI.

### Configuration Layers and Precedence

Configuration values are resolved from multiple sources with the following precedence order (highest to lowest):

1. **CLI flags** - Command-line arguments override all other sources
2. **CLI --config** - Additional configuration file specified via `--config` flag
3. **Environment variables** - `AH_*` prefixed variables
4. **Repo-user scope** - `<repo>/.agents/config.user.toml`
5. **Repo scope** - `<repo>/.agents/config.toml`
6. **User scope** - `~/.config/agent-harbor/config.toml` (or `$AH_HOME/config.toml`)
7. **System scope** - `/etc/agent-harbor/config.toml` (or equivalent platform location)

### Security-critical keys and the monotonic policy floor

The precedence order above (CLI > `--config` > ENV > repo-user > repo > user > system)
is correct for **ordinary preferences**, but it is **unsafe for security controls**: it
places CLI flags, `--config`, environment variables, and the repo/repo-user scopes
**above** the System (and org/grant) scopes. A workspace is untrusted input — a malicious
repository can ship an `.agents/config.toml` that sets `[sandbox] mode = "disabled"`,
`allow-network = true`, `sandbox.debug = true`, `rw-paths = ["~/.ssh"]`,
`[secret-shielding] mode = "off"`, or a plaintext request-capture preset, and ordinary
precedence would let that repo scope **relax** the user's secure defaults before any
higher-trust policy (or a third-party grant's stronger invariants) applies.

Configuration keys are therefore split into two classes:

- **Ordinary preferences** — resolved by the normal precedence order above. Examples:
  `ui`, `editor`, `terminal-multiplexer`, `browser-profile`, `log-level`, timeouts.
- **Security-critical keys** — resolved by a **monotonic policy lattice**: a lower-trust
  scope may only make policy **stricter (narrow)**, never **weaker (relax)**. An
  enforced System / org / grant policy is applied **last**, as a **non-overridable
  constraint**, after the ordinary merge. The security-critical set is at least:
  - `[sandbox] mode`, `allow-network`, `debug`, `containers`, `vm`, `allow-kvm`;
  - filesystem mounts — `rw-paths`, `overlay-paths` (adding host read/write is a
    relaxation; `blacklist-paths` may only be _extended_, never shrunk, by a lower scope);
  - `[secret-shielding] mode`, `patterns`, and its `secrets[]` **sources** (see
    [Trust-tiered secret-shielding sources](#trust-tiered-secret-shielding-sources));
  - request-capture / plaintext-artifact writers and `record_llm_bodies`-style options;
  - third-party mode and any monitoring-profile selection;
  - `[network] allow-dynamic-domains` — arming the egress broker lets the agent
    request runtime network domains, which _widens_ egress, so a lower scope may
    only turn it off, never self-grant it (see
    [Sandboxing/Egress-Broker.md](Sandboxing/Egress-Broker.md)).

**Monotonic evaluation.** For a security-critical key, the effective value is the
**most restrictive** value across the scopes that are permitted to set it, and then
clamped by the enforced System/org/grant floor. A lower-trust scope that requests a
_more permissive_ value than an enforced higher-trust value is **ignored** (and, for a
third-party grant, may cause launch refusal — see below). Concretely: `mode = "disabled"`
or `allow-network = true` or `debug = true` or `secret-shielding mode = "off"` requested
from **repo** or **repo-user** scope **cannot** downgrade a stricter user/system value or
a third-party-grant floor; it may only ever be honored if **no** higher-trust scope
mandates something stricter and the session trust class permits it.

**Third-party grants have a hard, non-overridable floor.** When a session runs under a
third-party BYOS grant, the grant applies a **policy floor after config merge** that
**cannot** be relaxed by CLI flags, `--config`, environment variables, or repo/repo-user
config: sandbox enforced (generic `disabled`/`local`/`container` rejected in favor of the
named `third_party_native_minimal_v1` profile), `allow-network` brokered-only,
`debug = false`, secret shielding `!= off`, plaintext writers unreachable, and monitoring
pinned to `third_party_no_store`. A merged config that would violate the floor causes the
launch to be **refused**, never silently downgraded. The normative floor lives in
[Third-Party-Web-Integration.md → Third-party-grant policy floor](../../platform/specs/Third-Party-Web-Integration.md#third-party-grant-policy-floor-non-overridable).

**`ah config --explain-security`.** In addition to `ah config <key> --explain` (which
shows scope resolution and admin-enforcement for a single key), `ah config
--explain-security` prints, for **every** security-critical key: the **requested** value,
the **scope** that requested it, whether that scope is **permitted** to set it, and the
**effective constrained** value after the monotonic lattice and any System/org/grant floor
are applied — so a would-be downgrade is visible, auditable, and testable. Conformance: a
repo `.agents/config.toml` that requests `mode = "disabled"`, `allow-network = true`,
`secret-shielding mode = "off"`, `debug = true`, and `rw-paths = ["~/.ssh"]` MUST resolve
(for a normal session) to no-weaker-than the user/system value, and (for a third-party
grant) to the enforced floor or a refused launch — never to the relaxed repo values; and
`--explain-security` MUST show both the requested and the effective constrained values.

### Mapping Rules (Flags ↔ Config ↔ ENV/JSON)

To keep things mechanical and predictable:

- TOML sections correspond to subcommand groups (e.g., `[repo]` for `ah repo ...`).
- CLI option keys preserve dashes in TOML (e.g., `default-mode`, `task-runner`). The name of the options should be chosen to read well both on the command-line and inside a configuration file.
- There are options that are available only within configuration files (e.g. `[[fleet]]` as described below).
- JSON and environment variables replace dashes with underscores. ENV vars keep the `AH_` prefix.
- CLI options that participate in this precedence chain **must not rely on Clap `default_value`**. Declare them as `Option<T>` and apply defaults manually after configuration has been merged. Otherwise a Clap-supplied default is indistinguishable from an explicit CLI override and will incorrectly stomp on repo/user/system values. Example: `--log-level` is parsed as `Option<CliLogLevel>`; release builds fall back to `info`, while debug builds opt into `debug`, but that decision happens after `load_config` merges every layer.
- When a flag accepts a filesystem path, store it as a string in the serialized JSON (e.g. `log-dir = "/tmp/logs"`). The CLI layer can still convert the string into a `PathBuf` when it needs to resolve the final log location, but the serialized overrides should remain UTF-8 strings so they round-trip cleanly through JSON/TOML and the precedence engine.

Examples:

- Flag `--remote-server` ↔ TOML `remote-server` ↔ ENV `AH_REMOTE_SERVER`
- Per-server URLs are defined under `[[server]]` entries; `remote-server` may refer to a server `name` or be a raw URL.
- WebUI-only: key `service-base-url` selects the REST base URL used by the browser client when the WebUI is hosted persistently at a fixed origin.
- Flag `--task-runner` ↔ TOML `repo.task-runner` ↔ ENV `AH_REPO_TASK_RUNNER`

### Keys

- `ui`: string — default UI to launch with bare `ah` (values: `"tui"` | `"webui"`).
- `browser-automation`: `boolean` — enable/disable site automation.
- `browser-profile`: string — preferred agent browser profile name.
- `chatgpt-username`: string — optional default ChatGPT username used for profile discovery.
- `codex-workspace`: string — default Codex workspace to select before pressing "Code".
- `remote-server`: string — either a known server `name` (from `[[server]]`) or a raw URL. If set, AH uses REST; otherwise it uses local SQLite state.
- `tui-font-style`: string — TUI symbol style (values: `"nerdfont"` | `"unicode"` | `"ascii"`). Auto-detected based on terminal capabilities.
- `tui-font`: string — TUI font name for advanced terminal font customization.
- `acp.daemonize`: string — controls `ah acp` behavior when no server is running (`auto` = start daemon with idle timeout, default; `never` = run inline; `disabled` = fail if absent).
- `acp.socket-path` / `acp.uds_path`: string — preferred Unix-domain socket path for ACP server discovery (overrides platform default). When set, the server listens on this socket in addition to WebSocket.
- `acp.transport`: `websocket` (default) or `stdio`. Stdio is only used by embedded/inline launchers (e.g. `ah acp --daemonize=never`) and is not exposed by `ah server` CLI flags.
- `acp.ws-url`: string — preferred WebSocket URL for ACP server discovery.

### `[ask]` Section

Configuration for the `ah ask` command (quick AI answers):

```toml
[ask]
service-preference = ["chatgpt", "claude", "gemini", "grok"]
agent-preference = ["claude", "codex", "grok", "copilot", "cursor", "gemini", "amp"]
timeout = 120                # Per-service timeout in seconds
stream = true                # Enable streaming output
thinking-level = "instant"   # instant | think | xthink | deep-think
allow-login = false           # Permit managed login acquisition
browser-profile = "default"  # Browser profile for auth
```

- `ask.service-preference`: Ordered list of chat services to try. First with an authenticated profile is used.
- `ask.agent-preference`: Ordered list of local agent CLIs to try.
- `ask.timeout`: Default timeout per service in seconds (default: 120).
- `ask.stream`: Enable/disable streaming output (default: true).
- `ask.thinking-level`: Default reasoning depth (`instant`, `think`, `xthink`, `deep-think`). Default: `instant`.
- `ask.allow-login`: Allow selecting browser-backed services even when their
  managed profile is not already authenticated. On Linux this can surface the
  managed interactive-login flow (`ah desktop login-session`) before the
  request is retried. On macOS M8 it enables the same status-check, browser
  survey, and best-effort session-import flow, but interactive login still
  fails closed until M9 lands (default: false).
- `ask.browser-profile`: Browser profile name for authentication.

### `[research]` Section (Extended)

The existing `[research]` section now supports additional keys for `ah research`:

```toml
[research]
service = "chatgpt"                     # (existing) Default single service
service-preference = ["chatgpt", "gemini", "claude", "grok"]  # (new) Multi-provider preference
agent-preference = ["claude", "codex", "grok"]  # (new) Agent preference order
timeout = 600                           # (existing) Default: 600s for research
stream = true                           # (existing)
deep-research = true                    # (existing) Default: true for ah research
thinking-level = "deep-think"           # (new) Default: deep-think for research
output-dir = "."                        # (new) Default output directory
filename-template = "{topic}-{provider}.md"  # (new) Template for batch filenames
allow-login = false                     # (new) Permit managed login acquisition
```

New keys:

- `research.service-preference`: Ordered service list for multi-provider research.
- `research.agent-preference`: Ordered agent list.
- `research.thinking-level`: Default thinking level (`instant`, `think`, `xthink`, `deep-think`). Default: `deep-think`.
- `research.output-dir`: Directory for batch output files.
- `research.filename-template`: Template with placeholders `{topic}`, `{provider}`, `{model}`, `{date}`, `{timestamp}`.
- `research.allow-login`: Allow selecting browser-backed services even when
  their managed profile is not already authenticated. On Linux this can surface
  the managed interactive-login flow before retrying the request. On macOS M8
  it enables status-check, browser-survey, and best-effort import recovery, but
  interactive login still fails closed until M9.

### `[bundles.<name>]` Sections

Named **context bundles**: reusable, config-declared sets of repository files
packed into a single review/context artifact. A bundle is the first-class,
configurable successor to the ad-hoc `repomix-*` Justfile targets. Bundles are
produced by [`ah bundle`](CLI.md#ah-bundle) and attached to queries by
`ah ask --attach-bundle` / `ah research --attach-bundle`; `ah spec refine`
treats each subsystem as a named bundle.

```toml
[bundles.commercial-model]
include    = ["specs/Public/Billing*.md", "specs/Public/Pricing*.md", "crates/ah-billing/**"]
primer     = ["specs/Public/Glossary.md", "specs/Public/Architecture-Map.md"]
header     = "Commercial model — specs + implementation"
format     = "markdown"     # markdown | xml (packer output style)
max-tokens = 120000         # single-submission budget; warn + split above
```

- `bundles.<name>.include`: **array of globs/paths** forming the bundle body.
  Relative to the repo root; honors the same ignore rules as the packer.
- `bundles.<name>.primer`: optional **array of globs/paths** emitted first, ahead
  of the body, to orient a cold reader (e.g. a Glossary + Architecture Map). Kept
  distinct from `include` so consumers can treat it as framing, not review target.
- `bundles.<name>.header`: optional one-line header text for the packed artifact.
- `bundles.<name>.format`: packer output style (`markdown` default, or `xml`).
- `bundles.<name>.max-tokens`: soft single-submission size budget. `ah bundle`
  warns (and may split) when a produced pack exceeds it.

Bundle sections participate in the normal precedence layering: a repo-scope
`.agents/config.toml` declares project bundles; a user- or repo-user-scope file
may add or override bundles by name. `repomix` (or an equivalent) is the packer
backend — an implementation detail behind the named-bundle contract.

### `[manager]` Section

Configuration for the Manager Agent's autonomy surface. The one knob defined here today is
`auto-answer`, the user-facing surface over the Manager's internal `ConsentBoundary`
(`crates/ah-manager-agent/src/decision/boundary.rs`). See
[Manager-Agent.md](Manager-Agent.md#manager-decision-making-and-autonomy) and
[Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob)
for the behavioral spec.

```toml
[manager]
auto-answer = ["questions", "permissions"]   # set of categories AH may answer automatically
```

- `manager.auto-answer`: an **array of category strings** controlling which classes of
  interaction Agent Harbor answers automatically (via the Manager) instead of asking a human.
  Allowed values:
  - `questions` — synchronous `agentQuestion`s the agent asks (free-form / choice).
  - `permissions` — tool/approval gates (ACP `request_permission`, policy gates, sudo-style
    approvals).
  - `feedback` — async feedback requests.
  - `product-decisions` — the Manager decides an open product question itself.
  - `all` — shorthand for the full set; `none` — shorthand for the empty set.

  The resolved set is compiled into a `ConsentBoundary` (`questions`/`permissions` →
  `allow_answer_blocking`; `feedback` → `allow_async_feedback`; `product-decisions` →
  `allow_product_decision`; `allow_continue` is always `true`) and fed into
  `DecisionFramework::decide`.

Flag / ENV / REST mapping:

- **Flag**: `--auto-answer <comma-set>` (e.g. `--auto-answer questions,permissions`). It is a
  precedence-participating option, so it is declared as `Option<Vec<AutoAnswerCategory>>` with
  **no clap `default_value`**; the default is applied after all layers merge (see below).
- **ENV**: `AH_AUTO_ANSWER` (e.g. `AH_AUTO_ANSWER=all`).
- **REST**: per-task `{ "manager": { "autoAnswer": ["questions", "permissions"] } }` on
  `CreateTaskRequest` (serde default — omitting it falls through to the engine-derived default).

**Precedence**: the standard chain — CLI flag > `AH_AUTO_ANSWER` env > repo-user > repo > user

> system.

**Engine-derived default** (applied after the layers merge, after the execution engine is
resolved — never a clap default):

- engine ∈ {`agent-harbor`, `manager-harness`} → default **`all`**.
- engine = `native` → default **`none`**.

Because `ah task` / `ah implement` / `ah plan` / `ah research` default their execution engine to
`agent-harbor` (see [CLI.md](CLI.md)), those commands default to `auto-answer = all`; the direct
agent launchers (`ah agent start`, `ah <agent>`) default to `native` and therefore `none`.

The resolved boundary is **carried on every mode** of these commands, but it is only
_consulted_ where an agent can actually raise a blocking question. Under the `agent-harbor`
engine (the task path and the agentic `refine` campaigns) a Manager is available and answers on
demand — its context is assembled the first time a question arises and `auto-answer` decides
whether to answer or escalate. The rigid provider fan-out generation (`ah spec new`,
`ah research new`, `ah plan new`) is single-turn and cannot pause to ask, so the carried
boundary is latent there — never consulted, but retained so a later hand-off to a
Manager-supervised session honours it. See
[Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob).

The `manager.auto-answer` knob is the **hard capability gate**; the Manager's autonomy **curve**
(the timing bias in [Manager-Agent.md](Manager-Agent.md#autonomy-bias)) is an orthogonal
refinement that may still defer an enabled category early.

### Behavior

- CLI flags override environment, which override repo-user, repo, user, then system scope.
- On Windows, `~/.config` takes precedence over `%APPDATA%` only when both are present.
- The CLI can read, write, and explain config values via `ah config`.
- Backend selection: if `remote-server` is set (by flag/env/config), AH uses the REST API; otherwise it uses the local SQLite database.
- Repo detection: when `--repo` is not specified, AH walks parent directories to find a VCS root among supported systems; commands requiring a repo fail with a clear error when none is found.

### Validation

- The configuration file format is TOML, validated against a single holistic JSON Schema:
  - Schema: `specs/schemas/config.schema.json` (draft 2020-12)
  - Method: parse TOML → convert to a JSON data model → validate against the schema
  - Editors: tools like Taplo can use the JSON Schema to provide completions and diagnostics

- DRY definitions: the schema uses `$defs` for shared `enums` and shapes reused across the CLI (e.g., `Mode`, `Multiplexer`, `Vcs`, `DevEnv`, `TaskRunner`, `AgentName`, `SupportedAgents`).

Tools in the dev shell:

- `taplo` (taplo-cli): TOML validation with JSON Schema mapping
- `ajv` (ajv-cli): JSON Schema `validator` for JSON instances
- `docson` (via shell function): local schema viewer using `yarn dlx` (no global install)

Examples (use Just targets inside the Nix dev shell):

```bash
# Validate all JSON Schemas (meta-schema compile)
just conf-schema-validate

# Check TOML files with Taplo
just conf-schema-taplo-check

# Preview the schemas with Docson (serves http://localhost:3000)
just conf-schema-docs
```

Tip: from the host without entering the shell explicitly, you can run any target via:

```bash
nix develop --command just conf-schema-validate
```

### Servers, Fleets, and Sandboxes

AH supports declaring remote servers, fleets (multi-environment presets), and sandbox profiles.

```toml
remote-server = "office-1"  # optional; can be a name from [[server]] or a raw URL

[[server]]
name = "office-1"
url  = "https:/ah.office-1.corp/api"

[[server]]
name = "office-2"
url  = "https://ah.office-2.corp/api"

# Fleets define a combination of local testing strategies and remote servers
# to be used as presets in multi-OS or multi-environment tasks.

[[fleet]]
name = "default"  # chosen when no other fleet is provided

  [[fleet.member]]
  type = "container"   # refers to a sandbox profile by name (see [[sandbox]] below)
  profile = "container"

  [[fleet.member]]
  type = "remote"      # special value; not a sandbox profile
  url  = "https://ah.office-1.corp/api"  # or `server = "office-1"`

[[sandbox]]
name = "container"
type = "container"      # predefined types with their own options

# Examples (type-specific options are illustrative and optional):
# [sandbox.options]
# engine = "docker"           # docker|podman
# image  = "ghcr.io/ah/agents-base:latest"
# user   = "1000:1000"        # uid:gid inside the container
# network = "isolated"         # bridge|host|none|isolated
```

Flags and mapping:

- `--remote-server <NAME|URL>` selects a server (overrides `remote-server` in config).
- `--fleet <NAME>` selects a fleet; default is the fleet named `default`.
- Bare `ah` uses `ui` to decide between TUI and WebUI (defaults to `tui`).

### LLM Provider Presets

Pre-configured LLM provider settings for agent execution. Presets can define
base URL, API key source, and optional model defaults. These are selectable
from the TUI's Advanced Launch Options dialog.

```toml
[[llm-provider]]
name = "openrouter"
base-url = "https://openrouter.ai/api/v1"
api-key-file = "~/.config/agent-harbor/keys/openrouter.key"  # File containing API key (recommended)
api-style = "openai"                 # openai|anthropic

[[llm-provider]]
name = "local-ollama"
base-url = "http://localhost:11434/v1"
# No API key needed for local servers
api-style = "openai"

[[llm-provider]]
name = "custom-anthropic"
base-url = "https://api.anthropic.com"
api-key-file = "~/.config/agent-harbor/keys/anthropic.key"
api-style = "anthropic"
model = "claude-3-opus-20240229"     # Optional default model

[[llm-provider]]
name = "work-proxy"
base-url = "https://llm-proxy.company.com/v1"
api-key-env = "COMPANY_LLM_KEY"      # Alternative: environment variable
api-style = "openai"
```

**Keys:**

- `name` (required): Preset identifier for selection
- `base-url` (required): LLM API base URL
- `api-key-file`: Path to file containing API key (recommended - supports `~` expansion)
- `api-key-env`: Environment variable containing API key (alternative)
- `api-key`: Direct API key value (not recommended for security)
- `api-style`: API format - `openai` (default) or `anthropic`
- `model` (optional): Default model to use with this provider

**API Key Resolution Order:** `api-key-file` > `api-key-env` > `api-key`

**Security:** Use `api-key-file` to store API keys in dedicated files with restricted
permissions (e.g., `chmod 600`). This is simpler than environment variables and keeps
secrets out of shell history and configuration files.

### Outbound Secret Shielding

Declare which **local project secrets** the LLM proxy must keep out of provider
traffic. The proxy reversibly tokenizes these values on the request and restores
them on the response (see [Outbound-Secret-Shielding](Outbound-Secret-Shielding.md)).
The `[secret-shielding]` table is layered through the standard user/project/org
hierarchy; per-session overrides come from `--secret-shield`, `--shield-secret`,
`--shield-from`, and `--shield-patterns` (see [CLI](CLI.md)).

```toml
[secret-shielding]
mode = "strict"          # off | on | strict (strict = fail-closed on unscannable bodies)
patterns = true          # enable the detect-secrets-style backstop for undeclared secrets

# Known-value sources (primary). The proxy loads the exact secret strings at session start.
[[secret-shielding.secrets]]
from-files = [".env", "~/.aws/credentials", "**/*.pem", "**/id_rsa"]
from-env   = ["DATABASE_URL", "STRIPE_SECRET_KEY"]
values     = []          # explicit literals or secret-store refs (inline literals discouraged)
min-length = 8           # ignore trivially short/low-entropy declared values
```

**Keys:**

- `mode`: `off` | `on` | `strict`. `on` is best-effort (forward and record a degraded
  event when a body cannot be fully scanned); `strict` blocks unscannable outbound bodies.
- `patterns`: enable/disable the entropy/regex backstop for secrets not in the manifest.
- `secrets[]`: known-value sources — `from-files` (paths/globs), `from-env` (variable
  names), and `values` (literals or secret-store references). `min-length` sets an
  entropy/length floor so short declared values do not over-tokenize benign text.

**Security:** declared secret values are read by the proxy at session start and held
only in proxy memory; they are never written to AHR records (only the tokenized form
is persisted) and never appear in logs or events.

#### Trust-tiered secret-shielding sources

`secrets[]` sources instruct the proxy to **read host secret material into memory**.
`from-files` with paths like `~/.aws/credentials`, `**/*.pem`, or `**/id_rsa`,
`from-env` sources, and wide globs are acceptable **only from trusted user/org/system
configuration** — they are dangerous from **repo** (or third-party-provided) scope,
because a malicious repository could turn the proxy into a **host-secret ingestion
oracle**, making it read `~/.ssh/id_rsa`, `~/.aws/credentials`, or `/Users/alice/**`
into memory it would otherwise never touch, so that any bug in shielding-event emission,
crash handling, degraded-mode logging, or memory inspection becomes a broad host-secret
exposure. Secret sources are therefore **trust-tiered** (this is a security-critical key
class — see [Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)):

- **Repo / repo-user scope** may reference **only** paths that are
  **workspace-relative**, **canonicalized**, **non-symlink**, and resolve to a location
  **under the task workspace root**. Absolute paths, `~`/home expansion,
  parent-directory traversal (`..`), environment-variable sources (`from-env`), and wide
  globs (`**`, root-anchored globs) are **rejected** from repo scope.
- **Absolute / `~` / parent-traversal / `from-env` / wide-glob sources** require
  **user, org, or system** scope **plus explicit user consent** (the same consent needed
  to broaden a third-party grant's secret-source set).
- **Canonicalization + symlink-race safety.** Each source path is canonicalized
  (`realpath`) and re-checked to be non-symlink and inside the workspace **at open time**,
  not just at config-load time, to close a **TOCTOU/symlink-race** where a repo swaps a
  workspace-relative path for a symlink to `~/.ssh/id_rsa` between validation and read.
  Reads enforce a per-file **size cap** so a hostile repo cannot force the proxy to slurp
  an enormous file into memory.
- **Provenance audit field.** Every loaded secret source carries a **"which scope
  introduced this source"** audit field so an operator can see whether a source came from
  a trusted scope or an untrusted workspace.
- Conformance: a repo-scope `from-files = ["~/.ssh/id_rsa", "../secrets", "**/*.pem"]`
  MUST be rejected; a workspace-relative repo-scope source that is a **symlink** out of the
  workspace (including one swapped in after validation) MUST be rejected at open time; an
  over-cap file MUST be rejected; and the provenance audit field MUST record the
  introducing scope for each accepted source.

### Filesystem Snapshots

Control snapshotting and working‑copy strategy. Defaults are `auto`.

TOML keys (top‑level):

```toml
fs-snapshots = "auto"        # auto|zfs|btrfs|agentfs|git|disable
working-copy = "auto"        # auto|cow-overlay|worktree|in-place

# Provider‑specific (optional; may be organized under a [snapshots] section in the future)
# git.includeUntracked = false
# git.worktreesDir = "/var/tmp/ah-worktrees"
# git.shadowRepoDir = "/var/cache/ah/shadow-repos"
```

Flag and ENV mapping:

- Flags: `--fs-snapshots`, `--working-copy`
- ENV: `AH_FS_SNAPSHOTS`, `AH_WORKING_COPY`

Behavior:

- `auto` selects the highest‑score provider for the repo and platform. Users can pin to `git` (or any provider) even if CoW is available.
- `cow-overlay` requests isolation at the original repo path (Linux: namespaces/binds; macOS/Windows: AgentFS). When impossible, the system falls back to `worktree` with a diagnostic.
- `in-place` runs the agent directly on the original working copy. Isolation is disabled, but FsSnapshots may still be available when the chosen provider supports in‑place capture (e.g., Git shadow commits, ZFS/Btrfs snapshots). Use `fs-snapshots = "disable"` to turn snapshots off entirely.

### Static syscall interception

Control the mechanism Agent Harbor uses to intercept tool-command `execve`s from
a **static** (LD_PRELOAD-immune) agent binary under remote command routing. A
static-PIE agent (e.g. grok, shipped as a static ELF behind Nix `#!` wrappers)
cannot be intercepted via `LD_PRELOAD`, so its launch is wrapped in one of two
internal launchers. This is an analogous top-level launch knob alongside
`fs-snapshots` / `working-copy`.

TOML key (top‑level):

```toml
static-syscall-interception-method = "supervisor"   # supervisor|hybrid
```

- `static-syscall-interception-method`: string — `supervisor` (default) |
  `hybrid`.
  - `supervisor` — the **default**. A persistent external ptrace
    execve-supervisor (`ah agent static-supervise`). Robust and
    linkage-agnostic: it works regardless of how the agent binary is linked, at
    the cost of a ptrace tracer on the agent's syscall path.
  - `hybrid` — inject the shim + body-patch the agent's `execve` sites +
    arm a seccomp PC-range backstop, then **detach** (`ah agent static-hybrid`).
    Near-zero steady-state overhead because no persistent tracer remains on the
    agent's syscall path; **x86_64-linux only**; falls back **loudly** to the
    supervisor (or ACP) if arming fails, so the default path is never silently
    replaced.

Flag / ENV mapping:

- Flag: `--static-syscall-interception-method <supervisor|hybrid>`. It
  participates in the precedence chain, so it is declared as `Option<T>` with
  **no** clap `default_value`; the default (`supervisor`) is applied after all
  layers merge.
- ENV: `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`.

**Precedence**: the standard chain — CLI flag > `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`
env > repo-user > repo > user > system > default `supervisor`. After the merge,
`ah` resolves the effective method and exports
`AH_STATIC_SYSCALL_INTERCEPTION_METHOD=<resolved>` into the launched agent/proxy
child environment, which both the in-process PTY launcher and the LLM-proxy
subprocess read.

### `[branch]` Section

Lifecycle hooks for branch/workspace creation. Two optional commands bracket the
creation of an isolated branch by `ah branch create` (and `ah agent branch
create` — see [CLI](CLI.md#ah-branch)):

```toml
[branch]
pre-create  = "..."    # runs on the HOST, in the source workspace, BEFORE the branch is allocated
post-create = "..."    # runs INSIDE the new branch (cwd = exec_path), AFTER allocation
```

- `branch.pre-create`: a command run on the host, with the current directory set
  to the source repository/workspace, **before** the branch resource is
  provisioned. Use it to stage inputs the branch will need. A non-zero exit
  aborts creation — because the resource-intent obligation is only recorded once
  `pre-create` succeeds, a failed pre-hook allocates nothing.
- `branch.post-create`: a command run **inside** the freshly created branch
  (current directory = the branch's `exec_path`), **after** allocation and after
  the obligation is committed. Use it to bootstrap the workspace — install
  dependencies, `direnv allow`, warm caches, generate files. A non-zero exit
  fails the create and triggers cleanup of the just-created branch (the
  obligation is discharged), so a failed bootstrap never leaves a half-prepared
  branch behind.

Each key accepts either a single string (run via the shell) or an array of
strings (run as an argv vector without shell interpretation). Hooks receive the
branch context via environment variables: `AH_BRANCH_ID`, `AH_BRANCH_EXEC_PATH`,
`AH_BRANCH_PROVIDER`, and `AH_BRANCH_TASK_ID` (when `--task-id` was given).

Flag / ENV mapping:

- Flags: `--branch-pre-create <CMD>`, `--branch-post-create <CMD>` (override the
  config for a single invocation; precedence-participating, so declared as
  `Option<T>` with **no** clap `default_value`).
- ENV: `AH_BRANCH_PRE_CREATE`, `AH_BRANCH_POST_CREATE`.

**Security — trust-tiered (these keys run arbitrary code).** A branch hook is an
**arbitrary-code-execution** vector: a malicious repository could ship an
`.agents/config.toml` with `post-create = "curl … | sh"` that runs automatically
on every `ah branch create`. `branch.pre-create` / `branch.post-create` are
therefore **security-critical keys** and are trust-tiered exactly like
secret-shielding sources (see [Security-critical keys and the monotonic policy
floor](#security-critical-keys-and-the-monotonic-policy-floor)):

- Hooks from **user / org / system** scope are trusted and run without
  prompting.
- Hooks introduced or changed by **repo / repo-user** scope are **untrusted**:
  on first encounter (and whenever the command text changes) AH requires
  **explicit user consent** before running them, records the consented value +
  the introducing scope in a **provenance audit field**, and — when the session
  runs under a sandbox — executes `post-create` **inside** the session's
  sandbox/branch policy rather than on the bare host, so a hostile hook is
  confined to the same isolation the agent gets.
- Under a **third-party BYOS grant**, repo-provided hooks are **refused** unless
  the grant's policy floor explicitly permits them; the merged value can never
  silently relax the floor.
- `ah config --explain-security` reports the effective `branch.pre-create` /
  `branch.post-create` values, their introducing scope, and whether consent was
  granted.

### Sandbox Configuration

Control Linux local sandboxing behavior and resource limits. These options apply to `ah agent sandbox` commands.

TOML keys (top-level section):

```toml
[sandbox]
mode = "dynamic"         # dynamic|static - Interactive read allow-list vs RO with blacklists
debug = false            # Enable debugging/ptrace inside sandbox (default: false — see security note)
allow-network = false    # Enable internet egress via slirp4netns (default: false)
containers = false       # Allow rootless containers inside sandbox (default: false)
vm = false               # Allow VMs inside sandbox (default: false)
allow-kvm = false        # Expose /dev/kvm for VM acceleration (default: false)
tmpfs-size = "256m"      # Size limit for isolated /tmp tmpfs mount (default: "256m")
rw-paths = []            # Persistent carve-outs: direct host R/W; writes persist past teardown
overlay-paths = []       # Overlay-backed caches: host reads pass through; writes are session-local and discarded at teardown
blacklist-paths = []     # Always denied: reads and writes both fail with access-denied. Defaults include ~/.ssh, ~/.gnupg, cloud credentials (see Local-Sandboxing-on-Windows.md §5.2 + §5.3).

  [sandbox.limits]
  pids-max = 1024        # Maximum PIDs for fork-bomb protection
  memory-max = "2G"      # Maximum memory limit
  memory-high = "1G"     # Memory high watermark
  cpu-max = "80000 100000"  # CPU quota/period (e.g., "80000 100000" for 80% of one core)
  io-max = ""            # I/O throttle settings (optional)
```

Flag and ENV mapping:

- Flags: `--mode`, `--debug`, `--allow-network`, `--containers`, `--vm`, `--allow-kvm`, `--tmpfs-size`, `--rw`, `--overlay`, `--blacklist`, `--pids-max`, `--memory-max`, `--memory-high`, `--cpu-max`
- ENV: `AH_SANDBOX_MODE`, `AH_SANDBOX_DEBUG`, `AH_SANDBOX_ALLOW_NETWORK`, etc.

Behavior:

- `dynamic` mode provides interactive read allow-listing with supervisor prompts for file access
- `static` mode makes the filesystem read-only with blacklists, no interactive gating
- `--tmpfs-size` accepts size suffixes (k, m, g) or "0" to disable `/tmp` isolation entirely
- Resource limits apply to the cgroup v2 subtree created for each sandbox session
- `rw-paths`, `overlay-paths`, and `blacklist-paths` are compiled (along with per-platform defaults for known package caches and sensitive directories) into a per-session `PathPolicyConfig` recorded on the AgentFS branch. Every VFS access consults this policy per [`AgentFS-Per-process-FS-mounts.md`](AgentFS/AgentFS-Per-process-FS-mounts.md) and the spec §5.2 path-class table — `crates/ah-sandbox/src/path_policy_builder.rs` is the canonical compiler.
- **`debug` defaults to `false` (security).** Enabling `debug` permits `ptrace`/debugging inside the sandbox, which is the wrong fail-state for any session that carries live credentials, a brokered egress, or hostile tool data: a prompt-injected agent could `ptrace` a sibling process, read `/proc/<pid>/mem`, or attach to the credential broker. `debug = true` is opt-in for local development only. For a **third-party BYOS grant** `debug` is a security-critical key forced to `false` after config merge and **cannot** be overridden by any scope (see [Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor) and [Third-Party-Web-Integration.md → Third-party-grant policy floor](../../platform/specs/Third-Party-Web-Integration.md#third-party-grant-policy-floor-non-overridable)); a debug session with live credentials additionally requires explicit local/JIT approval, releases no BYOS material, and carries a visibly degraded security label.

### Example TOML (partial)

```toml
log-level = "info"

terminal-multiplexer = "tmux"

editor = "nvim"

# Click-to-open-file (see Click-To-Open-File.md). `open-command` is the single
# template a user overrides to change what runs; `placement` decides where the
# file opens (existing editor / new pane / new window / split). When Agent Harbor
# runs under its own multiplexer or none, the split opens as an in-viewer view.
[editor]
open-command = "nvim +{line} {file}"   # placeholders: {file} {line} {col}
placement = "new-pane"                   # existing | new-pane | new-window | split-horizontal | split-vertical

# New session windows opened from the TUI dashboard use this split mode
# (SplitMode: none | horizontal | vertical | auto; `none` = new full window).
default-split-mode = "auto"

# Session viewer + Agent Harbor built-in multiplexer behavior. These apply when a
# file opens inside the viewer (the `ah` built-in multiplexer, or no external
# multiplexer); under an external multiplexer, `editor.placement` governs instead.
[session-viewer]
click-to-open = "on"                     # on | off — clickable file paths in the terminal viewer
# Reuses the same SplitMode algorithm as dashboard windows. When unset it
# INHERITS `default-split-mode` (above); set it only to override for file-opens.
# `none` opens the file full-screen; horizontal/vertical/auto open a split.
# file-open-split-mode = "vertical"      # none | horizontal | vertical | auto (default: inherit default-split-mode)
view-switcher = "on"                     # on | off — status-bar switcher between session views and opened files
focus-new-view = true                    # move focus to a newly opened split/full-screen view

service-base-url = "https://ah.office-1.corp/api"  # WebUI fetch base; browser calls this URL

# Browser automation (no subcommand section; single keys match CLI flags)
browser-automation = true
browser-profile = "work-codex"
chatgpt-username = "alice@example.com"

# Codex workspace (single key)
codex-workspace = "main"

[repo]
supported-agents = "all" # or ["codex","claude","grok","cursor"]

  [repo.init]
  vcs = "git"
  devenv = "nix"
  devcontainer = true
  direnv = true
  task-runner = "just"

# Repository-specific review agents
[[review_agents]]
name = "migrations"
model = "sonnet"
blocking = true
prompt_file = ".agents/reviewers/migrations.md"
trigger = "path:migrations/**"

[sandbox]
mode = "dynamic"
debug = true
allow-network = false
tmpfs-size = "512m"

  [sandbox.limits]
  pids-max = 2048
  memory-max = "4G"
  memory-high = "2G"
```

Notes:

- `supportedAgents` accepts "all" or an explicit array of agent names; the CLI may normalize this value internally.
- `devenv` accepts values like `nix`, `spack`, `bazel`, `none`/`no`, or `custom`.

ENV examples:

```
AH_REMOTE_SERVER=office-1
AH_REPO_SUPPORTED_AGENTS=all
```

### Rust Configuration Patterns

The Agent Harbor configuration system follows a **distributed ownership with centralized composition** pattern that enables clean separation of concerns while maintaining a unified configuration interface.

#### Distributed Configuration Types

Each subsystem/crate defines its own configuration type locally (e.g., in `$subsystem_config.rs`), owning the complete type definition for its configuration needs:

```rust
// In ah-tui/src/tui_config.rs
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TuiConfig {
    pub font_style: FontStyle,
    pub font: Option<String>,
    // ... other TUI-specific fields
}

// In ah-cli/src/cli_config.rs
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct CliConfig {
    pub json_output: bool,
    pub non_interactive: bool,
    // ... other CLI-specific fields
}
```

This approach ensures:

- **Type Safety**: Each subsystem has strongly-typed access to its configuration
- **Encapsulation**: Subsystems control their own configuration schema and validation
- **Testability**: Subsystem-specific configuration can be tested in isolation
- **Flexibility**: Subsystems can evolve their configuration independently

#### Centralized Configuration Composition

The main application (`ah-cli`) defines a single root configuration struct that composes all subsystem configurations using Serde attributes for flattening and field mapping:

```rust
// In ah-cli/src/config.rs or ah-config-types/src/lib.rs
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Config {
    // Top-level fields that don't belong to specific subsystems
    pub remote_server: Option<String>,

    // Subsystem configurations composed via flattening
    #[serde(flatten)]
    pub ui: UiConfig,

    #[serde(flatten)]
    pub repo: RepoConfig,

    // Rename fields to match CLI spec conventions
    #[serde(rename = "browser-automation")]
    pub browser_automation: bool,

    #[serde(rename = "browser-profile")]
    pub browser_profile: Option<String>,
    // ... other top-level and flattened fields
}
```

#### Configuration Loading and Distribution

One of the first steps after launching `ah` is loading the complete configuration across all layers (system, user, repo, repo-user, environment, CLI flags). This produces a fully populated `Config` instance from which subsystem-specific configuration objects are extracted and passed to respective subsystems:

```rust
// In ah-cli/src/main.rs or initialization code
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Load configuration from all layers
    let config = config_core::load_config()?;

    // Extract and pass subsystem configurations
    let tui = TuiSubsystem::new(config.ui)?;
    let cli = CliSubsystem::new(config.cli)?;
    let repo = RepoSubsystem::new(config.repo)?;

    // Initialize application with configured subsystems
    App::new(tui, cli, repo).run()
}
```

#### Benefits of This Approach

- **Clean Separation**: Each subsystem owns its configuration while the main app handles composition
- **Spec Compliance**: Serde attributes ensure TOML field names match CLI.md specifications
- **Type Safety**: Compile-time guarantees that configuration is correctly structured
- **Testing Flexibility**: Alternative CLI tools can compose different subsets of configurations
- **Evolution Safety**: Subsystem configuration changes are isolated and don't break other components

#### Default Configuration Values

To promote maximum flexibility, crates should avoid providing default configuration values that are highly-specific to agent harbor. Instead, the default agent harbor configuration is provided in the `ah-configuration-types` module, which is referenced only in the `ah-cli` crate. This simplifies the creation of alternative CLI tools and entry points for the functionality of the crates for testing purposes.

**Default values must be defined as constants in a single location.** When a configuration option requires a default value, define it as a named constant (e.g., `pub const DEFAULT_OUTPUT_FORMAT_STR: &str = "text"`) rather than hardcoding the value in multiple places throughout the codebase. This ensures:

- **Consistency**: All code paths use the same default value
- **Maintainability**: Changing a default requires editing only one location
- **Discoverability**: Developers can find all defaults by looking at the constants
- **Type Safety**: Constants can be referenced from accessor methods, `Default` implementations, and fallback logic

For domain-wide defaults (e.g., output format, sandbox settings), define constants in `ah-domain-types`. For subsystem-specific defaults, define them in the appropriate subsystem's configuration module.

### Subcommand Configuration Patterns

Subcommands that accept configuration-relevant options follow a structured pattern to automatically integrate with the CLI override system. This enables commands like `ah repo init --vcs git --devenv nix` to properly override configuration values.

#### SubcommandOverrides Trait

Subcommand argument structs that contain configuration options implement the `SubcommandOverrides` trait:

```rust
pub trait SubcommandOverrides {
    /// The configuration path where this subcommand's options should be placed
    /// (e.g., "tui" for TUI options, "repo.init" for repo init options)
    fn config_path(&self) -> &'static str;

    /// Convert this subcommand's config-relevant options to JSON
    /// Only include fields that were explicitly provided by the user
    fn to_config_json(&self) -> serde_json::Value;
}
```

#### Automatic CLI Override Integration

The main CLI structure automatically detects and integrates subcommand overrides:

```rust
impl ToJsonOverrides for Cli {
    fn to_json_overrides(&self) -> serde_json::Value {
        // Start with global options
        let mut global_json = serde_json::to_value(self).unwrap_or_default();

        // Extract subcommand options and merge them
        if let serde_json::Value::Object(ref mut map) = global_json {
            self.add_subcommand_overrides(map);
        }

        global_json
    }
}

impl Cli {
    fn add_subcommand_overrides(&self, json_map: &mut serde_json::Map<String, serde_json::Value>) {
        match &self.command {
            Commands::Tui(tui_args) => {
                self.merge_subcommand_config(json_map, tui_args);
            }
            Commands::Health(health_args) => {
                self.merge_subcommand_config(json_map, health_args);
            }
            // Add more subcommands as they implement SubcommandOverrides
            _ => {}
        }
    }
}
```

#### Subcommand Implementation Pattern

Subcommand argument structs implement the trait to specify their configuration mapping:

```rust
impl SubcommandOverrides for TuiArgs {
    fn config_path(&self) -> &'static str {
        "tui"  // Maps to [tui] section in TOML
    }

    fn to_config_json(&self) -> serde_json::Value {
        let mut config = serde_json::Map::new();

        // Only include options that were explicitly provided
        if let Some(ref remote_server) = self.remote_server {
            config.insert("remote-server".to_string(), serde_json::Value::String(remote_server.clone()));
        }

        if config.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Object(config)
        }
    }
}
```

#### Nested Path Support

For subcommands that map to nested configuration paths (like `repo.init`), the `config_path()` method returns dot-separated paths:

```rust
impl SubcommandOverrides for RepoInitArgs {
    fn config_path(&self) -> &'static str {
        "repo.init"  // Maps to [repo.init] section in TOML
    }
    // ... implementation
}
```

This automatically creates the nested JSON structure:

```json
{
  "repo": {
    "init": {
      "vcs": "git",
      "devenv": "nix"
    }
  }
}
```

#### Benefits of This Pattern

- **Automatic Integration**: Subcommands automatically participate in CLI override precedence
- **Type Safety**: Compile-time guarantees of correct field mapping
- **Selective Inclusion**: Only explicitly provided options override configuration
- **Extensible**: Easy to add configuration support to new subcommands
- **Testable**: Subcommand overrides can be tested in isolation
- **Future-Proof**: Works with any subcommand structure via the trait pattern

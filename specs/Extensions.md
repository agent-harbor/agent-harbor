<!-- SPDX-License-Identifier: Apache-2.0 -->

# Extensions — User-Defined Agent Capability Bundles

> **Status:** Design draft, 2026-07-13. Plans an unbuilt feature; the
> implementation plan is [2026-09-25-Extensions.milestones.org](../milestones/2026-09-25-Extensions.milestones.org).
> "Extension" is deliberately distinct from the
> [Agent-Capability-Model](Agent-Capability-Model.md) (which describes
> what an agent _can do_); an Extension is what a _user adds_ to an agent.

## Summary

An **Extension** is a named, versioned bundle that a user defines once and
reuses across machines, workspaces, and agents. A single Extension can carry
any of: **skill files**, **MCP servers**, **plugins/extensions**, and the
**credentials** those pieces require. Agent Harbor translates one
source-format-neutral Extension into each coding agent's _native_ format at
launch — a Claude Code `SKILL.md` + `.mcp.json` entry, a Cursor
`.cursor/mcp.json`, a Goose `--with-extension`, a Codex `config.toml`
block — and injects the required credentials from the encrypted vault.

The Figma wireframing setup is the motivating example: it is one Extension
(`figma-wireframing`) = the `figma-wireframing` skill + the official
Figma MCP server + a `figma-pat` credential. Today a user wires those by
hand, per machine, per agent; an Extension makes it one declaration.

Users control a **default set of Extensions per workspace and per
repository** (repo defaults apply to every workspace that includes the
repo), and **add or remove** specific Extensions per task at launch. Extensions
are shared and discovered through the **Extensions Marketplace** on the AH
website.

## Motivation & Principles

- **One declaration, every agent, every machine.** The pain this removes
  is exactly what we hit standing up Figma: an MCP server, a credential,
  and a skill file, replicated by hand per agent and per machine. An
  Extension is declared once and materialized everywhere.
- **Credentials are first-class, not env-var afterthoughts.** An Extension's
  secrets live in the encrypted, synced vault
  ([Credentials-Management](Credentials-Management.md),
  [Platform-Login-and-Credential-Sync](Platform-Login-and-Credential-Sync.md)),
  not in a plaintext `.mcp.json` env field.
- **Honest per-agent translation, never silent drop.** Where an agent
  cannot host part of an Extension (no MCP transport, no skills), the
  translator surfaces it as _unsupported_ per the
  [Agent-Capability-Model](Agent-Capability-Model.md) honest-unknown
  discipline — it does not pretend the Extension is fully active.
- **Layered, governed by pins.** Extensions carry code execution, network
  egress, and secret access, so **Extension grants remain security-critical**;
  enablement rides the general configuration merge and a org/team admin
  enforces policy by **pinning** `extensions.<name>.enabled` via the `extensions`
  fragment's `enforced` array
  ([Configuration → Non-overridable pins](Configuration.md#non-overridable-pins-generalized)).
  Because the keys are per-extension and namespace-disjoint, different scopes
  enabling different Extensions accumulate as a union by construction, while a pin
  forces a mandated or forbidden Extension against any higher layer.
- **Marketplace trust is explicit.** Third-party Extensions run code; their
  distribution, signing, capability auditing, and sandbox posture are
  designed in, borrowing the deferred adapter-marketplace framing
  ([Agent-Messaging-and-Presence-Adapters](Agent-Messaging-and-Presence-Adapters.md)
  §"Adapter marketplace").

## The Extension Model

An Extension is a manifest plus its payload. The manifest is
source-format-neutral; the payload is whatever the pieces need.
`extension.toml` is the manifest filename. A directory written before the
rename may carry the legacy `extra.toml` instead, which loaders still read when
it is the only manifest. A directory holding both is refused, not resolved by
precedence, and neither name may be used as a payload path. The manifest's
filename is not part of its content address.

```toml
# extension.toml
name = "figma-wireframing"
version = "1.0.0"
description = "Wireframe websites in Figma from a Website-IA."

[[skills]]                     # → agent-native skill files
path = "skills/figma-wireframing.md"

[[mcp_servers]]                # → agent-native MCP config
name = "figma"
type = "http"
url  = "https://mcp.figma.com/mcp"

[[credentials]]                # → vault-backed secrets, injected at launch
name = "figma-pat"
service = "figma"              # optional: the vault service it is sealed under
kind = "bearer_token"          # reuses Credentials-Management auth classes
scopes = ["file_content:read"]
inject_as = { env = "FIGMA_API_KEY" }

[[plugins]]                    # optional agent-native plugins/extensions
# ...

[requires]                     # capability facets the Extension needs
mcp = true
skills = true

[pricing]                      # OPTIONAL — present only for a PAID Extension
sku = "extension-figma-pro"        # platform price-catalog SKU; gates install/launch
```

- **Paid Extensions** declare a `[pricing]` table with a `sku`. A free /
  skills-only Extension omits it. At launch the `sku` is checked against the
  platform entitlement (`GET /api/v1/orgs/:org/entitlements/:sku`) through an
  injectable `EntitlementSource`; an org that is **not entitled** to the SKU is
  **refused fail-closed** — no materialization, no credential injection —
  exactly like a revoked version. See the EX9 milestone.

- **Executor credentials.** A `saas-connector` with write-gated tools may
  also declare `[[executor_credentials]]`, entries shaped like
  `[[credentials]]` that hold the write scopes an approved call needs. They
  are never materialized into a session: only the server's executor of an
  approved call receives them (§ Credential Integration;
  [Department-SaaS-Connectors](Department-SaaS-Connectors.md) § "Extension
  Manifest Schema"; this item approved 2026-11-21 by operator, relayed by
  fm-mgr).

- **Resolution** produces an _effective Extension set_ for a task (see
  Layering). **Translation** (per agent) emits the native artifacts.
  **Injection** places credentials into the launched agent's sandbox.
- Extensions are **versioned** and content-addressed for provenance; the
  Marketplace distributes signed versions.

### The superset manifest — one workspace add-on unit

The Extension is the **single add-on unit** of a workspace: one declaration,
one install path, one enablement record. Beyond the agent-affecting
pieces above it carries the presentation, options, and workspace-surface
fields that let it be an org's whole "install this capability" primitive:

```toml
# extension.toml (the superset)
name    = "repo-stats"          # stable id (unchanged)
title   = "Repository Stats"    # human display name, distinct from `name`
version = "1.0.0"
description = "Per-repo throughput, review latency, and CI health."
readme  = "docs/repo-stats.md"  # long-form markdown, rendered in the
                                # Marketplace + settings (beyond `description`)

# --- agent-affecting pieces (as before) --------------------------------
[[skills]]                      # → agent-native skill files
path = "skills/query-stats.md"

[[mcp_servers]]                 # → agent-native MCP config
name = "stats"
type = "http"
url  = "https://stats.example.com/mcp"
# an option value interpolates into any piece:
headers = { "X-Project" = "${options.project}" }

[[credentials]]                 # → vault-backed secrets
name = "stats-token"
kind = "bearer_token"
inject_as = { env = "STATS_TOKEN" }

[[plugins]]                     # optional agent-native plugins/extensions
# ...

# --- workspace UI surfaces (the unification) ---------------------------
[[ui_plugins]]                  # → Plugin-Framework UI plugins
path = "ui/repo-stats"          # a dir containing an ah-plugin.json
                                # (panels / inbox-item / activity-feed / slot)

# --- typed, user-settable options --------------------------------------
[[options]]
key         = "project"
type        = "string"
label       = "Project key"
description = "The forge project the stats panel scopes to."
required    = true

[[options]]
key         = "window"
type        = "enum"
enum        = ["7d", "30d", "90d"]
default     = "30d"
label       = "Rollup window"

# --- classification + deprecation --------------------------------------
affects_sessions = true         # DERIVED by default; may be declared to override
superseded_by = "repo-stats-2"  # OPTIONAL author-side deprecation hint

[requires]
mcp = true
skills = true
```

- **`title`** is the human display name; **`name`** stays the stable id
  used in config, references, and enablement rows. The two are distinct so
  a display rename never breaks a reference.
- **`readme`** points at a long-form markdown doc rendered in the
  Marketplace card and the settings detail view; `description` remains the
  one-line summary. `readme` and any other prompt-like / long-form content are
  **file-reference values** per the reform's
  [File references and virtual files](Configuration.md#file-references-and-virtual-files):
  a plain path (committed in the Extension), a built-in `ah-lib://<path>` asset, or an
  admin-managed `ah-db://$org/<name>` / `ah-db://$team/<name>` virtual file.
  **Secrets are excluded from virtual files** — a `secret-ref` option resolves
  through the vault instead (see Options & Schema-Driven Dialogs).
- **`[[ui_plugins]]`** is the unification (below): each entry is a
  directory holding an `ah-plugin.json`, bundling one or more
  [Plugin-Framework](Plugin-Framework.md) UI plugins (`panel`,
  `inbox-item`, `activity-feed`, `slot`).
- **`affects_sessions`** is the machine-readable answer to "does this
  Extension affect agent sessions?" It is **derived**: `true` iff the Extension
  contributes any `[[skills]]`, `[[mcp_servers]]`, `[[credentials]]`,
  agent-native `[[plugins]]` or `[[active_proxy_plugins]]`; a pure `[[ui_plugins]]`-only Extension is
  workspace-surface-only and derives `false`. An author may **declare** it
  to override the derivation, except Active Proxy parts always require `true`.
  The flag **gates** where the Extension is
  selectable (per-task/per-role vs per-workspace — see Enablement
  Resolution).
- **`[[input_commands]]`** contributes
  [input commands](Input-Commands.md#contributed-commands): each entry has an
  `id`, its `aliases`, a `title`, a `kind` (`results` or `suggestions`), the
  `surfaces` it suits and the Extension-relative `executable` that answers a
  query. It is code-bearing, so it derives the `privileged` warning, and it
  never affects sessions.
- **`[[project_materializers]]`** contributes
  [project materializers](Workspace-Repositories.md#project-materializer-protocol):
  each entry has an `id` (lowercase, unique in the Extension), an
  Extension-relative `executable`, verbatim `args`, the `protocol_version` it
  speaks and its `required_capabilities`. It is code-bearing, so it derives the
  `privileged` warning, and it never affects sessions. A contribution is
  registered only while the Extension's enablement comes from configured-tier
  layers alone; an Extension a checkout's own configuration enables contributes
  no materializer.
- **`[[commands]]`, `[[instructions]]`, `[[subagents]]` and `[[hooks]]`**
  carry [Shared Agent Configuration](Shared-Agent-Configuration/README.md#one-translator-configuration-becomes-an-implicit-extension)
  items: a slash command, a scoped instruction rule, a custom subagent and a
  lifecycle hook. Each entry has the fields of the configuration key it
  mirrors (`agent-config.commands.<name>`, `agent-config.rules.<name>`,
  `agent-config.subagents.<name>`, `[[agent-config.hooks]]`), spelled
  `snake_case`, plus its `name` (a hook's `id`); a template or prompt may come
  from an Extension-relative file (`prompt_file`, `file`). The same validation
  as the configuration's applies (name syntax, the template grammar, neutral
  tool names, hook matchers). They derive `affects_sessions = true`. A
  `[[hooks]]` entry, and a `[[commands]]` entry whose template may run a shell
  command (`!{…}` inline, or a `prompt_file` the manifest check cannot read),
  are code-bearing and derive the `privileged` warning. The configuration's
  item of the same name shadows an Extension's, and the launch report names
  the Extension.
- **`[[options]]`** is the typed options schema (below); values
  interpolate into any piece via `${options.<key>}`.
- **`superseded_by`** is an optional author-side deprecation pointer to a
  replacement Extension (a ref or URL); it complements the admin-side removal
  remediation (see Removal → Disabled State).

The manifest stays `deny_unknown_fields`; every field above is a **known
field** of the one superset schema — there is no second manifest format.

### Reserved names

An Extension's configuration keys are `extensions.<name>.*`, in the same table
as the `[extensions]` section's own keys. The section's keys are therefore
**reserved names** that no Extension may take:

| Reserved name  | The section key it would collide with                                                                                                                                                                               |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `default`      | `extensions.default`, the default-set list                                                                                                                                                                          |
| `trust`        | `extensions.trust.*`, the install-time trust policy (`unsigned`, `require-signature`)                                                                                                                               |
| `agent-config` | the implicit Extension the `[agent-config]` configuration section becomes at launch ([Shared Agent Configuration](Shared-Agent-Configuration/README.md#one-translator-configuration-becomes-an-implicit-extension)) |

A name has 1 to 64 ASCII letters, digits, `-` and `_`, begins with a letter or a
digit, and is no name that Windows keeps for a device. It is one key segment and
one folder of the store. That folder has the name of its manifest, and neither
it nor its manifest is a link. The store's roots are searched in order, and the
first that holds the Extension decides. An entry of the name that is not used (a
link, or a folder whose manifest is a link or has another name) hides no later
root's; one that cannot be read ends the search. _Pending approval._
The manifest validator refuses a reserved or dotted `name` wherever a manifest is
validated — `ah extensions add|install`, a Marketplace fetch, and the
discovery of a built-in, which is then reported rather than listed. A
configuration layer that writes per-Extension keys under a reserved name (a
table at `extensions.default`, or a key under `extensions.trust` other than
the trust policy's) does not load, and the fault names the key
([Configuration → A layer that does not load](Configuration.md#a-layer-that-does-not-load)).
Every key the `[extensions]` section adds later joins this list.

### One Extension, agent pieces + workspace surfaces

Historically two "extensions" notions coexisted: this spec's `extension.toml`
(skills / MCP / credentials / agent plugins) and the
[Plugin-Framework](Plugin-Framework.md)'s `ah-extension.json` `ExtensionBundle`
(UI plugins + bundled agent skills + assets). The unified model **folds
the Plugin-Framework bundle into `extension.toml` as `[[ui_plugins]]`**, so a
single Extension carries agent-affecting pieces **and** workspace UI surfaces
under **one install/enable path**:

- `[[skills]]` / `[[mcp_servers]]` / `[[credentials]]` / `[[plugins]]`
  materialize into each agent at launch (Per-Agent Translation).
- `[[ui_plugins]]` install into the Plugin Host and render into the WebUI
  and TUI surfaces the Plugin-Framework defines.

Installing the Extension installs every part into the right place; enabling it
sets **one** `extensions.<name>.enabled` key (Configuration-Backed Enablement); resolving
it consults **one** `affects_sessions` classification. The Plugin-Framework's
`ah-extension.json` envelope is retired in favor of the `extension.toml` superset;
a Plugin-Framework plugin directory (`ah-plugin.json`) is now referenced
_from_ an Extension via a `[[ui_plugins]]` entry rather than wrapped by a
separate manifest.

### Type-aware plugin management

The Extensions service is the single management plane for every plugin part. The
part table in `extension.toml` is a closed type discriminator: agent-native
`[[plugins]]`, `[[ui_plugins]]`, `[[active_proxy_plugins]]` and
`[[project_materializers]]` have distinct
validators, compatibility rules, grant presentations, installation handlers,
and runtime handlers. An unknown code-bearing part type fails installation. The
Marketplace never guesses a runtime from a filename or executable extension.

For example, a response-correction Extension identifies its part explicitly:

```toml
name = "environment-corrections"
version = "1.0.0"
description = "Correct environment-sensitive tool calls."

[[active_proxy_plugins]]
id = "direnv-enforcer"
manifest = "active-proxy/direnv/active-proxy-plugin.toml"
```

Publishing and installation sign and content-address the entire Extension, including
every referenced part manifest and executable. Validation is atomic: no UI or
agent part becomes visible when an Active Proxy part is invalid, incompatible,
or escapes the package root. Install-time inspection never executes a plugin or
an author-defined install hook. An Extension's `[setup]` prompt is not an install hook: it runs only
when the user starts it after installation, as an ordinary session limited to a
setup plan a person approved ([`[setup]`](#setup-adapting-an-extension-after-installation)). `ah extensions info`, Marketplace cards, and the
install confirmation group grants by part type so response inspection/mutation
cannot be mistaken for a UI contribution.

Runtime ownership is deliberately local. The Extensions/plugin manager resolves
installation, enablement, grants, versions, and immutable launch plans, but it
is not a process multiplexer on any plugin data path. The unified daemon embeds
one Rust `ah-plugin-host` instance for its UI/service plugins, while each
foreground LLM proxy embeds a separate instance for that proxy's selected
Active Proxy plugins. `ah-plugin-host` launches each plugin as its own child OS
process with a private bounded channel, deadline, resource budget, restart
budget, and circuit state. There is no separately deployed Plugin Host service,
global request queue, or shared child process between the daemon and a proxy.

Catalog reload, enablement, update, removal, revocation, and authorization
remain manager-owned. The owner process consumes the immutable plan, supervises
its own plugin children, and reports health/audit transitions back through the
shared control plane. Provider response bytes travel only between the owning
proxy and the relevant child, so a slow UI plugin, manager reconciliation, or a
different Active Proxy plugin cannot occupy that response channel. The current
`raw-tls-mitm-launch` topology creates one foreground proxy per agent session;
therefore its embedded host and children are session-scoped today. A future
pooled proxy would be a separate architecture change, not an implicit property
of the plugin system.

Enablement has two gates for an Active Proxy part. The Extension must be installed,
entitled, trusted, enabled, and present in the effective session Extension set; the
session must then separately opt into `observe`, `correct`, or `enforce` and
select the plugin/rule IDs. Ordinary Extension enablement alone never changes an LLM
response. The resolved plugin versions and order are frozen for the session.
Updates apply to new sessions, and an emergency revocation terminates or demotes
the affected active lease without hot-swapping a process during an item.

### Concrete Active Proxy package schema (EX18e)

`[[active_proxy_plugins]]` is a strict table with exactly `id` and `manifest`.
IDs must be unique ASCII identifiers; manifest paths must be unique portable,
Extension-root-relative paths. An explicit `affects_sessions = false` is invalid.
Both Active Proxy and UI code-bearing parts derive the compatibility
`privileged` warning. Neither classification grants execution or mutation.

The nested TOML schema below is version 1 of the **dedicated Active Proxy**
package protocol. It does not extend the frozen UI Plugin Protocol. All tables
deny unknown fields; all fields shown are required except `stages.transformer`,
which is present exactly for mutators. The digest values illustrate the Blake3
digest of empty fixture files; an actual publisher must substitute its exact
packaged executable/data bytes and their digests.

```toml
schema_version = 1
protocol_range = "^1.0"
minimum_host_version = "0.1.0"
platforms = ["windows-x86_64"]
item_kinds = ["tool_call", "text"]
resources = [{ path = "active/data.json", digest = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262" }]
capabilities = []

[concurrency]
max_in_flight = 1
order_independent = true

[limits]
deadline_ms = 1000
memory_bytes = 16777216
max_message_bytes = 65536
queue_capacity = 4
stderr_bytes = 4096
restart_budget = 1

[[entrypoints]]
platform = "windows-x86_64"
path = "active/plugin.exe"
digest = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
argv = []

[[rules]]
id = "command"
revision = "1"
role = "mutate"
applicability = { providers = ["openai"], clients = ["codex"], tools = ["shell"] }
read_set = [{ kind = "tool-field", tool = "shell", pointer = "/command" }]
write_set = [{ kind = "tool-field", tool = "shell", pointer = "/command" }]
composes_after = []
deterministic = true
idempotent = true
compatibility_fixtures = []
stages = { matcher = "shell-matcher", validator = "shell-validator", transformer = "shell-transform", output_validator = "shell-output" }

[rules.policy]
item_kinds = ["tool_call"]
risk_class = "silent_safe"
fallback_policy = "block"
required_project_evidence = []
required_executables = []
limits = { deadline_ms = 500, memory_bytes = 8388608, max_message_bytes = 32768, queue_capacity = 2, stderr_bytes = 2048, restart_budget = 0 }
```

Concrete field rules:

- `protocol_range` is a SemVer requirement for the dedicated protocol, currently
  `1.0.0`; `minimum_host_version` is an exact SemVer minimum. Structural parsing
  is not host compatibility. Installation separately checks the actual host
  version, build platform and protocol before store/config mutation. A catalog
  may inspect a structurally valid package for another platform.
- `platforms` and `entrypoints.platform` match one-to-one. Supported spellings
  are `windows-x86_64`, `windows-aarch64`, `linux-x86_64`, `linux-aarch64`,
  `macos-x86_64` and `macos-aarch64`. Each entrypoint has an Extension-root-relative
  `path`, 64-hex Blake3 `digest`, and frozen literal `argv` (at most 256 arguments,
  each at most 4096 bytes). No NUL, option template, PATH launcher or implicit
  shell is supported. An interpreted implementation must package its launcher
  and referenced inputs or use separately approved, pinned broker facilities.
- `resources` and each rule's `compatibility_fixtures` contain `{path, digest}`
  entries. All referenced files are captured with the same no-follow held-handle
  mechanism as skills/UI parts. Paths are portable and cannot overlap other
  declarations, escape the package, use aliases, or name management sidecars.
- `item_kinds` is a nonempty set of `tool_call` and/or `text`. Rules declare a
  nonempty subset in `policy.item_kinds`. A `tool-field` target names an exact
  tool and non-root RFC 6901 pointer; `{kind = "text"}` names provider text.
  Targets must belong to the rule's declared item kinds. No opaque media target
  is available.
- `role` is `observe_original`, `mutate`, `validate_final` or `observe_final`.
  Only mutators have write sets and a transformer. Mutators must claim
  determinism, idempotence and order independence; packaging does not prove
  those claims. Rule IDs are unique. Revisions and stage identifiers are ASCII
  identifiers, never executable paths or imports. Empty applicability filter
  sets mean unrestricted applicability in that dimension. Nonempty sets contain
  exact provider, client or tool identifiers, not patterns.
- `composes_after` lists other rule IDs; self-dependency is invalid. A nonempty
  list requires captured compatibility fixtures. Actual pairwise compatibility,
  target overlap, ordered session compilation and semantic fixture execution
  remain engine work; packaging alone does not qualify composition.
- `policy.risk_class` is `observe_only`, `silent_safe` or `approval_required`.
  Observe-only rules cannot mutate or validate. `fallback_policy` is
  `passthrough` or `block`. `required_project_evidence` lists portable project
  read subtrees. `required_executables` lists `{catalog_id, digest, version_range}`
  broker requirements with exact external executable digests and SemVer ranges.
- Resource ceilings are explicit both per plugin and per rule. All sizes/counts
  except `restart_budget` are positive. Structural maximums are 300000 ms,
  16 GiB memory, 32 MiB message/stderr, 4096 queued items, 100 restarts and
  1024 in-flight items. Per-rule limits cannot exceed the plugin maximum.
  These are request-validation bounds, not implemented process confinement.
- `capabilities` contains strict registry requests `{name, scope, required,
reason}`. Supported broker names are `project.files.read`,
  `project.files.write`, `network.connect`, `secret.use`, `process.execute`,
  `catalog.read`, `secret.plaintext.read` and `process.ambient`. Existing typed
  scope atoms apply; catalog scope is `{kind = "catalog-digest", id, digest}`,
  plaintext uses `{kind = "named", id}`, and ambient uses
  `{kind = "ambient", facility}` with `clock`, `random`, `environment` or
  `child_processes`. Unsupported capabilities fail closed.

The shared canonical envelope derives `plugin.execute` with a subject-bound
`packaged-code` atom, `response.item.read`, `response.rule.apply`, exact response
read/write atoms, evidence reads and `plugin.resources`. Rule atoms bind each
rule ID, role, applicability, read/write targets, composition constraints and
security policy together. Swapping targets between two rules is a capability
change even if the package-wide target union is unchanged. Broker executable
and catalog digest changes also require review. Own code digest, stage names
and revision changes remain package identity changes, not additional brokered
`process.execute` requests. Consequently a genuine same-publisher code-only
update can pass the shared same-capabilities comparator. Reasons, set order and
duplicate capability atoms do not change normalized requests.

No option can modify any nested field in version 1. Executable identity,
arguments, maxima and security metadata are frozen from captured bytes. The
complete-payload hash includes every nested manifest, referenced executable,
resource, fixture and execution-intent marker, with no legacy digest fallback.
Genuine old skill-only hashes are preserved. Existing limits remain 32 MiB per
file, 128 MiB total, 4096 entries and 32 path components; nested manifests are
limited to 1 MiB.

The immutable `VerifiedArtifact` derives account-bound requests only after a
successful v2 account/key signature verification. Legacy v1 account labels,
mutable `Extension.manifest`, parsed catalog metadata and CLI/HTTP display cannot
become grant authority. All inspection paths share the captured typed projection
and label it **grant-blocked / runtime unavailable**. They never reopen nested
files to derive authority or execute install hooks. Installation and ordinary
Extension enablement do not activate correction.

This slice is packaging and inspection, not owner approval, an immutable session
launch plan, or implemented PluginHost confinement. Actual installed-store and
configuration updates still use the existing non-transactional path; successful
immutable verification/staging must not be confused with an atomic installation.
Persisted authenticated grants, atomic installation, runtime enforcement and
original EX18 / Active Proxy M1 completion remain open.

### Capability-bearing parts and grants

`privileged` is retained in catalog and API projections for compatibility, but
has one narrow meaning: **the Extension requests at least one security-sensitive
capability**. In the current schema that is true for credentials, MCP servers,
and agent-native plugins; Active Proxy and other code-bearing plugin part types
also derive it. A skills-only Extension remains repo-appropriate. Unknown part types
or capabilities fail closed and are treated as capability-bearing until a
trusted host understands them.

This classification answers whether lower-trust configuration may enable the
Extension by itself: a launch refuses a privileged Extension that only an
untrusted layer (the repository files, a workspace file not at its enrolled
revision) enables, whether through its `[extensions] default` list or its
`extensions.<name>.enabled` key, unless a trusted layer enables or lists it too
(the monotonic floor; a lower-trust layer may always disable). It does **not**
grant process execution, network, secrets, filesystem access, provider-content
access, response mutation, or any other authority. Those decisions use a
normalized **capability envelope**:

```text
CapabilityRequest {
  name,                       # versioned registry name
  scope,                      # canonical structured scope, never display text
  required,                   # false means the part can operate without it
  reason
}

CapabilityGrant {
  extension, part_type, part_id,
  publisher_identity,
  capability_name, scope,
  approved_by, approved_at
}
```

Each typed part adapter derives or validates its requests. Examples include
named secret use, network egress to a canonical host set, one executable or
brokered formatter digest, project-filesystem read/write subtrees, UI data
views, tool-call argument read/write fields, provider text inspection, and
provider-response mutation. A broad capability does not imply its narrower
siblings: `response.read.tool_arguments` does not grant
`response.write.tool_arguments`, and neither grants arbitrary response text or
provider credentials.

The effective envelope is the intersection of the signed manifest request, the
installer/owner grant, any organization ceiling or deny pin, and capabilities
the selected runtime can actually confine. Repository content may select an
already installed part but cannot create or widen a grant. Revocation narrows
the effective envelope immediately. A part missing a required capability is
installed but has state `grant-blocked`; it is never loaded and its missing
grant and remediation are visible. Optional denied capabilities are omitted
from the runtime handle. This lets a user approve only the access they intend
without turning `privileged` into an indivisible trust decision.

**Where the owner grant lives.** On a machine, the installer/owner grant is the
machine owner's own configuration (the user scope); every other configuration
layer either sets the administrator ceiling (the system scope and the database
organization, team, workspace and repository scopes) or can approve nothing
(repository files, the environment, flags). A server organization has no
configuration layer of its own that may approve: every database scope is an
administrator ceiling. Its owner grant therefore lives in the **organization's
owner grants record**, one `extensions`-rooted document per organization in the
server's database, holding the install record (`extensions.<name>.installed`,
`.parts`) and the approvals (`extensions.<name>.grants`) of each Extension the
organization installed. Only the server's install, approve and revoke routes
write it, each authorized as an organization owner or operator; it is the owner
layer the runtime grant broker reads for that organization. The organization's
`extensions` configuration fragment stays the administrator ceiling over it.
(Operator decision, 2026-11-27.)

The install record also names each UI plugin it installed by its
`ah-plugin.json` id (`extensions.<name>.installed.ui-plugins`, id → part id).
That is the **link** from a plugin the plugin host runs to its installed
Extension, its part and its publisher: a plugin whose id no installed
Extension of the organization names has no link, and nothing it asks for is
granted ([Intents](Intents.md) § Capabilities, "Whose grant"). The plugin host
runs one plugin per id, so an install whose UI plugin's id another installed
Extension already uses is refused.

_Known limit (manager, 2026-11-27):_ on hosted PostgreSQL the owner grants
record's table takes the forced tenant floor with no serving authority, like
the other tables only a single-tenant server uses, because installing an
Extension on a multi-tenant server is not offered yet. Until it is, a hosted
organization has no owner layer, so none of its hosted plugins holds a grant
(issues/2026-11-27-hosted-postgresql-serves-no-extension-owner-grants-record.org).

✓ _Approved 2026-11-28 by operator (relayed by fm-mgr) (2026-11-16, revised
2026-11-24):_ the capability
a connector's tool entry names (`ledger.read`, `cms.publish.public`,
`contracts.send`) is not a
part capability. A part capability is what the part may reach. A connector
capability names the effect of one call and who may decide it, and comes from a
closed registry the manifest cannot extend
([Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls)).
A tool entry or rule names a top-level capability of that registry: a family
capability for a read or local call, a write's named capability for a write.
The server derives the connector and tool capabilities beneath it from the
installed connector's name and tool names, so installing a connector adds
those names but no family, class or bundle (revised 2026-11-27 to the
operator's answer of that day, relayed by fm-mgr, and on 2026-11-28 to cover
writes as well;
[Capability sets](Department-SaaS-Connectors.md#capability-sets-families-connectors-and-tools)).
The two are granted separately: a part capability at install, a connector
capability to an org role or a session.

Install confirmation groups requests by `(part_type, part_id)`, shows required
versus optional requests and their scopes, and records the approver. A user can
approve, narrow, or deny optional requests. An administrator-managed install
uses administrator-authored grants; a repository can never answer the prompt.
Every launch plan contains the exact effective grant fingerprint, and every
brokered use is checked against it and audit-logged.

Capability names and scopes have a versioned registry with canonical comparison
rules. Equality and update decisions compare the normalized semantic envelope,
not JSON/TOML spelling, array order, labels, or localized descriptions. A
publisher identity/key change is never equivalent to an existing grant.

The initial library registry uses `schema_version = 1`, closed capability names,
and typed scope atoms: portable project-relative subtrees, exact DNS host/port
pairs, named secrets/views, executable digests, exact tool-field JSON pointers,
and provider text. Unknown names, versions, fields, or incompatible scopes fail
closed. Project paths use case-sensitive `/` components; absolute paths, dot
components, backslashes, device names, globs, and ambiguous platform spellings
are rejected, not silently broadened. Parent filesystem subtrees cover children;
tool-field pointers grant only the exact field, not descendant fields. Brokers
must still bind these logical scopes to confined filesystem/network operations.
Canonical equality ignores reasons, ordering, duplicate atoms, and redundant
covered subtrees, but retains the independent required-access set.

`ah-extensions::capability` is a pure comparison/resolution foundation. Its validated
identity includes Extension name, part type/ID, publisher account, and signing key.
Constructing an authority does not authenticate an approver or verify a signed
manifest. Typed part adapters, trusted configuration writes, persisted approval
provenance, launch projection, and broker enforcement remain EX18 integration
work; the compatibility `privileged` flag is not an input to this resolver.

A gated executor (a connector that ships route, command or tool maps; see
[Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors))
requests, besides the names above, `gate.operations`, whose scope is the
canonical set of operations, tiers and capabilities its maps reach, so that a
route moved to a more permissive tier changes the envelope that update
authorization compares. _(Approved 2026-12-01 by ZK (drop-in package).)_

### Per-plugin update authorization

Update automation is a durable delegation, distinct from install, enablement,
and capability grants. The initial install defaults to
`only-manual-update`. The user selects a package default and may override it for
each `(part_type, part_id)` plugin:

| Policy                                        | Automatic-update rule                                                                                                                                                                                                                                          |
| --------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `only-manual-update`                          | Never update automatically. Every newer candidate remains pending until an authorized user approves that exact candidate.                                                                                                                                      |
| `auto-update-only-with-the-same-capabilities` | Update automatically only when the candidate has the same publisher identity and exactly the same normalized requested capability envelope for that plugin. Added, removed, widened, or narrowed capabilities require review.                                  |
| `auto-update-always`                          | For a candidate signed by the same publisher, update automatically and extend the plugin's grants to newly requested capabilities within the administrator's hard ceiling. Selecting this policy is explicit advance consent and receives a high-risk warning. |

`auto-update-always` does not bypass signature/content verification, immutable
version rules, publisher continuity, revocation, entitlement, an organization
deny/pin, unsupported protocol/platform requirements, or a capability the host
cannot safely confine. These are hard blockers, not update-policy choices.
Changing publisher identity always requires manual approval. Downgrades are
manual unless an administrator invokes a separately audited rollback.

An Extension version remains one signed, content-addressed, atomic artifact; Agent
Harbor never mixes plugin files from different versions. Therefore **all**
affected policy subjects must permit the candidate before an automatic update
can install. A package-level `extensions.<name>.update-policy` governs non-plugin
payload and is the default for plugins without an override;
`extensions.<name>.plugins.<part-type>.<part-id>.update-policy` supplies the requested
per-plugin policy. If any changed part says manual, any same-capabilities check
fails, or any hard blocker applies, the whole candidate stays pending. Unchanged
parts do not create a barrier.

A release changing only version/signature bookkeeping still consults the package
default. Having no changed payload or plugin parts never authorizes unattended
installation by itself.

Update policy and grants are security-critical keys in the `extensions`
configuration fragment and participate in normal precedence and pins. Installed
versions retain their exact grant fingerprint for provenance. An update affects
new plugin processes and new agent sessions; runtimes that freeze versions for a
session, including Active Proxy, never hot-swap a candidate into an in-flight
transaction.

`ah-extensions::update_policy` evaluates a complete supplied snapshot and returns
global and per-changed-subject blockers. Each hard check must be explicitly
passed; absent or unchecked evidence blocks automation. The caller must verify
the signed whole-artifact snapshot, supply release ordering and authenticated
delegation from configuration, and revalidate before an atomic install. This
pure decision API performs no installation or grant persistence and does not
claim that `auto-update-always` consent has been collected by constructing an
enum value.

### Pending-update reconciliation and suppression

The Marketplace reconciler compares each installed Extension with the highest
eligible signed candidate after catalog reload and periodically thereafter. A
candidate that cannot auto-update is a **standing condition**, not a one-shot
toast. The reconciler publishes one level-triggered
`ExtensionUpdateAvailable` notification per installed instance, with a stable
correlation identity derived from tenant/install identity, Extension, and publisher.
The candidate version plus immutable artifact digest is the notification's
generation key. Its payload includes the policy decision, every affected plugin,
the normalized capability diff, hard blockers, release provenance, and the
actions the caller is authorized to take.

The notification remains active across restarts and catalog refreshes while the
candidate is still pending. Reading or acknowledging it does not clear the
condition. Installing, removing, revoking, or making the candidate ineligible
retracts it. When a newer candidate supersedes it, the old generation retracts
and a new correlation generation is published, even if the older one was
suppressed.

An eligible user may **suppress this exact update**. Suppression is scoped to
the viewing principal and installed instance and keyed by candidate version plus
immutable artifact digest. It removes that generation from the active Updates
tab and its badge, persists across devices/restarts, and remains inspectable in
a Suppressed filter/audit view; it does not approve, install, or hide the update
from other eligible administrators. The same generation does not re-alert.
Any newer version creates a new generation and surfaces immediately. Marketplace
versions are immutable, so observing different bytes for the same
publisher/name/version is a trust failure rather than a way to evade
suppression.

## Credential Integration

An Extension's `[[credentials]]` reuse the existing vault with **no new
crypto**: each secret is another sealed object with its own per-secret
DEK under the RUK → UMK → identity → DEK envelope
([Platform-Login-and-Credential-Sync](Platform-Login-and-Credential-Sync.md)
§"Key hierarchy"), so it syncs across devices, shares to a team by
re-wrapping one DEK, and rotates independently. Adding a **new credential
type** (the Figma PAT/OAuth is the first beyond agent logins) is:

1. register the credential kind in the `(name, agent|service)` model
   (`bearer_token`, `oauth_subscription`, `api_key` classes already
   exist);
2. optionally add a **refresh adapter** — a per-service script that mints
   or rotates the credential via `ah browser`/`ah desktop` + AMPA,
   generalizing `ah credentials reauth --method web`.

At launch the resolved credential is materialized into the sandbox as the
Extension declares (`inject_as = { env = … }`, a keychain entry, or a config
file), never persisted in the repo.

**Every credential that declares its hosts is brokered** (☐ planned outside the
`saas-connector` category). A `[[credentials]]` entry of any Extension declares
its `service` and `hosts`, the HTTPS hosts the credential is sent to (exact
names, no wildcards). The
`inject_as` target then receives the placeholder `ah_broker_ref:<svc>:<cred>`,
and the session's egress broker, outside the sandbox, substitutes the secret
only on requests to those hosts, and never after a redirect to another host, as for
a connector (below). A credential that
cannot be brokered (not HTTPS-only, or no declared hosts) is not given to the
Extension, and the launch says so. The rule applies to each Extension once the
broker serves it; `figma-wireframing` is the first, with the service `figma` and
the hosts `api.figma.com` and `mcp.figma.com`. _Design choice, 2026-12-23._

**Which vault entry** (operator decision H, approved 2026-11-19; this wording
approved 2026-11-21 by operator, relayed by fm-mgr). The vault keys a service
credential by
`(name, service)`, the `--credential` and `--service` of `ah credentials add`.
A `[[credentials]]` entry may declare `service`, 1 to 64 ASCII letters,
digits, `_` or `-`; the launch then opens exactly the entry `(name, service)`,
and an entry of the same name under another service is a different
credential. Without `service` the launch opens the one entry whose sealed name
is `name`, under whatever service, and refuses none or several. Every
credential of a `saas-connector` must declare `service` (its name obeys the
same rule), because the service is the `<svc>` of the placeholder
`ah_broker_ref:<svc>:<cred>` the session is given and the binding the egress
broker looks up; the Extension's own name is never a vault service
([Department-SaaS-Connectors](Department-SaaS-Connectors.md) § "Extension
Manifest Schema"). The setup hints of `ah workspace init --with`, the
WebUI's credential status and the broker's binding use the declared service
too.

A credential is used only when the `name` and `service` sealed inside it are the
ones its vault object id stands for, and the ones that were asked for. Otherwise the
launch, the egress broker and every other reader refuse it: it is not bound, a launch
injects no credential at all, and no other identity is used instead, such as the
host's own cloud credentials. The error names the vault object id, never its content, and says to
save the credential again. A credential that is looked up by name alone and that no
object holds under that name is reported as not in the vault.

**SaaS connector credentials are always brokered** (operator decision G,
2026-11-15; [Department-SaaS-Connectors](Department-SaaS-Connectors.md)
§ "Credential Vault Acquisition and Egress Brokering"). For an Extension in the
`saas-connector` category the declared `inject_as` target receives the
placeholder `ah_broker_ref:<svc>:<cred>`, never the sealed secret; the session's
egress broker, outside the sandbox, substitutes the secret only on requests to
the connector's allowed hosts. There is no per-connector switch: the
`broker_only` field once proposed for `[connector_policy]` does not exist, and
the table refuses it as an unknown key. ✓ The brokered launch is built
(Department SaaS Connectors M7d; this wording approved 2026-11-21 by
operator, relayed by fm-mgr): the launch starts the session's egress broker
with the connectors'
credentials bound from the vault before anything is materialized (a
credential it cannot bind refuses the launch), writes the placeholder into
each declared target without reading the vault for it, and gives the
connector's MCP server the broker's proxy and CA; a task the REST server
launches hands its connectors to the launcher it spawns, which does the same.
No connector credential is ever materialized in cleartext: a launch that
cannot run the broker refuses a connector declaring one (and refuses a
write-gated one in any case, decision C). A session under a third-party grant (`third_party_no_store`)
that enables any connector declaring a credential is refused at launch on every
path (operator decision F3), until the out-of-uid broker serves connector
hosts.

**Executor credentials are never a session's** (the write-scopes decision,
option (b), approved 2026-11-19 by operator, relayed by fm-mgr; this wording
approved 2026-11-21 by operator, relayed by fm-mgr). A `saas-connector`'s
`[[credentials]]` are
the session's, with read scopes; the write scopes of its approved calls are in
`[[executor_credentials]]`, the same shape, following decision L's rule for a
server-only credential. No launch path materializes an executor credential:
its placeholder is written into no target, the session's egress broker does
not bind it, and a session launch does not open the vault for it. Only the
server's approved-call executor binds it, in the broker it starts for one call
([Department-SaaS-Connectors](Department-SaaS-Connectors.md) § "Approval
Proposals", "The stdio executor"). An executor credential declares `service`,
is injected as an environment variable, and has a name no `[[credentials]]`
entry of the Extension has; only a connector with write-gated tools declares
one.

### Migrating the Figma setup off a plaintext `.mcp.json`

The repo-root `.mcp.json` historically wired Figma the hand-rolled way — a
`figma-context` server with a plaintext env field:

```jsonc
// .mcp.json (the pre-Extensions hand-wiring)
"figma-context": {
  "command": "npx",
  "args": ["-y", "figma-developer-mcp", "--stdio"],
  "env": { "FIGMA_API_KEY": "${FIGMA_API_KEY}" }
}
```

That entry carries **no secret in the repo** — `${FIGMA_API_KEY}` is an
env _reference_ that resolves from each developer's shell. The Extensions path
replaces the reference (and the per-machine `export FIGMA_API_KEY=…` it
depends on) with a synced, sealed vault credential:

1. **Seal the token into the vault** (EX1). The token is taken from you
   here; it is never written to the repo:

   ```sh
   ah credentials add --service figma --credential figma-pat --kind bearer_token
   ```

2. **Add the shipped `figma-wireframing` Extension** (EX5). `ah` ships this
   Extension in its standard library at `ah-lib/extensions/figma-wireframing/`
   (embedded in the binary), so it is installable from the shipped
   directory:

   ```sh
   ah extensions add figma-wireframing --from ah-lib/extensions/figma-wireframing
   ```

At launch (EX4) `ah` translates the Extension into each agent's native format
and injects the sealed `figma-pat` as the `FIGMA_API_KEY` env var into the
agent-spawned MCP — the same variable the `.mcp.json` entry named, now
sourced from the vault instead of a plaintext env field.

**Non-breaking transition.** The `.mcp.json` `figma-context` entry is kept
as-is (`.mcp.json` is strict JSON and cannot carry an inline comment), so
developers who still `export FIGMA_API_KEY` in their shell keep working
during the transition; the vault-backed Extension is the recommended path
going forward. (The Extension's `figma` MCP is the official remote Dev-Mode
server at `https://mcp.figma.com/mcp`, which reads+writes; the legacy
`figma-context`/Framelink stdio server was read-only.)

## Layering, Defaults & Per-Task Overrides

Extensions enablement, options, capability grants, and update policies are ordinary
configuration, resolved through the layered system in
[Configuration](Configuration.md). Extensions owns one named
**config fragment** — the `extensions` fragment — at each configuration scope, and
its state is expressed as **per-extension keys** rather than a single array:

- **Enablement:** `extensions.<name>.enabled = true | false`.
- **Options:** `extensions.<name>.options.<key> = <value>`.
- **Capability grants:**
  `extensions.<name>.plugins.<part-type>.<part-id>.grants = […]` (trusted scopes
  only).
- **Update policy:** `extensions.<name>.update-policy` with optional per-plugin
  overrides under `extensions.<name>.plugins.<part-type>.<part-id>.update-policy`.

```toml
# .agents/config.toml (repo scope) — applies to every workspace including this repo
[extensions.figma-wireframing]
enabled = true
[extensions.spec-review]
enabled = true

[extensions.repo-stats.options]
project = "storefront"
window  = "90d"
```

The same keys appear in the reform's `config_fragments` table as the `extensions`
fragment at each database scope (`org` | `team` | `workspace` | `repo`); the
resolver assembles the config-file layers and the database `extensions` fragments and
merges them with the **general, source-agnostic merge engine** — Extensions adds no
bespoke merge logic.

- **Per-extension keys realize the "default = union of scopes" intent by
  construction.** Different scopes enabling _different_ Extensions accumulate under
  the standard merge — the union is what the disjoint `extensions.<name>.enabled`
  keys produce, with no special union pass. A conflict on the _same_ Extension (one
  scope sets `extensions.<name>.enabled = true`, another `false`) resolves by the
  normal layer precedence, and a **pin** can force the outcome.
- **Precedence** follows the standard chain
  ([Configuration Layers and Precedence](Configuration.md#configuration-layers-and-precedence)):
  a database repo `extensions` fragment sits above the in-tree repo scope, so an
  admin can override a committed `extensions.<name>.enabled` without a commit, and a
  database-repo-vs-in-tree conflict resolves database-wins with a warning surfaced
  in `ah config <key> --explain`.
- **Security decisions are enforced by pins, not a bespoke floor.** Enablement,
  capability grants, and update delegations are security-critical. An org/team
  admin can mandate or forbid an Extension and cap its grant/update keys through the
  fragment's `enforced` array (see
  [Grants via Pins](#grants-via-pins-security-critical-enablement)).
- **Per-task overrides** are launch flags on `ah <agent>` /
  `ah agent start` (NOT a session command): `--with <extension>` /
  `--without <extension>`, resolved _after_ the config layers merge (the
  `manager.auto-answer` pattern) and mirrored by a REST field on task
  creation: **`CreateTaskRequest.extensions = { with: [...], without: [...] }`**
  (serde default — omitting it falls through to the layered defaults),
  exactly as `manager.auto_answer` is carried on `CreateTaskRequest`.
- **Repo defaults propagating to every workspace** = the repo-scope
  `extensions` fragment / `.agents/config.toml` layer, inherited by any workspace
  that includes the repo.

### REST surface

- **Task creation** gains the `CreateTaskRequest.extensions` field above.
- **Extensions management** (for the CLI, GUI, and Marketplace) adds
  endpoints under `/api/v1/extensions` — list/info, add/remove on a scope's
  default set, install (fetch + verify + add-from-file), and publish
  (gated by `publication.approve`). Specified in EX5/EX6. Adding, removing
  or publishing an Extension over REST needs the organization owner or
  operator role. An Extension that carries nothing but site packs is the
  exception for publishing: a person's approval of each pack decides (see
  "Promotion and publication").
- **Grant and update management** adds per-part grant inspection/change,
  per-package/per-plugin update policy, pending-candidate list/approve/suppress,
  and capability-diff endpoints. These are specified in the EX18–EX20 plan.
- The management endpoints carry per-extension **options** and a **scope**
  (org/workspace/repo); the `with` selector accepts a structured
  `{name, version?, options?}` (see Options & Schema-Driven Dialogs).

## Relationship to the Configuration-System Reform

Extensions enablement, options, capability grants, and update policy are governed by
the general
[Configuration-System Reform](../milestones/Configuration-System-Reform.milestones.org)
mechanism rather than a bespoke DB-config subsystem of their own:

- **CFG1** (unified layer model + universal pins) supplies the precedence lattice
  the `extensions.<name>.enabled` / `extensions.<name>.options.<key>` / grant / update
  policy keys merge through, and the pins that enforce their ceilings.
- **CFG3** (`config_fragments` table, store, fragments, injection) supplies the
  `extensions` named fragment and its storage/injection at the `org` | `team` |
  `workspace` | `repo` scopes.
- **CFG7** (file references + virtual files) supplies the `ah-lib://` / `ah-db://`
  file-reference schemes that Extensions' file-valued fields use.

Extensions therefore owns exactly ONE named fragment (`extensions`) and no bespoke
configuration tables; enablement, options, grants, update policy, and
disabled/remediation state ride the general engine. Pending-update delivery and
per-user suppression reuse Notification Routing's generic notification and
suppression records rather than an Extensions-only inbox table.

## Configuration-Backed Enablement

Extensions owns a named **`extensions` config fragment**. Enablement, per-extension options,
capability grants, update policy, **and** the admin disabled/remediation state
live in the reform's
`config_fragments` table as the `extensions` fragment at each scope
(`org` | `team` | `workspace` | `repo`), keyed by
`(org_id, scope, scope_key, fragment_name = "extensions")` — NOT in bespoke
tables. The stored `document` holds the per-extension keys:

- **Enablement:** `extensions.<name>.enabled = true | false`.
- **Options:** `extensions.<name>.options.<key> = <value>`.
- **Capability grants:**
  `extensions.<name>.plugins.<part-type>.<part-id>.grants = [<canonical grant>…]`.
- **Update policy:** `extensions.<name>.update-policy = <policy>` plus optional
  `extensions.<name>.plugins.<part-type>.<part-id>.update-policy = <policy>`.
- **Disabled state:** `extensions.<name>.disabled = true` with
  `extensions.<name>.disabled-reason` and the remediation keys
  `extensions.<name>.remediation` (an inline message string) /
  `extensions.<name>.remediation-file` (a file reference) — the
  admin-set state that an offered Extension was removed (see
  [Removal → Disabled State](#removal--disabled-state--remediation)). This is
  configuration too: an admin's removal is a configuration act that drives the
  server's in-memory state and thus the end-user surface, and modeling it as
  fragment keys gives it pins and `--explain` visibility for free.

The fragment's `enforced` pins array governs every security-critical enablement,
grant, and update-policy
dimension (see [Grants via Pins](#grants-via-pins-security-critical-enablement)).
Because the keys are **per-extension** and namespace-disjoint, the effective default
set is the UNION of every scope's enabled Extensions **by construction** under the
general merge — different scopes enabling different Extensions simply accumulate, and
a conflict on the same Extension resolves by layer precedence (a database repo
`extensions` fragment above the in-tree repo scope, etc.), with the reform's
database-repo-vs-in-tree conflict surfaced as a warning. There is no bespoke
union-of-three pass and no "database authoritative when present" reconciliation:
the general merge engine and the reform's conflict warning subsume both.

### Grants via Pins (security-critical enablement)

Capability-bearing Extensions may carry code execution, network egress, secret
access, or response mutation, so enablement, grants, and advance update consent
remain **security-critical**. What was formerly a bespoke monotonic floor for
privileged Extensions is now the reform's generalized **pins**
([Configuration → Non-overridable pins](Configuration.md#non-overridable-pins-generalized)):

- A org/team admin **mandates** an Extension by pinning
  `extensions.<name>.enabled = true`, or **forbids** it by pinning
  `extensions.<name>.enabled = false`, via the org/team `extensions` fragment's
  `enforced` array; the pin cannot be reintroduced (overridden) by a
  higher-precedence layer.
- A developer pin can constrain their own agents (a developer-scope pin the
  agents cannot override), exactly as any other pinned key.
- The same mechanism pins a maximum grant envelope and an update-policy ceiling.
  A lower-trust layer may narrow a grant or choose a more conservative update
  policy, but cannot add authority or move from manual/same-capabilities to
  `auto-update-always`. Repository configuration cannot write grant approval
  records at all.

These security decisions remain explicit and auditable; the pins section is the
single configuration enforcement mechanism, while the runtime still checks the
effective capability envelope on every brokered access.

### The plugin enablement file becomes a derived projection

The Plugin-Framework's per-`(org, plugin)` enablement — historically the
ephemeral `AH_PLUGIN_HOST_ENABLEMENT_FILE` plus an in-memory map that is **not**
rehydrated on boot — is replaced by the resolved `extensions.<name>.enabled` keys. On
host reload the enablement file is **regenerated from the resolved configuration**
(the merged `extensions` fragment across scopes): configuration is the source of
truth, the file is a read-only cache the supervised host consumes, and enablement
therefore **survives restart**. A pure `[[ui_plugins]]`-only Extension enables through
the same `extensions.<name>.enabled` key, so one enablement model serves both
agent-affecting and UI-surface Extensions.

## Enablement Resolution

The effective Extension set for a task is a resolution over the merged configuration,
the per-task/per-role overrides, and the operational disabled-state:

1. **Base set = the merged `extensions.<name>.enabled = true` keys.** The general
   merge engine combines the `extensions` fragment across every scope
   (`org` | `team` | `workspace` | `repo`) with the config-file layers; the
   set of Extensions whose merged `extensions.<name>.enabled` is `true` is the base
   default set. Because the keys are per-extension and disjoint, this is the union of
   all scopes' enabled Extensions by construction — no bespoke union pass. Pins on
   `extensions.<name>.enabled` are honored here (a pinned `false` cannot be
   re-enabled by a higher layer; a pinned `true` cannot be removed).
2. **Per-task and per-role overrides.** `--with` / `--without` (and their
   REST/role equivalents) apply on top of the merged base, `--without` beating a
   simultaneous `--with`, exactly as the `manager.auto-answer` pattern resolves
   after merge.
3. **Clamped by the entitlement gate + disabled-state.** The base-plus-overrides
   set is then clamped by (a) the **paid-SKU entitlement** gate (EX9), and (b) the
   **disabled-state**: an Extension whose merged `extensions.<name>.disabled` key is `true`
   is excluded and surfaced with its remediation (`extensions.<name>.remediation-file`
   markdown when set, else the inline `extensions.<name>.remediation` string). Both are read
   from the same merged configuration — the disabled marker is a fragment key like
   any other. Grant enforcement itself is not a post-merge clamp any more — it is
   the pins applied _during_ the merge in step 1.
4. **The final step** (Enabled-Practices EP1) — exclusive slots, slot contracts,
   `depends_on` and `conflicts` over the whole clamped set, explained with the
   origins of every enablement key involved ([Slots](#slots)).

Where an Extension resolves depends on its classification:

- **`affects_sessions = true`** Extensions resolve **per-task and per-role**
  (they change what an agent session can do).
- **`[[ui_plugins]]`-only (`affects_sessions = false`)** Extensions resolve
  **per-`(org, workspace)`** and are **always-on** for that workspace's
  surfaces — never per-task or per-role, because a workspace UI surface has
  no task to attach to.

`affects_sessions` is **manifest-derived** (see The Extension Model), not a
configuration key.

### Disabled State & Remediation (config keys)

The disabled/remediation state is **configuration**, not a bespoke table: an
admin's removal of an offered Extension is a configuration act, and the resulting
state drives the server's in-memory behavior and the end-user surface — exactly
what configuration does. It lives in the `extensions` fragment as per-extension keys,
written at the scope the admin manages (typically org/team):

- `extensions.<name>.disabled = true` — the admin disabled marker.
- `extensions.<name>.disabled-reason` — why (e.g. "removed from the offered catalog").
- `extensions.<name>.remediation` — an inline remediation **message string** (a short
  admin message, e.g. "install the replacement Extension from `<URL>`").
- `extensions.<name>.remediation-file` — a **file reference** the admin may set instead
  of (or in addition to) the inline string: an `ah-db://$org|$team/<name>` virtual
  file, an `ah-lib://<path>` asset, or a plain repo-relative path (the admin's
  choice of source, per the reform's
  [file-reference model](Configuration.md#file-references-and-virtual-files)).
  When `remediation-file` is set the consumer renders that file's markdown content;
  otherwise it renders the inline `extensions.<name>.remediation` string. Both may be
  set — the file is the richer form, the string a fallback/summary.

- **Pinned by the admin (fail-safe).** Removal **pins** `extensions.<name>.disabled`
  in the org/team fragment's `enforced` array, so no higher-precedence layer
  (a workspace/repo fragment, a repo config file, or a per-task `--with`) can
  resurrect a removed Extension. The pin is the fail-safe: a disabled Extension stays out
  until the admin clears it.
- The resolver excludes any Extension whose merged `extensions.<name>.disabled` is `true`
  and surfaces its remediation — the `extensions.<name>.remediation-file` markdown when
  set, else the inline `extensions.<name>.remediation` string (Enablement Resolution step 3b);
  see [Removal → Disabled State & Remediation](#removal--disabled-state--remediation).
- **Explainability for free.** Because the disabled marker is a fragment key,
  `ah config extensions.<name>.disabled --explain` reports the owning `extensions`
  fragment and pin state — no bespoke inspection path.
- The `[[options]]` **schema-driven form** stays extensions-specific UI, but only the
  stored VALUES are configuration keys (`extensions.<name>.options.<key>`).

## Options & Schema-Driven Dialogs

The `[[options]]` schema drives the first **schema-driven form** in the
product. Each option declares `key`, `type` (`string` | `bool` | `int` |
`enum` | `secret-ref` | `duration` | `json`), `label`, `description`, `default`, `enum`
(for the enum type), `schema` (for the json type), and `required`. Option **values** are user-settable and stored as
`extensions.<name>.options.<key>` keys in the `extensions` config fragment at the chosen
scope, and interpolated into skills and MCP servers via `${options.<key>}`. The
schema itself (the FORM) stays extensions-specific UI; only the stored VALUES are
configuration keys.

The schema renders into two dialogs:

- **The general settings dialog** — a per-extension options editor with a
  **scope picker** (`org` / `team` / `workspace` / `repo`), writing the
  `extensions.<name>.options.<key>` keys into the `extensions` fragment at that scope.
- **The launch-options dialog** — per-task option overrides for
  session-affecting Extensions, layered over the resolved scope options for
  that one task.

Surfaces:

- **CLI** — `ah extensions options <name> --set key=value [--scope
org|team|workspace|repo]` writes the `extensions.<name>.options.<key>` keys;
  per-task `--with <name>:key=value` overrides at launch. `ah config
<key> --explain` surfaces the owning `extensions` fragment and any pins for these
  keys.
- **REST** — `ExtensionsRequest` extends so `with` carries a structured
  `{name, version?, options?}` rather than a bare name; the management
  endpoints edit the `extensions` fragment keys and scope.
- **TUI** — mirrors the settings and launch dialogs.

A `secret-ref` option resolves through the **vault** to a sealed credential
rather than a plaintext value, so an option can name a secret without ever
carrying it in configuration. Secrets are excluded from the reform's virtual
files by design — the vault, not the `ah-db://` / `ah-lib://` file-reference
store, is the only source for secret material.

✓ **`duration`** ([Practice Extension Points](#planned-changes-practice-extension-points),
Enabled-Practices EP1) is the type for options that set an interval, such as
`agents-branch-workflow`'s `promotion-check-interval`. Its value and its
`default` are strings in the configuration duration syntax (`45s`, `30m`, `2h`,
`1d`; a bare number is seconds; one whole number and at most one unit, so
`1h30m`, `1.5h` and `30 m` are malformed), as for
[`notifications.slow-threshold`](Configuration.md#notifications-section). A malformed
`default` is rejected at install-time validation, naming the option, and a
malformed value when it is written (`ah extensions options --set`, which then
writes nothing); `${options.<key>}` interpolates the string as written. Only the
syntax is checked: a consumer that needs a floor (a schedule's one-minute
precision) applies it. The schema-driven forms validate it as they validate
`int`.

🚧 **`json`** (2026-11-11, operator decision recorded as
[Plugin-Framework PF-REQ2](Plugin-Framework.md#pf-req2); built 2026-11-17 for
a plugin manifest's `options`. For an Extension's `[[options]]` only the
declaration is built, on 2026-11-24, for a connector's `escalate` condition
([Department-SaaS-Connectors → The manifest rule](Department-SaaS-Connectors.md#the-manifest-rule)):
`type = "json"` and `schema`, which only a `json` option may declare and which
must be a JSON object. Still to come are validation against `schema`,
`ah extensions options --set` (it refuses a `json` option until then), a
`default` (refused until it can be validated) and the `${options.<key>}`
refusal below; until that refusal lands, a `json` option is left out of
interpolation, so a reference to one fails when it is interpolated) is the type for a
structured value, such as the promotion monitor's campaign map (a table from a
session description to its repositories). Its value is any JSON value, a TOML
table or array in a configuration file, validated against the option's
`schema` (a JSON Schema, draft 2020-12; absent, any value) when it is written
(`ah extensions options <name> --set key=<JSON>`, which writes nothing when it
does not validate) and at install time for its `default`. A `json` option has
no string form, so an Extension that interpolates it with `${options.<key>}`
fails install-time validation, naming the option. The schema-driven forms edit
it as text and validate it against `schema`.

🚧 **Options of UI plugins** (2026-11-11, the same decision; built 2026-11-17
for a plugin installed on its own, see
[Plugin-Framework → Plugin Options](Plugin-Framework.md#plugin-options); the
merge into an enclosing Extension's schema under `[[ui_plugins]]` is not built
yet). A
[Plugin-Framework](Plugin-Framework.md) plugin declares its own options in its
`ah-plugin.json` (`options`, with these fields and types except `secret-ref`)
and the plugin host passes the resolved values to it
([Plugin-Framework → Plugin Options](Plugin-Framework.md#plugin-options)). For
a plugin an Extension lists under `[[ui_plugins]]`, the Extension's option
schema is its `[[options]]` plus its UI plugins' `options`, stored under the
Extension's `extensions.<name>.options.<key>`; a key declared twice must agree
in `type`, `enum` and `schema`, or install-time validation fails naming it.
These values are read by the plugin host, not interpolated into pieces.

## Per-Role & Sub-Agent Extensions

A **role** carries its own Extension set, unioned with (and overridable
against) the task's session-affecting Extensions. A role is either a review
role or a session sub-agent (planning / implementation / reviewer / …).
Only `affects_sessions = true` Extensions are eligible per-role — a
workspace-surface-only Extension has no role to attach to.

- **Review roles.** `[[review_agents]]` in `.agents/config.toml` gains an
  `extensions` / `with` / `without` field, so a reviewer runs with its own
  Extensions in addition to prompt + model + blocking + trigger (today
  reviewers carry no Extensions).
- **Session-loop roles.** A general per-role Extensions config attaches an
  Extension set to each session-loop role.
- **Launch wiring.** The CLI and REST carry per-role Extension selection at
  launch; each role's effective set is `UNION(task session-affecting set,
role set)` with the role's `without` removing from that union.

## Per-Agent Translation

At launch the translator materializes the effective Extension set into each
agent's native surfaces, hooking the existing `<agent>-setup` bootstrap
and `ah-lib`/`.agents` delivery:

| Piece      | Claude Code                                                                                | Cursor                                                                                                                                                                        | Goose                     | Codex                            |
| ---------- | ------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------- | -------------------------------- |
| Skill      | `.claude/skills/<name>/SKILL.md`                                                           | the launch's delivery (`~/.cursor/skills/…` of a session-owned home; `.cursor/skills/…` on a remote executor or a role root)                                                  | (unverified)              | `.agents/skills/<name>/SKILL.md` |
| MCP        | the session's own `--mcp-config` (a `.mcp.json` entry on a remote executor or a role root) | the launch's delivery (`~/.cursor/mcp.json` of a session-owned home, else a new workspace `.cursor/mcp.json`; a `.cursor/mcp.json` entry on a remote executor or a role root) | `--with-remote-extension` | `config.toml`                    |
| Plugin     | plugin install                                                                             | extension                                                                                                                                                                     | `--with-extension`        | —                                |
| Credential | env/keychain per `inject_as`                                                               | env/keychain                                                                                                                                                                  | env/keychain              | env/keychain                     |

**Claude Code's MCP servers are not written into the workspace.** A local or
REST launch of Claude Code delivers an Extension's MCP servers through the
session's own MCP configuration: the launcher writes them into the
`--mcp-config` file under the session's home (the REST server first hands them to
the launch in an owner-only file of the session's, `--mcp-config` on
`ah agent start`). A repository's own `.mcp.json` is therefore never rewritten
during a session nor removed at teardown, and a session under a tool allow-list,
which loads no project file (`--setting-sources ""`), still receives the
Extension's servers. Materializing for a remote executor (into that executor's
home) or for a role root keeps the native `.mcp.json` file. In the translator
this is `TranslationOutcome::mcp_delivery` (`McpDelivery::SessionLaunchConfig`,
chosen per agent by `launch_mcp_delivery`); `materialize` and `teardown` touch the
native MCP file only for `McpDelivery::NativeFile`.

**The Cursor launchers' skills and MCP servers are not written by the
translator in a local launch**. The launch hands them to Shared
Agent Configuration delivery (`TranslationOutcome::for_local_launch`,
`SkillDelivery::LaunchConfig`), which places them under its rules and never
over an existing file.

Beyond the four columns above (facets re-checked against the configuration
survey of 2026-12-04, `docs/research/Agent-Configuration-Survey-2026-12/`, in
Shared Agent Configuration milestone SAC-M0): Gemini CLI, Copilot CLI and Amp
take skills at `.agents/skills/<name>/SKILL.md`, the location each of them
reads at both the project and the user scope, so the same path is right for a
workspace root and for a delivery home. Gemini CLI's MCP servers reach it
through its launcher's `settings.json` `mcpServers`, Amp's through
`amp --mcp-config` and Muse's through `muse -c mcpServers.<name>=…`. Goose,
Muse, OpenCode, Qwen Code, Grok Build, ZCode, MiniMax Code and Antigravity can
host skills, but Agent Harbor writes none for them yet, so their skill facet is
_unverified_, as are the MCP facets of Copilot CLI (its launch flag is not in
the current command reference), OpenCode, Qwen Code, Grok Build, ZCode and
MiniMax Code. The Antigravity GUI's MCP facet is _unsupported_
(`no-session-private-location`): its MCP servers are read from the
user's own `~/.gemini/config/mcp_config.json`, and the Antigravity GUI
launcher writes nothing in the user's own `~/.gemini`, so an Extension's
server is reported and nothing is materialized. The authoritative records of skills and MCP servers are the
`skills` and `mcp-servers` entries of the
[Agent Capability Model's configuration facet](Agent-Capability-Model.md#configuration-facet)
(`crates/ah-scenario-format/src/agent_question/config_facet_records.rs`),
pinned to the survey by the test `sac_m0_capability_facets_match_survey`;
the plugin facet stays in `AgentSoftware::extra_translation_capability` in
`crates/ah-domain-types`.

The translator queries the [Agent-Capability-Model](Agent-Capability-Model.md)
(`extension_piece_support`: the configuration facet for skills and MCP
servers, read at the version in `extra_translation_capability`, and the
plugin facet) to decide feasibility; an agent that cannot host a piece yields
an honest _unsupported_ result, surfaced to the user, never a silent no-op.

The Shared Agent Configuration pieces (`[[commands]]`, `[[instructions]]`,
`[[subagents]]`, `[[hooks]]`) are translated with the implicit `agent-config`
Extension by `ah_agents::agent_config`, one module per concept, under the
delivery rules and capability facets of
[Shared Agent Configuration](Shared-Agent-Configuration/README.md#delivery-where-translated-artifacts-go);
each launch reports them in its launch report. Commands have emitters
([Commands.md](Shared-Agent-Configuration/Commands.md)); the other three are
reported `unsupported` until their milestones add them.

## Site packs (SITE-REQ1–SITE-REQ6)

Decided by the operator on 2026-11-17. Agents that work with web sites (an
accountant harvesting bank statements and portal invoices, an acquisition agent
watching dealers, marketplaces and a hosting provider's auction) build site
tools as they go: `ah browser` run-scripts that log in through a profile,
navigate, and export. Until now each such tool lived only in the workspace that
wrote it. A **site pack** makes that knowledge a shareable, maintained unit, so
the library of supported sites grows over time instead of being rewritten per
workspace.

### SITE-REQ1: Site knowledge is packaged as a site pack, one format for every source `[status:approved]`

A site pack is a piece of an Extension (`[[site_packs]]`). It holds the
site's run-scripts and harvesters and a descriptor: the site's name and class
(for example dealer shop, classifieds, hosting console, bank portal), the
domains it may reach, how a login is acquired (none, an interactive login
request, an API key), the site's default mode and terms posture
(SITE-REQ4), the fixtures its tests run against, and a health check
(SITE-REQ5). The same format serves packs bundled with Agent Harbor, packs
from the marketplace, an organization's own packs in `.ah/org/`, and packs an
agent wrote in its workspace.

### SITE-REQ2: Global sites ship bundled, regional sites come from the marketplace, agent-written packs can be promoted `[status:approved]`

Packs for sites used worldwide (for example eBay and the large hosting
providers) ship with Agent Harbor as bundled Extensions in ah-lib, disabled
until a person enables them; they are add-ons like any other, not code built
into the product. Packs for sites of regional significance (a country's
classifieds, its banks, local dealers) are distributed through the Extensions
Marketplace. A pack an agent wrote in a workspace's `tools/` can be promoted to
the organization's set or published to the marketplace only after a person has
reviewed it, and publishing outward is gated by `publication.approve`
([Organizational-Context](Organizational-Context.md)).

### SITE-REQ3: Pack code is trusted code, so only signed or person-reviewed packs run in a credentialed browser `[status:approved]`

A site pack's scripts run as first-party code inside the browser that holds the
site's login, while the reasoning agent stays untrusted and receives only the
files and status the scripts produce. Agent Harbor therefore runs a pack in a
credentialed profile only when the pack is signed (bundled or marketplace,
under the marketplace's trust rules) or a person has reviewed and approved that
version (organization and workspace packs). The browser host refuses any origin
outside the pack's declared domains, and a new version of a pack needs the same
approval again before it runs.

### SITE-REQ4: A pack carries its site's terms posture, which sets the default mode `[status:approved]`

A pack declares how the site's terms treat automated agents, and that sets the
site's default mode ([Browser-Command.md BRW-REQ3](Browser-Automation/Browser-Command.md)):
a site whose terms forbid agents (eBay since 2026-02) ships `operator-only`, so
agents only read alert mail about it; a site that allows reading but
restricts automated messaging ships `read-only`. The operator can change the
mode per profile; the pack's declaration is the starting point and the stated
reason.

### SITE-REQ5: Installed packs are kept working through scheduled health checks `[status:approved]`

Each installed pack's health check runs on a schedule through the real-site
suite (BRW-REQ1) and reports pass, challenge, blocked or broken per site. A
broken pack raises an issue for its owner: the publisher for a bundled or
marketplace pack, and for an agent-written pack a repair task for the workspace
that wrote it, whose fix goes through the same review before it runs. Every
pack keeps its version history, and a site that starts blocking is reported,
never retried harder.

**Settled reading (SP3, 2026-11-25).** "On a schedule" means: the installed
real-site schedule (`ah browser real-sites schedule install`, the operator's
opt-in per-user supervisor job of BRW-REQ1) covers every installed pack's
health check. Installing a pack registers nothing with the supervisor; the
next run of the installed schedule picks the pack up. `ah browser real-sites
schedule status` lists the installed packs' checks (`pack_checks`) and says
whether they are scheduled (`pack_checks_scheduled`): with no schedule
installed they are listed as not scheduled, and run only when someone runs
`ah browser real-sites` by hand. See
[Health checks (SP3)](#health-checks-sp3).

### SITE-REQ6: Agents reuse before they write `[status:approved]`

When an agent needs to work with a site, it first takes the cheapest source
that works (an API, an emailed document or link) and, if a browser is needed,
an installed pack, then a marketplace pack, before writing its own tool. A tool
it writes is shaped as a site pack from the start, so promoting it later needs
no rewrite.

### The `[[site_packs]]` piece (SP1)

Fixed by milestone SP1 (`milestones/2026-11-17-Site-Packs.milestones.org`);
implemented in `crates/ah-extensions/src/site_pack.rs` (format, validation,
hash, lookup), `crates/ah-rest-server/src/handlers/site_pack_approvals.rs`
(the person's approval) and `crates/ah-cli/src/browser_site_pack.rs` (the
gate `ah browser run-script --pack` runs).

```toml
# extension.toml
[[site_packs]]
name = "example-shop"            # lowercase letters, digits, '-'; unique in the Extension
title = "Example Shop"           # optional display name
class = "dealer-shop"            # a lowercase slug: dealer-shop, classifieds, hosting-console, bank-portal, ...
domains = ["shop.example"]       # hosts the scripts may reach; each covers its subdomains
login = "interactive"            # none | interactive | api-key
terms_posture = "allows-reading" # allows-agents | allows-reading | forbids-agents
terms_url = "https://shop.example/terms"   # optional
# default_mode = "read-only"     # optional; absent = the mode terms_posture sets
fixtures = ["fixtures/shop"]     # files or directories in the Extension; at least one
health_check = { script = "search", url = "https://shop.example/" }

[[site_packs.scripts]]
name = "search"                  # run as `ah browser run-script --pack example-shop search`
path = "scripts/search.js"
description = "Search the catalog and capture the result listings."
```

**Validation on install.** `name`, `class`, `domains`, `login`,
`terms_posture`, `fixtures`, `health_check` and `scripts` are required; a
missing one fails the manifest parse with serde's "missing field" error naming it, and every
other fault names the pack and the field (`site pack 'shop': domains must
name at least one host`). Every install path runs it (`ah extensions
add|install --from`, a Marketplace fetch, publishing, a built-in's
discovery), and a refused pack leaves nothing in the store. `domains` are
normalized like a profile's `siteModes` rule (no URL, port or wildcard; 1-64
distinct hosts). `default_mode` may be stricter than the mode the terms
posture sets (`allows-agents` → `agent`, `allows-reading` → `read-only`,
`forbids-agents` → `operator-only`), never looser. `health_check.script`
names one of the pack's scripts and `health_check.url` is an http(s) URL on a
declared domain. Scripts and fixtures stay inside the Extension and are
**payload**: captured with the manifest, so the Extension's content address
(the complete-payload v2 framing) and its Marketplace signature cover them. A
site pack is code-bearing, so its Extension is privileged.

**The pack's version.** A person approves a **pack version**: its content
hash, blake3 over the Extension's name and version, the pack's descriptor
(canonical JSON, scripts list included) and the bytes of each script.
Fixtures are test data the browser never runs, so they are left out. Any
changed script or descriptor field, or a new Extension version, is a new hash.

**Signed or approved.** `ah browser run-script --pack <pack> <script>` (or
`--pack <extension>/<pack>`) finds the pack among the installed Extensions and, beneath them,
the bundled ones (an unqualified name two Extensions declare is refused,
naming both), and loads the bytes it will run through the payload capture.
It runs the pack when the pack is **signed**:

- bundled: a built-in Extension of the ah-lib chain trusted configuration
  selects; or
- installed from the Marketplace: its signature verified at install
  (provenance `known-publisher`), and the bytes on disk still those that
  verified (the recorded version identity equals the loaded one).

Every other pack (a local `--from` install, which is how an organization's or
a workspace's own pack enters the store, a hand-placed one, a Marketplace
install whose bytes changed) runs only after a person approved its exact
version. The approval is an approval request of
[Interactive-Login-Requests APR-REQ2](Interactive-Login-Requests.md), kept in
the daemon's database: step kind `site_pack`, category `org.change`
(below), `details` naming the pack, its hash, the Extension's version
identity, the domains, scripts, default mode, terms posture and login
method, and the Extension's directory as evidence. A person holding
`org.change` decides it through
`POST /api/v1/approval-requests/{id}/decision` or the inbox card; no agent
can, and no session capability covers a `site_pack` step. Only the gate
raises one: `POST /api/v1/approval-requests` refuses a `site_pack` step
(`400`), so no caller words a card for a hash it chose. The gate raises a
request when no request for that hash exists (or earlier ones expired, after 7
days, or were withdrawn) and refuses the run with `SITE_PACK_UNAPPROVED`,
naming the request; a pending request is reused, never duplicated; a rejected
version stays refused without a new request (a changed pack is a new version
and asks again). No session is parked on the request: the run has already
been refused, and the agent runs the pack again once a person approved it.

**Why `org.change`.** Approving a pack version admits code into what runs
under the organization's logins. Of the
[Organizational-Context](Organizational-Context.md) categories, that is the
authority over the organization's own set, where its packs live (`.ah/org/`,
SITE-REQ1), and the organization's own pack would need the same grant to be
changed there. It is deliberately not `publication.approve`: SITE-REQ2
reserves that grant for publishing a pack outward (milestone SP2), and one
grant for both would let whoever may publish a pack also let its code run,
and the reverse. No new category is added; the vocabulary of
Organizational-Context stays closed. The approval-request handler accepts
`org.change` for a `site_pack` step only, and a `site_pack` step with any
other category is refused at decision time.

**Credentialed profiles.** Every Agent Browser Profile counts as credentialed:
profiles exist to keep a site's login, and Agent Harbor cannot tell from
outside which cookies one holds. So the gate applies to every pack run.

**Where the gate runs.** Outside every agent sandbox: in a person's
`ah browser` at the terminal, or, for an agent session, in the daemon's
browser host (`ah browser internal-run`), which loads the pack from the
daemon's store and checks the daemon's database; the session only names the
pack and the script (`BrowserRunRequest.site_pack`). A daemon that predates
the field refuses it rather than running the pack unconfined.

**Domains.** The run carries the pack's scope to the Electron automation host,
which confines it to the declared domains in the same choke point that
enforces the profile's site modes
([Browser-Command.md § Site packs](Browser-Automation/Browser-Command.md#site-packs)).
The confinement has no side channel a page opens on its own: the pack's pages
send no WebRTC UDP, their HTTPS goes through the host's proxy for the run,
which opens no tunnel a web request of the run did not ask for and none to a
host outside the declared domains (so a peer connection's TURN over TCP
reaches no host outside them), the run has the profile's browser session to
itself (the host refuses it with `PROFILE_BUSY` while another instance is
open on the session, and opens no instance on the session until it ends, so
no request the pack does not decide issues a tunnel ticket), DNS prefetch is
off, and a preconnect hint opens no socket
([Browser-Command.md § Site modes](Browser-Automation/Browser-Command.md#site-modes),
"Side channels").

**Default mode.** Inside the pack's domains the operator's explicit site-mode
rules hold; a declared domain the profile names no rule for gets the stricter
of the profile's default and the pack's default mode (SITE-REQ4). Enabling
a pack's Extension also writes that default mode into every profile's
`siteModes` ([Bundled packs (SP4)](#bundled-packs-sp4)), so it binds every
agent-driven use of the profile, not only the pack's own runs.

**Audit.** Every gate decision (`run_allowed` with its basis: bundled,
marketplace publisher, or the approving person; `run_refused` with its code)
and every refused host (`domain_refused`) is appended to
`<Extensions store>/site-pack-audit.jsonl` (`$AH_HOME/extensions/` when
`AH_HOME` is set) and logged under the `ah_audit` tracing target.

**Not in SP1.** Enablement of bundled packs (disabled until a person enables
one) is SP4 ([Bundled packs (SP4)](#bundled-packs-sp4)); promotion and
publication are SP2; scheduled health checks are SP3
([Health checks (SP3)](#health-checks-sp3)).

### Promotion and publication (SP2)

Fixed by milestone SP2; implemented in
`crates/ah-extensions/src/site_pack_promotion.rs` (the captured Extension,
the organization's set and its history, the publisher interface),
`crates/ah-rest-server/src/handlers/site_pack_approvals.rs` (the two gates,
`promote_site_packs` and `publish_site_packs`) and
`crates/ah-cli/src/extensions/site_pack.rs` (`ah extensions site-pack`). A pack an
agent wrote in a workspace's `tools/`, shaped as an Extension with a
`[[site_packs]]` entry (SITE-REQ1, SITE-REQ6), leaves the workspace in two
ways, each behind a person's approval of its exact version.

**The bytes approved are the bytes written.** Both gates capture the
Extension once through the payload capture and hash each pack from that
capture (the SP1 pack hash). A promotion's or publication's approval is bound
to the pack (`<extension>/<pack>`), its pack hash **and** the Extension's
version identity (`name@version+blake3:<content address>`), whose content
address covers every captured byte, so code the Extension carries beside the
pack (a skill, an MCP server) is covered too. The writer re-captures the
source and refuses it when its content address differs from the captured one
(`Registry::publish`), so a file changed after the approval check is never
written. An Extension with several packs needs each pack's approval; one
request per pack.

**Promotion to the organization's set.** The organization's set is the
signed, versioned registry at `<workspace>/.ah/org/extensions` that
`ah extensions install --marketplace .ah/org/extensions` already reads:

```text
.ah/org/extensions/
├── publishers.toml                       # trust anchor (Registry)
└── <extension>/
    ├── <version>/                        # one immutable artifact per version
    │   ├── extension.toml, scripts/…, fixtures/…
    │   ├── publisher.toml                # scheme, publisher, version identity
    │   └── extra.sig                     # signature, the commit marker
    └── site-pack-history.jsonl           # one line per promoted pack version
```

Each line of `site-pack-history.jsonl` is a promoted pack version:

```json
{
  "extension": "shop-tools",
  "version": "1.0.0",
  "extensionIdentity": "shop-tools@1.0.0+blake3:…",
  "pack": "shop",
  "packHash": "…",
  "approvalRequest": "…",
  "approvedBy": "person-1",
  "promotedBy": "session:…",
  "promotedAt": "2026-11-19T10:00:00Z"
}
```

A version in the set never changes: a later promotion adds a version
directory and a history line and leaves the earlier ones as they were (the
history is appended under a lock and never rewritten; `.ah/org/` is versioned
in git besides). The same Extension version with other bytes is refused
(`SITE_PACK_VERSION_CONFLICT`) before any request is raised, so a changed pack
needs a new Extension version, which is a new pack hash in any case. Promoting
bytes the set already holds writes nothing but a missing history line.
Promotions of one Extension are serialized by an exclusive lock on its
history file held from the presence check to the history line, so two
promotions of the same version racing each other write it once: the second
finds the first one's artifact and adds no second record.

`ah extensions site-pack promote <DIR>` (or `POST /api/v1/extensions/publish`
with `orgInternal`, which routes a site-pack Extension here) writes the set
only when a person holding `org.change` approved each pack's exact version for
that set: an approval request of step kind `site_pack_promotion`, category
`org.change`, its `details` carrying the SP1 labels plus `orgSet` (the set's
absolute path). Without one the gate raises it, writes nothing and refuses
with `SITE_PACK_UNAPPROVED` naming the request; a pending request is reused, a
rejected version stays refused, an expired or withdrawn one is raised again,
exactly as the SP1 run gate does. Running the command again after the
approval promotes.

Over REST, the approval path is open to any caller only for an Extension
that carries nothing but its site packs: its manifest declares nothing
besides its name, title, version, description, readme and site packs, and
its files are its readme and what its packs declare. An Extension that also
carries skills, hooks, tools, MCP servers or any other part is published
only by an organization owner or operator, and then through the same
approvals: a request shows the packs, not the rest of the Extension.

**Why a promotion needs its own approval, not the run approval.** The SP1 run
approval (`site_pack`) says "let this version run in a credentialed profile",
decided where the pack runs. A promotion puts the version in the set every
workspace of the organization installs from, and an Extension installed from
a signed registry counts as signed (SITE-REQ3), so it then runs everywhere
without a per-workspace approval. An approval covers the step the person was
shown (APR-REQ1), so the promotion is its own card. Both use `org.change`,
the authority over the organization's own set (see "Why `org.change`"), so the
person who may admit a pack's code to run is the one who may admit it to the
set; no new category is added.

**Publication to the Marketplace.** `ah extensions site-pack publish <DIR>
--marketplace <REGISTRY>` (or `POST /api/v1/extensions/publish` with
`marketplace`) sends an Extension outward only when both hold:

1. each pack's exact version was **reviewed**: the set holds these bytes and
   a person holding `org.change` approved their promotion. Otherwise it is
   refused with `SITE_PACK_UNREVIEWED` and no request is raised: promote it
   first. A Marketplace install counts as signed, and an organization that
   installs from the registry it publishes to would run the pack without
   anyone holding `org.change` having seen it, so the review stays with the
   grant that admits code (the separation "Why `org.change`" keeps); and
2. a person holding `publication.approve` approved each pack's exact version
   for this **target**: step kind `site_pack_publication`, category
   `publication.approve`, its `details` carrying the SP1 labels plus `target`
   (`SitePackPublisher::target`; a registry directory is named by its
   absolute, symlink-resolved path, as the set is, so a relative spelling
   never stands for another directory). A version approved for one target is not
   approved for another. Without the approval the gate raises the request,
   sends nothing and refuses with `SITE_PACK_UNAPPROVED`.

Only a person decides either kind, through
`POST /api/v1/approval-requests/{id}/decision` or the inbox card, and only
with that kind's grant: `org.change` alone does not publish and
`publication.approve` alone does not promote; an agent's credential (an SDK
token or a JWT with the `agent` role) is refused; no session capability covers
either kind; and `POST /api/v1/approval-requests` refuses both, so no caller
words a card for a hash it chose.

**Why publishing requires the promotion.** SITE-REQ2 asks for a person's
review before a pack leaves the workspace in either direction, and for
`publication.approve` on the outward one. The review is the `org.change`
decision on the promotion, so a publication needs both grants' decisions, by
the same person or by two; `publication.approve` alone stays a decision about
where the code goes, not whether its code is fit to run (the separation "Why
`org.change`" keeps). The review is looked up in the approval requests of the
server that gates the publication: a version promoted on another machine and
synced through git is promoted again here (the set already holds it, so the
approval only adds the local decision; no second history line is written).

**What the gates do not cover.** The gates are the paths Agent Harbor
offers. `.ah/org/` is a directory in the organization's repository, so a
commit that writes `.ah/org/extensions` by hand, or an org sync pulling one, is an
`org.change` edit governed by the review of that commit
([Organizational-Context → Gated org changes](Organizational-Context.md)),
not by these approval requests; such a version has no line in
`site-pack-history.jsonl` naming an approval, which is how a reviewer tells
the two apart.

**The generic publish refuses site packs.** `ah extensions publish` and its
REST form refuse an Extension that declares site packs on both targets: their
org-internal path is ungated and their outward check trusts the requester's
own `--as`. The REST form routes such an Extension to the gates above instead.

**The publisher interface.** The outward target is the `SitePackPublisher`
trait (`target()`, a stable label the approval names; `publish(captured)`,
handed the captured Extension whose version identity the approvals cover).
`RegistryPublisher` writes a signed filesystem registry (a Marketplace mirror
directory, the same layout and signature as `ah extensions publish
--marketplace`); the tests plug in a local recording fake and show that
nothing is sent before the approval and that the bytes sent hash to the
approved pack hash. No implementation contacts a network. Uploading to the
hosted Extensions Marketplace on the AH website is a second implementation of
the same trait, not built yet: it needs the website's upload endpoint, an
authenticated publisher account whose key the Marketplace's trust anchor
holds, the artifact signed under `AH/extension/publish/v2` for that account,
the complete captured payload (manifest, payload files and
`payload-metadata.toml`) as the request body, and the Marketplace's own
install-time verification of that signature; its `target()` names the
Marketplace and the account, so an approval for a mirror does not cover it.

**Audit.** Each promotion and publication, refused or done, is a line of the
site-pack audit log (`promotion_refused`, `promoted`, `publication_refused`,
`published`, with the pack hash, the requester, the approval request and the
approver).

### Health checks (SP3)

Fixed by milestone SP3; implemented in `crates/ah-cli/src/browser_site_pack_health.rs`
(owners, the health ledger, the issue and repair-task sinks) and
`crates/ah-cli/src/browser_real_sites.rs` (the run), with the enumeration of
installed packs in `crates/ah-extensions/src/site_pack.rs`
(`installed_site_packs`). The real-site suite
([Browser-Command.md § Site packs' health checks](Browser-Automation/Browser-Command.md#site-packs-health-checks))
runs them.

**Which packs, on which schedule.** Every run of `ah browser real-sites`
checks every site pack of the installed Extensions, besides the sites of the
operator's suite file. The schedule is the suite's own
(`ah browser real-sites schedule install`, the per-user supervisor job of
[BRW-REQ1](Browser-Automation/Browser-Command.md#on-a-schedule)): the job
re-reads the installed packs each time, so installing a pack schedules its
check and removing one takes it out of the schedule, without the schedule being touched;
`schedule status` lists the checks the next run covers (`pack_checks`) and
whether they are scheduled (`pack_checks_scheduled`, false while no
schedule is installed: the checks are then listed as not scheduled). A
bundled pack is checked once a person enabled it
([Bundled packs (SP4)](#bundled-packs-sp4)). A pack whose default
mode is `operator-only` is not run (agents may not use the site) and is listed
as skipped.

**The check.** The pack's `health_check` names one of its scripts and the page
it starts on. One attempt is three `ah browser run-script` runs on one fresh
instance of the check's own profile, `real-sites-pack-<extension>-<pack>`,
whose site modes are `read-only` everywhere, the pack's domains included (a
health check is a read-only flow):

1. the suite's own flow loads `health_check.url` (a GET) and judges it as it
   judges a site's start page: a challenge or a block ends the attempt before
   the pack's code runs;
2. the pack's script runs on that page, through the SP1 gate and domain
   confinement exactly as `ah browser run-script --pack` runs it;
3. if the script failed, the suite's flow judges the page it left, loading
   nothing: a challenge or a block there is the site's doing.

**The health-check script's contract.** It starts on `health_check.url`, only
reads, and either returns (healthy) or throws. It may instead return
`{ "healthy": false, "reason": "<token>" }` when it finds the site changed
under it. Whatever else it returns stays out of the report.

**Outcomes**, per pack, in the suite's report (`packs/<id>.json`):

| Outcome     | When                                                                                                                                                                                                                                                                              |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pass`      | the page loaded and the script returned healthy                                                                                                                                                                                                                                   |
| `challenge` | a captcha or bot-check interstitial on the check's page or on the page the failed script left; never retried                                                                                                                                                                      |
| `block`     | HTTP `403`/`429`, an access-denied page or a refused connection, there; retried at most the suite's `retries` times in the run                                                                                                                                                    |
| `broken`    | the site answered with ordinary pages and the script failed on them (`script_failed`, `selector_not_found`, `navigation_failed`, `timeout`, `outside_pack_domains`, `site_mode_refused`, a reason it returned), or the check's page is gone (`http_404`, `http_410`); not retried |
| `error`     | not judged: the version is not approved (`unapproved`, the gate's approval request named), a bundled pack was disabled since it was listed (`disabled`), the pack does not load (`pack_invalid`), or the run itself failed (no envelope, the host busy)                           |

SITE-REQ5's "blocked" is the suite's `block`. Only `broken` counts against
the pack. A site that starts blocking is reported and retried no harder: at
most `retries` (0-3, `[defaults]` of the suite file, default 1) further
attempts in a run, none for a challenge or a broken pack, and the next run
comes at the schedule's interval, not sooner.

**Owners.** A broken version raises one action for its owner:

- a **bundled** pack: an issue for Agent Harbor (publisher `agent-harbor`);
- a **Marketplace** (or organization-registry) pack whose signature verified
  at install: an issue for that publisher;
- a pack installed from a local directory (`ah extensions add|install
--from`, the path an agent-written pack takes): a **repair task** for the
  workspace that wrote it. The install records the directory it was added
  from (`source_dir` in the Extension's `.provenance.toml`); the workspace is
  the git work tree holding it (else the directory itself);
- anything else (a hand-placed Extension, an install that predates the
  recorded directory, a Marketplace install whose bytes changed): no owner is
  known, the report says `owner: unknown`, and nothing is raised.

**Publisher issues.** `PublisherIssueSink`; this build's implementation is a
local outbox, `<Extensions store>/site-pack-issues/<publisher>/<extension>-<pack>-<hash prefix>.json`
(the pack, its hash and version identity, the reason token, the health-check
script and URL, first and last seen, the number of broken runs, and
`resolvedAt` once a run finds the version passing again). Nothing is sent
over a network. Delivering an issue to a publisher through the hosted
Marketplace is a second implementation of the same interface, not built yet:
it needs the Marketplace's issue endpoint for a listing and an authenticated
Agent Harbor installation to file from, and it would send exactly this
record, which holds no page content.

**Repair tasks.** `RepairTaskSink`; this build's implementation writes a
**task draft** to the daemon's database (the `drafts` table of
`GET /api/v1/drafts` and the dashboard) for the workspace's repository
(`file://` URL, runtime `local`, delivery `branch`, no agent chosen), its
prompt naming the pack, the broken version, the reason, the source directory,
the report, and how the fix is approved. A person launches it like any draft;
nothing runs on its own. Its id is derived from the workspace and the pack, so
a workspace has at most one open repair task per pack.

**The fix goes through the same review.** A repaired pack is a new pack
version (its hash changes with any script or descriptor), and an unsigned
version runs only after a person approved it (the SP1 gate, step kind
`site_pack`, category `org.change`). The next health check finds the new
version unapproved: it loads nothing, the gate raises (or names) the approval
request, and the pack is reported `error` / `unapproved` until a person
approves; only then does the fix run, in the health check or anywhere else.

**Deduplication.** The health ledger,
`<Extensions store>/site-pack-health.json`, records per pack the last outcome,
reason, version and time, and, while it stays broken, the broken version, the
number of runs that found it broken and what it raised; it is updated under
an exclusive lock (`site-pack-health.lock`). A broken version raises its
issue or repair task once: a later run that finds the same version broken
updates the issue's `lastSeen` and `runs`, and raises no second repair task,
even after the first one's draft was launched. Another broken version (the
repair produced one, or the publisher shipped one) raises anew, but an open
repair draft for the pack is reused rather than doubled. A challenge, a block
or an error leaves the broken state as it was; a pass clears it and marks a
publisher's issue resolved. Version history stays where SP2 keeps it
(`site-pack-history.jsonl` of the organization's set, the Marketplace's
immutable versions); the ledger keeps only the latest state.

**Audit.** Each check is a `health_checked` line of the site-pack audit log
(outcome, reason, and what it raised), beside the gate's own `run_refused`
for an unapproved version; the gate's `run_allowed` is written once per check,
by the pack's run.

### Bundled packs (SP4)

Fixed by milestone SP4. Packs for sites used worldwide ship as built-in
Extensions in `ah-lib/extensions/` (SITE-REQ2), one Extension per site, each
declaring one `[[site_packs]]` entry with its fixtures and health check. They
are add-ons like any other: nothing in the product's code names them.

**Disabled until a person enables them.** A bundled site-pack Extension
declares no `default_enabled`, so a fresh install has it available and none
enabled. `ah extensions list` shows it with the packs it declares
(`sitePacks` in `--json`, `site packs:` in the text) and `enabled: false`. A
person enables one as any Extension, by writing `extensions.<name>.enabled`
(`ah extensions enable <name>`); the gate and the suite read the same
effective set `ah extensions list` reports (`configured_effective_names`),
from the configuration of the process that decides: the workspace's at a
terminal, the host's own in the daemon's browser host.

**The gate.** Signed is not the same as wanted: `ah browser run-script --pack`
refuses a bundled pack whose Extension is not enabled with
`SITE_PACK_DISABLED`, naming the command that enables it, before anything is
launched (audited as `run_refused`). A configuration that cannot be read
enables no bundled pack. An installed Extension of the same name shadows the
built-in, and its packs follow the rules of its own source.

**Health checks.** The real-site suite checks the packs of every enabled
bundled Extension besides the installed ones
(`ah_extensions::site_pack::checked_site_packs`), as publisher
`agent-harbor`; a disabled one is neither checked nor listed in
`schedule status`. A pack disabled between the listing and its check is
reported `error` / `disabled`. An `operator-only` pack is skipped, as SP3
skips every such pack.

**Enabling writes the pack's default mode into the profiles** (SITE-REQ4).
`ah extensions enable <name>` of an Extension that declares site packs adds,
to every Agent Browser Profile, one `siteModes.sites[]` entry per declared
domain that no entry of the profile covers: the stricter of the profile's
default mode and the pack's default mode, with
`source = "site-pack:<extension>/<pack>"` as the stated reason
([Agent-Browser-Profiles § Site modes](Agent-Browsers/Agent-Browser-Profiles.md#site-modes)).
An existing entry (the operator's, or another pack's) is never touched, so the
operator's explicit modes hold and a pack never loosens a profile. A profile
created afterwards (`ah browser-profiles create`, `ah browser`'s own creation,
an import) gets the rules of every enabled pack; one that cannot be given them
is not created. `ah extensions disable <name>` (or a `--clear` that leaves the
Extension not effective) removes exactly the entries carrying its packs'
sources. Each profile's change is reported (`sitePackRules` in `--json`); a
profile that cannot be changed (a malformed `siteModes` block) is named and
the command exits non-zero after changing the others. A configuration edited
by hand writes nothing: the commands are the way a pack is enabled.

**The bundled packs** (`ah-lib/extensions/`):

| Extension                | Pack             | Domains                           | Terms posture    | Default mode    |
| ------------------------ | ---------------- | --------------------------------- | ---------------- | --------------- |
| `ebay`                   | `ebay`           | `ebay.com` and 13 country domains | `forbids-agents` | `operator-only` |
| `hetzner-server-auction` | `server-auction` | `www.hetzner.com`                 | `allows-reading` | `read-only`     |

Each cites the clause of the site's terms its posture rests on, and the date
it was read, in its descriptor and README. eBay's User Agreement (section 3,
"Using eBay") forbids automated access by agents, so its pack ships
`operator-only`: agents read eBay's alert mail (the README names how to
recognize it) and its one script, `read-item`, runs only on a profile whose
operator lowered eBay's mode. Hetzner's terms are silent on automated reading
of its public site, so its pack declares no more than reading; its script
`list-lots` reads the public server auction's lots with one GET and never
orders (renting goes through the approval and prepared-order flows).

**Fixtures and the test-only redirect.** A bundled pack's fixtures are laid
out by host and path (`fixtures/<host>/<path>`; a directory serves its
`index.html`, a path without a file `<path>.html`). Its tests serve them on a
loopback host and point the check at it with
`AH_TEST_SITE_PACK_REDIRECT=<extension>/<pack>=<origin>`: the check's page
keeps its path and moves to that origin, and the run's confinement becomes the
fixture host instead of the declared domains. The shipped pack is never
edited. The variable is test-only configuration: it is honored only under the
test harness (`NEXTEST` or `AH_TEST_HARNESS` set), its origin must be an
`http(s)` URL on a loopback host, and anywhere else `ah browser real-sites`
refuses to run at all and the gate refuses the pack (`SITE_PACK_INVALID`).

## Extensions Marketplace

The AH website gains an **Extensions Marketplace** to publish, browse, and
install Extensions. Design borrows the deferred adapter-marketplace framing
(distribution, signing, capability auditing, dispute resolution) and:

- **OSS vs Commercial.** The marketplace **framework** — browse/search,
  Extension detail, install + enable/disable of free & OSS Extensions, the
  schema-driven options editor, the per-scope default editors, the launch
  toggle, the disabled card, and self-hosted-admin catalog management — is
  **OSS-available** in the WebUI (single-tenant tenant-zero). Only the
  **paid-Extension purchase/entitlement flow** and the **multi-tenant admin**
  (managing enablement/options/defaults and offered catalogs for orgs
  other than the local one) are **commercial-gated**. The definitive WebUI
  surface, endpoint, and gating spec is
  [Extensions-Marketplace-WebUI.md](Extensions-Marketplace-WebUI.md).

- **Publishing an Extension outward is gated by `publication.approve`**
  ([Organizational-Context](Organizational-Context.md)); org-internal
  Extensions live in the versioned `.ah/org/` set. An Extension carrying site
  packs reaches either only through a person's approval of each pack's exact
  version ([Promotion and publication](#promotion-and-publication-sp2)).
- **Trust:** signed, versioned, content-addressed; the manifest's
  declared capabilities (which MCP servers, which credential scopes,
  which network egress) are the **audit surface**; third-party Extensions run
  under the sandbox posture of
  [Inbound-Agent-Policies](Inbound-Agent-Policies.md).
- **Paid Extensions** (if any) entitle through the platform versioned price
  catalog (`platform/specs/Platform-Commercial.md`). A paid Extension declares
  `[pricing] sku`; the CLIENT-SIDE entitlement gate (EX9) consults an
  injectable `EntitlementSource` at launch and refuses an unentitled SKU
  fail-closed. The platform SKU catalog + per-SKU entitlement endpoint is the
  server side, tracked as PM1 (cross-repo `platform/`).

### Immutable verified payload boundary

An artifact consists only of `extension.toml`, every declared skill and readme,
the complete trees of declared UI plugins (including code, assets, and empty
directories), Active Proxy nested manifests plus every referenced executable,
resource and compatibility fixture, and every site pack's scripts and fixtures
(a fixture directory's complete tree). Unrelated root files are not published. The loader, publisher,
verifier, and staging path share one bounded, immutable byte snapshot; none of
these operations executes a plugin or install hook. Inspection of a UI manifest
checks JSON and its nonempty string `id`; runtime compatibility remains a
separate check, and service-only plugins need not declare a `main` entry.

Capture opens each descendant relative to a held directory handle without
following links, then checks the opened object's metadata. Symlinks, Windows
reparse points, hard-linked files, special files, overlapping declarations,
case aliases, reserved metadata paths, and non-portable path spellings are
rejected. Names and versions are safe single components before registry path
construction. Current limits are 1 MiB of manifest, 32 MiB per payload file,
128 MiB of payload, 4096 distinct path entries, and 32 path components. These
filesystem rules do not change the logical capability-scope grammar.
Manifest declarations are count-bounded before overlap checks or payload reads;
overlap detection checks bounded ancestor prefixes and an ordered descendant
range rather than comparing every declaration with every previous declaration.

Skill-only bundles retain the original v1 content-address framing. Bundles with
a readme, UI tree, Active Proxy part or site pack use the complete-payload v2 domain and sign all captured
bytes, UI directories, and portable executable-file markers. A strict, bounded,
generated `payload-metadata.toml` sidecar carries the canonical executable set
across Windows and Unix; unknown, duplicate, out-of-payload, and non-file markers
are rejected. Unix capture checks supplied markers against held file modes;
mode drift fails instead of silently accepting stale metadata. Staging restores
only safe `0644`/`0755` modes, never setuid, setgid, or other publisher mode bits.
Windows retains signed intent without treating NTFS mode emulation as evidence.
Generated metadata must itself fit the 1 MiB verifier limit before capture
returns: compact input or inferred Unix modes can expand during serialization.
An artifact must never be published with metadata that its own verifier refuses
to read back solely because of that expansion.
Legacy skill-only bundles remain non-executable data with unchanged v1 hashes.
There is **no fallback** accepting old signatures that
covered only `ah-plugin.json` while leaving plugin code unsigned. Such publishers
must issue a new complete, signed version.

`Registry::verify` returns a private-field, non-deserializable `VerifiedArtifact`
with immutable manifest/identity access and the exact publisher account and key
from the designation that actually verified its signature. Materialization uses
only captured bytes, even if the source or registry subsequently changes. This
proves verification at that instant, not current revocation status, capability
consent, or activation authority. Advisory installed provenance sidecars are not
fresh cryptographic evidence; EX18 installation/activation must revalidate its
current hard checks and persist authenticated grants separately.

New publications use the account-authenticated signature domain
`AH/extension/publish/v2`. The signed message is that ASCII domain followed by the
four fields `(publisher_account, name, version, content_hash)`, in that order.
Each field is its UTF-8 byte length as an unsigned 64-bit big-endian integer,
followed by the exact UTF-8 bytes. The signing scheme is independent of the
payload hash's v1/v2 framing: even a skill-only bundle with a legacy content
address receives a new account-authenticated signature when published today.

`publisher.toml` declares `signature_scheme = "AH/extension/publish/v2"`. Verification
uses exactly that scheme, never tries several domains, and rejects unknown
schemes, unknown fields, duplicate fields, and malformed selectors. Removing a
v2 selector or changing it to v1 cannot make the v2 signature verify. V2's
advisory `name`, `version`, and `content_hash` must agree with the recomputed
captured identity; they never replace it as the byte authority. The account
selects its public key from the trusted registry and is itself in the signed
message. Relabeling account A as account B fails even when both accounts
legitimately share one key. Duplicate publisher IDs in the trust anchor still
fail closed, including duplicates with identical keys; distinct IDs may share
a key, as existing CLI and REST callers support.

The legacy public signing/verification APIs retain the
`AH/extension/publish/v1` domain and the length-framed three-field tuple
`(name, version, content_hash)`. A missing scheme selector means this historical
format only; an explicit `AH/extension/publish/v1` selector also selects it. Genuine
legacy signatures still verify and stage the captured bytes, and their sidecar
identity fields retain the old advisory-only lookup behavior. They authenticate
the key and tuple, **not the account label**. `VerifiedArtifact::publisher_id()`
therefore remains a registry-selected label. The separate
`authenticated_publisher_id()` accessor returns an account only for verified v2
evidence, and returns `None` for v1 even when its key is also used by v2
publishers. Legacy evidence cannot be promoted to account-bound capability
consent. Historical UI artifacts with incomplete payload coverage remain
rejected regardless of the signature scheme.

Both Extension schemes use strict Ed25519 verification, deliberately rejecting
weak-key and non-canonical forgeries rather than preserving permissive legacy
acceptance. Valid legacy signature bytes remain compatible. This follows
[the pinned verifier's strict-verification contract](https://docs.rs/ed25519-dalek/2.2.0/ed25519_dalek/struct.VerifyingKey.html#method.verify_strict);
unrelated vault credential-provenance signing and verification are unchanged.
Account authentication alone does not authenticate a REST approver, persist a
grant, validate current activation, or make installation transactional; those
remain separate EX18 integration requirements.

Registry and installed-store revocation readers share the bounded no-follow
file boundary. The caller supplies the trusted parent directory; the final
component must be a regular, non-hard-linked file of at most 1 MiB. Only a
missing file or root means an empty list. Directories, reparse points, symlinks,
special files, malformed content, unknown list or entry fields, and other read
errors fail closed. These read semantics do not imply atomic revocation writes
or installation transactions, which remain separate integration requirements.

Publishing rejects stale loaded bytes and mutations of the caller's public typed
manifest before registry effects. An atomic directory reservation refuses every
existing version, including identical republishing. Captured files are written
with no-clobber opens; the complete detached signature is the final publication
marker. Discovery ignores absent or short markers, and installation still
verifies the complete content and signature. A failed write can leave an
unavailable reserved generation that requires administrator recovery; it never
overwrites a previously published version. Publisher registration holds a short
per-registry file lock while rereading and validating the trust anchor, then
replaces it atomically. Concurrent generations cannot silently re-key one
account or lose other publisher entries; payload capture and plugin execution
are not serialized by this management-plane lock. This is not yet the atomic
installed-store plus configuration transaction required by EX18.

### Catalog management via the general config reload

The Marketplace catalog has two sources of truth: the **signed filesystem
registry** directory (`--marketplace <DIR>` / `AH_EXTENSIONS_MARKETPLACE`) and
an admin-managed server **offered set** (the subset an admin chooses to
surface). "Adding a Marketplace item" means either publishing a signed
Extension into the registry directory or adding it to the offered set;
"removing" is the inverse.

Refreshing the catalog is **one subsystem of the general, admin-gated
server-configuration reload** — it is not a marketplace-specific RPC. The
general reload is **`POST /api/v1/config/reload`** (CLI `ah config reload
[--subsystem marketplace]`), specified in
[API.md → Config Reload](REST-Service/API.md) and
[CLI.md → `ah config reload`](CLI.md). It re-reads server configuration
**without a server restart** and reports **per-subsystem effects**. The
**`marketplace` subsystem's contribution** re-scans the signed registry and
re-reads the offered set and returns the new catalog plus a **diff**
(`added` / `removed`). An admin therefore changes what the Marketplace
offers live: publish (or unpublish) in the registry directory, or edit the
offered set, then reload. A `removed` entry drives the removal → disabled
flow below (its transitions are reported in the same reload result).

## Removal → Disabled State & Remediation

Removing an offered Extension never silently breaks a session in progress. Disabled
state is **configuration** — an admin's removal is a configuration act that drives
the server's in-memory state and the end-user surface — so it lives in the
`extensions` fragment as the `extensions.<name>.disabled` / `extensions.<name>.disabled-reason`
/ `extensions.<name>.remediation` / `extensions.<name>.remediation-file` keys (see Enablement Resolution → Disabled State),
NOT in a bespoke table. When an admin removes an Extension that orgs or workspaces
have enabled, the org/team fragment gets **`extensions.<name>.disabled = true`
(pinned)** — the enabling `extensions.<name>.enabled` key is left untouched; the pinned
disabled marker shadows it:

- The admin may attach **remediation** at removal time as two keys: an inline
  message string in `extensions.<name>.remediation` (for example, "navigate to `<URL>`
  to install the replacement Extension"), and/or a file reference in
  `extensions.<name>.remediation-file` pointing at an `ah-db://$org|$team/<name>`
  virtual file, an `ah-lib://<path>` asset, or a repo-relative path for richer
  long-form markdown — set alongside `extensions.<name>.disabled-reason`. When
  `remediation-file` is set the consumer renders that file's markdown; otherwise it
  renders the inline `remediation` string; both may be set (the file the richer
  form, the string a fallback). This complements the author-side `superseded_by`
  hint on the manifest.
- **Fail-safe rendering.** A disabled `affects_sessions = true` Extension is
  **not injected** into any session — the resolver excludes it (Enablement
  Resolution step 3b), and the pin keeps any higher layer from re-enabling it. A
  disabled `[[ui_plugins]]` Extension renders a **disabled card** showing the
  remediation markdown (the `remediation-file` content, else the inline
  `remediation` string) instead of its live surface, so the user sees what to do
  rather than a broken panel.
- **State machine.** `enabled → disabled(reason, remediation) →
{re-enabled on re-add | cleared on explicit removal}`. Re-adding the Extension clears
  the `extensions.<name>.disabled` key (and its pin), so `extensions.<name>.enabled`
  resumes governing enablement; an explicit, deliberate removal clears both the
  disabled keys and the enabling key. The UI surfaces the disabled state as a
  badge / card so it is never invisible.
- **`affects_sessions`** stays manifest-derived, not a configuration key.

## CLI / GUI Surface

- `ah extensions list | info <name> | add <name> [--from <path>] |
remove <name> | install <name>[@version] | publish` — manage the
  declared/default set. `add` / `remove` write the `extensions.<name>.enabled` key
  in the `extensions` fragment at the chosen scope. `--from <path>` adds an Extension
  from a local file/directory (the primitive the Marketplace install reduces to).
  `remove <name> --purge` also deletes the Extension's files from the store. When it
  cannot, because the store does not use its entry of that name
  ([Reserved names](#reserved-names)), or that entry or the store cannot be read, it
  fails, changes nothing, and says what is left and where; so does a purge of a name with
  a version, or of what is not an Extension's name. An installed Extension of that name in a
  later root of the store is purged all the same when an earlier root has an entry that is not
  used. _Pending approval._
- `ah extensions options <name> --set key=value [--scope
org|team|workspace|repo]` — write the `extensions.<name>.options.<key>` keys into
  the `extensions` fragment at a scope.
- `ah <agent> --with <extension>[:key=value] --without <extension>` and
  `ah agent start --with … --without …` — per-task overrides (and per-task
  option values) at launch.
- The GUI/web surface exposes the same, plus Marketplace browse/install,
  the schema-driven options editor with its scope picker, and the disabled
  card + remediation surfacing.

## Testing Strategy

Per [Designing-Automated-Tests](../docs/contributors/Designing-Automated-Tests.md):
land tests at the lowest meaningful layer, add non-negotiable
higher-layer coverage, and stay deterministic by mocking **only the
LLM** — everything else (CLI, launch, materialization, credential
injection, the agent binary, its tools/MCP) runs for real.

- **Lowest layer** — unit tests for the manifest parser/validator, the
  effective-set resolver, the `load_extension(path)` add-from-file primitive,
  the per-extension-key merge + pin-governed resolution, and each per-agent
  translator's materialization output, in `crates/ah-cli` /
  `crates/ah-agents`.
- **Higher layer** — real agents driven through the **LLM API Proxy**
  (scripted LLM responses) in the
  `tests/e2e-tests/acp-client-runs-scenario/` harness, in an isolated
  `AH_HOME` temp dir against a test vault, **matrixed across agents**.
  The flagship asserts an Extension resolves, its per-agent artifacts
  materialize, its credential is injected into the session sandbox
  (never into the repo tree), and — the load-bearing proof — the agent
  **surfaces the Extension to the model**: the proxy-captured LLM request
  contains the (fixture) MCP server's tool definitions in `tools` and the
  skill's name/description in the `system` prompt, **keyed by the
  Agent-Capability-Model** (MCP-capable agents assert the tools,
  skill-capable agents assert the skill, unsupported cells assert honest
  absence). `--without` removes them from subsequent requests; teardown
  leaves a clean home.
  - **No new proxy introspection endpoint is required.** This reuses the
    existing **LLM-Request-Capture** surface: the captured `request.json`
    already carries `tools` + `system`, and tests already inspect tool
    definitions (`capability_registry_fixtures.rs`). Point
    `LLM_API_PROXY_AGENT_REQUESTS_DIR` at a temp dir for the run and
    assert on the captured request. Per-API-style shape differences
    (Anthropic vs OpenAI `tools`/`system` layout) reuse the proxy's
    existing normalization (`live_api_styles` / `live_translation`); the
    only test-side addition is a small helper that extracts "does this
    request advertise tool T / skill S" per agent.

Adding an Extension from a **local file/directory** is the first-class
primitive; the Marketplace install reduces to fetch → verify →
add-from-file, so both share the one integration-tested path.

## Executors

Agents run on **executors**, so an Extension must be live _there_, not only on
the client. Both halves reuse existing machinery: credentials ride the
**cross-executor vault sync** (the vault is already "available to every
agent session on every executor" —
[Platform-Login-and-Credential-Sync](Platform-Login-and-Credential-Sync.md)),
and the Extension's payload (skill/MCP/plugin definitions) is delivered to and
materialized **on the executor** as part of launch. Injection therefore
happens on the executor, for the session lifetime, and is never persisted
in the repo.

### Network egress for third-party Extensions

A third-party Extension that declares `http`/`sse` MCP servers needs those hosts
reachable, but nothing else — a third-party session must not get open network.
On Linux this is enforced with a **DNS-informed dynamic per-host egress
allowlist** running entirely inside the session's network namespace (the
`toFQDN` / Cilium / Alibaba-OpenSandbox `dns+nft` pattern):

- **A filtering DNS resolver in the netns.** The session already has a private
  netns with a slirp4netns uplink (`tap0`) and the slirp resolver at
  `10.0.2.3`. A small forwarding resolver binds a netns-local `127.0.0.1:53`
  and the guest's `/etc/resolv.conf` is pointed at it (and `nsswitch.conf`'s
  `hosts:` line is forced to `files dns`, with any host `nscd` socket hidden, so
  glibc actually reaches it). Per query it parses the QNAME and checks it against
  the Extension's declared MCP-host allowlist (exact + `*.suffix` wildcard /
  `matchPattern`). **Allowed** → forward upstream and, for every A/AAAA answer,
  add the IP to an nftables **dynamic set with `flags timeout`** (timeout =
  `max(DNS TTL, a configured min-TTL floor)`); then return the answer.
  **Denied** → return `NXDOMAIN` so the guest cannot resolve the name.
- **Deny-by-default nftables.** The `output` chain has `policy drop` and accepts
  only: loopback (guest↔resolver), the resolver's **firewall-marked** upstream
  DNS (so the guest cannot bypass the filter by querying `10.0.2.3` directly),
  and `ip daddr @allowed_egress` / `ip6 daddr @allowed_egress6` — the dynamic,
  timeout-flagged sets the resolver populates. Everything else is dropped.
- **CDN rotation is tracked automatically** because every re-resolution
  refreshes the set with the current IPs and a fresh timeout — the exact
  brittleness of resolving hostnames to IPs once at launch.

The base allowlist that seeds this resolver is NOT only the Extension-declared MCP
hosts: whenever the egress firewall is active it **always also includes the
agent's own LLM endpoint host** (the `--llm-api`/proxy URL when set, otherwise the
agent's provider endpoint — `api.anthropic.com`, `api.openai.com`, ...). Without
it the deny-by-default ruleset would block the agent's own model traffic and the
sandboxed agent could not function. This is minimal — only the LLM endpoint is
always-allowed; every other host still requires an Extension declaration or a runtime
domain grant — and is documented under EG3 in
[Egress-Broker](Sandboxing/Egress-Broker.md).

Everything runs in-netns (resolver + nftables + guest share the netns), so the
slirp4netns guest→host-loopback restriction (which blocked an out-of-netns SNI
broker) does not apply, and no TLS MITM is required. Setup is **fail-closed**:
if the resolver or the ruleset cannot be installed the session is aborted rather
than run with unrestricted network. Because the ruleset is installed by exec'ing
`ip`/`nft` from the sandbox grandchild — which runs **non-root inside the user
namespace** under the production `uid_map = "<uid> <uid> 1"` — the setup raises
`CAP_NET_ADMIN` into the **ambient** set of those forked helpers so the capability
survives `execve` (a non-root euid otherwise loses it on exec of a no-file-caps
binary, which fail-closed every real launch until EG4); the raise is scoped to the
`ip`/`nft` children only, and the guest still execs with all ambient caps cleared.
See [Egress-Broker](Sandboxing/Egress-Broker.md) (EG4) for details. A third-party set with **no** declared
`http`/`sse` host has nothing to allow, so the coarse posture keeps network
entirely off (deny-by-default, never open). First-party / no-Extensions sessions are
unchanged. **macOS** has no per-host egress primitive (SBPL `network-outbound` is
IP-literal, no SNI), so the macOS launch path keeps the coarse clamp for any
restricted posture rather than faking per-host enforcement.

A launch whose network can't be limited for a third-party Extension is refused,
naming the Extension and what the person can do instead: one without a sandbox,
in a devcontainer or a VM, on an enrolled executor, and one where only a role
adds the Extension. For now, so is a launch in which a third-party Extension
comes together with any Extension that declares an `http`/`sse` host. A
third-party Extension with a prompt program is refused everywhere before the
program runs, since Agent Harbor itself runs it, outside the session's sandbox.
A server starts a task that asks for a third-party Extension only when the
task's `sandbox` names the `local` profile and has `allow-network` false, the
task works in a Git worktree of its own (`working_copy_mode` `git_worktree`), its
agent runs on that server, and the Extension's manifest can be read, declares no
such host and has no prompt program. A task that names no profile runs in the one
that the server's configuration selects, which may be another one, so it is
refused. So is one in any other working copy mode or in none: the server writes
the Extension's files into the session's folder, and in the other modes that may
be the folder of other sessions. The mode alone isn't enough: before it writes a
file, the server looks at the folder that the agent starts in, and refuses unless
that is a linked Git worktree, and neither the task's folder nor the one that the
session's record named before. A session that is woken gets its files in the folder
its agent starts in. Refused, too, is one whose launch envelope runs the agent in
a devcontainer, in a VM or, with `--cloud`, at its vendor.

For this rule an Extension is third-party when any of these holds; the ones built
into Agent Harbor never are:

- a repository's own configuration names it, whoever else names it too;
- it is named by a path;
- its folder has no record of its install, or one that can't be read or that names
  no known publisher;
- its manifest or a file that the manifest declares isn't what the record names
  any more;
- it is in a prompt that a session took over from another, and neither the
  session's configuration nor a request of the sessions it comes from names it;
- an enrolled executor is to run it and the server doesn't have it.

A session started later in a task, or from a session of another one, works among
the files that the earlier sessions were given, so their Extensions count for it
too. That one of them was removed since, or isn't granted any more, doesn't
refuse the later session, unless the earlier one ran with its network off: only
such a session could have been given a third-party one.
_Proposed 2026-12-31, pending approval._

The enforcement is layered into tiers of increasing strength: **(1)** static-IP
allowlist (resolve declared hosts once at launch — the EX8 interim, superseded);
**(2)** DNS-informed dynamic allowlist (the mechanism above — EX8b, current);
**(3)** a transparent **SNI-inspecting proxy** in the netns (the full brokered-
egress tier — [Sandbox-Profiles](Sandbox-Profiles.md), follow-up). The honest
residual of tier 2 is that DNS-based filtering authorizes _IPs_ keyed on the
_name the guest asked for_; it does not verify the TLS **SNI** actually sent, so
domain-fronting, a shared-CDN edge IP reused by an unintended origin (the
shared-IP class), or a guest that does its own **DoH/DoT** resolution can still
reach an origin the allowlist did not intend. Tier 3 (SNI inspection in the
netns) closes that gap and is the ultimate hardening step.

For the hosts of a gated executor (a connector that ships route maps; see
[Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors)),
the resolver answers with the netns loopback address (and an empty answer for
`AAAA` and `HTTPS` records), and an in-netns relay, which reads only the TLS
server name, carries the connection to the session's broker. That path is the
SNI-aware tier-3 hop for those hosts alone, and it applies to a session that has
a gate listener (not a `third_party_no_store` session); for those hosts the
broker does terminate TLS, so "no TLS MITM is required" above holds for every
other host. The allowed-IP set gains no address for them. _(Agent-proposed within the operator's
ruling of 2026-12-01 (DI2), approved with the drop-in package.)_

## Cross-References

- [2026-09-25-Extensions.milestones.org](../milestones/2026-09-25-Extensions.milestones.org) — the implementation plan (EX0–EX17; the EX10–EX17 corrective series renders this unified model).
- [Extensions-Marketplace-WebUI.md](Extensions-Marketplace-WebUI.md) — the definitive WebUI Marketplace surface spec (screens, endpoints, schema-driven forms, and the OSS/commercial gating boundary).
- [Plugin-Framework.md](Plugin-Framework.md) — the UI plugins folded into `[[ui_plugins]]`; its per-`(org, plugin)` enablement is replaced by the `extensions.<name>.enabled` keys here.
- [Design-System/UI-Kit.md](Design-System/UI-Kit.md) — ☐ planned, approved 2026-12-17: the Extension Page Kit an Extension's web and TUI pages are built with, so they follow every Agent Harbor theme.
- [Credentials-Management.md](Credentials-Management.md), [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md) — the vault this reuses.
- [Configuration.md](Configuration.md) — the layered config engine, the `extensions` fragment, universal pins, and the file-reference schemes this rides.
- [Configuration-System-Reform.milestones.org](../milestones/Configuration-System-Reform.milestones.org) — the general mechanism (CFG1 layer model + pins, CFG3 `config_fragments`, CFG7 file references) Extensions enablement/options depend on.
- [Agent-Capability-Model.md](Agent-Capability-Model.md) — consumed for per-agent feasibility.
- [Organizational-Context.md](Organizational-Context.md) — `publication.approve` gate.
- [Inbound-Agent-Policies.md](Inbound-Agent-Policies.md) — sandbox posture for third-party Extensions.

## Planned Changes: Setup Prompts and Voice Apps

☐ Planned. Approved 2026-11-27 by Zahary Karadjov (voice-apps question 2, D1 and D7 (a):
`[setup]` is general to every Extension; relayed by voice-mgr). The conditions in
[Conditions from the approval and site-pack lanes](#conditions-from-the-approval-and-site-pack-lanes)
were set by the owner of those lanes, ah-acq-gaps-mgr, on 2026-11-27.

### `[setup]`: adapting an Extension after installation

Some Extensions install deterministically; others must be adapted to the fleet they are enabled
on. An Extension may declare an optional `[setup]` table:

```toml
[setup]
prompt = "setup/setup.md"               # a file reference, like `readme`
execution_profile = "extension-setup"   # a built-in, narrow profile, narrowed further by the install grant
```

**A setup prompt is not an install hook.** Installation is unchanged: nothing runs at install
time ([Type-aware plugin management](#type-aware-plugin-management)). Enabling an Extension that
declares `[setup]` offers **Run setup**. Setup is an ordinary session, a **setup session**, which
the user starts after installation:

1. **Plan.** The agent reads the setup prompt and the relevant state (read-only) and writes a
   **setup plan**: every change it will make, as a typed operation (configuration keys with their
   scope and value, bindings, execution profiles to create, credential references to request,
   files in the Extension's own state directory).
2. **Approval.** The plan is an approval request on the
   [request substrate (APR-REQ2)](Interactive-Login-Requests.md#apr-req2-one-request-substrate-for-logins-purchases-and-approvals-statusapproved). Nothing has changed before it is decided.
3. **Execute.** The agent applies exactly the approved operations. Each is recorded with the
   Extension, with its before-value, under the owner key of
   [Owned-resource reconciliation](#owned-resource-reconciliation) (part kind `setup`).
4. **Check.** The agent runs the Extension's declared self-test, if any, and reports.

An Extension without `[setup]`, or with a trivial one, is ready once its options are set.

**What a setup session may change:** the options its Extension declares, bindings, execution
profiles and state-directory files its approved plan lists. _Approved 2026-12-28 by the Principles
Council (design choice, reversible)._ Profiles it creates are named
`ext:<extension>/<id>` and are always narrower than the install grant. Nothing compares a
profile with the install grant yet, so a setup creates no execution profile for now: a plan that
holds an `execution_profile` operation is refused (§ "The setup plan and its operations").
_Pending approval._ **It may not:** grant
itself capabilities, credentials or network beyond the install grant; change inbound or voice
authority policies; enroll voices or touch biometric profiles; install anything on a device; or
touch another Extension's resources. The `extension-setup` profile has no repositories unless the
plan names read-only ones, reaches only the model provider and the hosts the install grant lists,
has no `sudo`, and is capped in budget and runtime.

**Uninstall and rollback.** Removal, the disabled state and an update that drops `[setup]` retire
the setup's resources through the owned-resource path: each operation is reverted in reverse
order, restoring each before-value that has not changed since, and a changed one is listed for
the user instead of being overwritten. Re-running setup replaces the previous plan's resources
through a new approved plan. The setup session's record (the plan, its decision, each operation
with its before- and after-values, the self-test result) is kept like any session's.

#### The setup plan and its operations

A setup plan is a list of **typed operations**, each one change with its target and new value:

| Operation           | Target                                                                                                                                                                           | Value               | Reverted by                                        |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------- | -------------------------------------------------- |
| `config_key`        | an option `extensions.<extension>.options.<key>` and its scope (`org`, `team`, `workspace`, `repo`) _Approved 2026-12-28 by the Principles Council (design choice, reversible)._ | the option's value  | removing the key from the setup's fragment         |
| `execution_profile` | `ext:<extension>/<id>`                                                                                                                                                           | the profile's table | removing the profile from the setup's fragment     |
| `state_file`        | a path relative to the Extension's state directory                                                                                                                               | the file's contents | restoring the file, or deleting the one it created |

Bindings and credential references are not operations yet: a plan that names one is refused
when it is submitted, and setup asks for them in its report instead. An `execution_profile`
operation is refused too, when its plan is submitted and when it is applied, until the hub checks
that the profile is narrower than the install grant; setup asks for the profile in its report
instead. _Pending approval._

**The keys a setup may write.** A `config_key` operation writes one option the Extension's
installed manifest declares: its key is `extensions.<extension>.options.<key>`, every segment
spelled exactly so, for a `<key>` of its [`[[options]]`](#options--schema-driven-dialogs), and
its value is a string that option's type accepts, as `ah extensions options --set` stores it.
The plan is checked against the manifest installed when it is submitted and again when it is
applied. Any other key is refused, and the refusal names it as the plan writes it. This is a
list of what a setup may write, not of what it may not: a key added to the configuration later
is not a setup's to write until this list names it. Outside it are the Extension's own
enablement, grants and update policy, other Extensions' keys, and every other section, among
them the LLM policies (`repo.llm-policy`, `repositories.<id>.llm-policy`,
`manager_agent.llm-policy`,
[Configuration.md § Repository LLM Provider/Account Policy and Credential Switching](Configuration.md#repository-llm-provideraccount-policy-and-credential-switching)),
credentials, and every security-critical key
([Configuration.md § Security-critical keys and the monotonic policy floor](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)).
Two option types are outside it too: a `secret-ref` option, which chooses the vault credential
the Extension's pieces receive, and a `json` option, which the hub reads from a trusted scope.
Another spelling of a key (`Extensions`, `extensions.<extension>.Options`) is another key, and
is refused like any other. _Approved 2026-12-28 by the Principles Council (design choice, reversible)._

- **Submitting.** The setup session submits its plan to the hub. The hub checks each operation
  against what a setup may change (above) and refuses the whole plan on the first that it may
  not, naming it. A plan it accepts becomes an approval request, a step of kind `setup_plan`
  bound to the plan's hash, raised by the hub and never by an agent, like a site-pack step; the
  person decides it under the conditions below.
- **Applying.** The session asks the hub to apply each operation of the approved plan, in the
  plan's order. The hub applies an operation only if it is, byte for byte, the next one of the
  approved plan not yet applied; any other is refused, and nothing is written. The hub checks
  the whole plan again first, against what a setup may change: a plan that lists an operation a
  setup may not make fails under the failure rule below, and the failure names that operation.
  _Approved 2026-12-28 by the Principles Council (design choice, reversible)._
  When the Extension is not installed in the organization, or its installed manifest declares
  no `[setup]`, the hub fails the plan under the failure rule, whichever operation is named.
  _Approved 2026-12-28 by the Principles Council (design choice, reversible)._
  Before writing, the hub reads the target's **before-value** (or that it was absent) and
  records it with the **after-value**, under the owner key (part kind `setup`).
- **Failing.** An operation that fails stops the plan: no later operation is applied, the
  operations already applied are reverted in reverse order as below, and the person who approved
  the plan is told, with each operation left as it was and why.
- **Reverting.** On removal, disable, an update that drops `[setup]`, or a re-run's new plan,
  the hub reverts the recorded operations in reverse order. Each is reverted only while its
  target still holds the after-value (a compare-and-swap write); one the user changed since is
  left as it is and listed, with both values, in the result and in an inbox item for the user.
- **The record** of each operation (target, before-value, after-value, applied and reverted
  times, or why it was left) is kept with the setup session's record.

_Approved 2026-12-16 by ZK (VA-I4 setup plan and operations, with the failure rule)._

**Where the operations write.** A setup writes only its own resources, so that reverting it
never touches what the user or another subsystem set:

- **The setup's fragment.** `config_key` and `execution_profile` operations write the setup's
  own named fragment, `extension-setup:<extension>`
  ([Configuration.md § Named fragments](Configuration.md#named-fragments)): a `config_key` at
  its scope, an `execution_profile` as `execution-profiles."ext:<extension>/<id>"` at the `org`
  scope. No other fragment is written, the user's own included. Fragments in a layer own
  disjoint keys, so an operation whose key another fragment at that scope already holds fails
  when it is applied (the failure rule above), and setup asks for that change in its report.
  A setup's fragment that holds anything but the Extension's own options and its own execution
  profiles is left out of the database layers the hub resolves a configuration from and of a
  client's DB workspace layer, and the first such key is reported.
  _Approved 2026-12-28 by the Principles Council (design choice, reversible)._
  An operation that would leave such a key in the setup's fragment fails when it is applied,
  and the failure names the key. _Approved 2026-12-28 by the Principles Council (design choice, reversible)._
  A value in a setup's fragment for an option that the Extension's installed manifest now
  declares as `secret-ref` or `json` is left out of those layers, and its key is reported.
  _Approved 2026-12-28 by the Principles Council (design choice, reversible)._
  A setup's fragment whose Extension has an installed manifest that does not load is left out
  of those layers, and reported, since which of its values that rule leaves out cannot be
  told; one whose Extension the store does not hold is kept. _Approved 2026-12-28 by the Principles
  Council (design choice, reversible)._
  For a setup, three more cases count as an installed manifest that does not load: no root of the
  store holds the Extension and one has an entry of its name that is not used
  ([Reserved names](#reserved-names)); the search ends at an entry that cannot be read; the name is
  not an Extension's. The setup's fragment is then left out of those layers, and an operation of its
  plan is refused and writes nothing. _Pending approval._
  A relaunch that reads the layers its launch recorded leaves out of them, too, a setup's
  fragment and a value that these rules leave out, and a setup's fragment whose Extension's
  installed manifest does not load. _Approved 2026-12-28 by the Principles Council (design choice, reversible)._
  An execution profile in a setup's fragment, written before a plan could no longer hold one, is
  left out of all of those layers, the recorded ones included, and reported; the Extension's
  options in that fragment stay in force. The stored fragment keeps the profile, so reverting the
  plan still removes it. _Pending approval._
- **Before- and after-values.** For a fragment key, the before-value recorded is the key's value
  in that scope's assembled layer before the write. Reverting removes the key from the setup's
  fragment, so whatever the lower layers set shows again. The compare-and-swap compares the
  setup fragment's own value with the after-value: an edit the user made in the setup's
  fragment leaves the operation in place and listed, and a value the user set elsewhere is not
  the setup's and is never written. For a `state_file`, the before-value is the file's earlier
  contents, or that it was absent.
- **Who decides a plan.** A `setup_plan` step is in the `org.change` request category
  ([APR-REQ10](Interactive-Login-Requests.md#apr-req10-only-a-person-changes-the-policy-every-change-is-audited-and-held-steps-follow-the-policy-in-force-statusapproved)),
  because a plan changes the organization's configuration: it is decided by a person who holds
  `org.change`, never by the setup agent, and it is never covered by a standing grant.

_Approved 2026-12-17 by ZK (VA-I4 targets and approval category)._

**The state directory** is `<state>/extensions/<extension>/`, where `<state>` is the hub's state
root: the directory that holds its `state.db`, which is `$AH_HOME` when that is set and otherwise
the build channel's state root
([Local-State-Channels.md § State roots](Local-State-Channels.md#state-roots),
[§ Explicit overrides](Local-State-Channels.md#explicit-overrides)). It is never under the
configuration directory, which an administrator may make read-only, manage centrally or put on a
network share: moving the configuration file never moves the data directories
([Configuration.md § Choosing the user configuration location](Configuration.md#choosing-the-user-configuration-location-user-config-location)). The
directory has no key or variable of its own: it moves with the state root, so a hub whose service
manager supplies a state directory (a systemd unit's `StateDirectory=`, given to the hub as
`AH_HOME` or `XDG_STATE_HOME`) keeps Extension state there too. A `state_file` path is relative to
it and never leaves it. Each write is atomic: the contents go to a temporary file in the same
directory, which is then renamed over the target, so a reader sees the old file or the new one,
never part of either. A state directory that cannot be created or written fails the operation
under the failure rule above. Setup runs on a local or single-organization hub; a multi-tenant
hub does not offer it yet and answers its setup routes as not found, and its uninstall reverts no
setup.

_Approved 2026-12-17 by ZK (VA-I4 state directory)._

#### Conditions from the approval and site-pack lanes

A setup session holds to these, whatever its plan says:

1. **The plan's approval is a person's decision on the request substrate**
   ([APR-REQ2](Interactive-Login-Requests.md#apr-req2-one-request-substrate-for-logins-purchases-and-approvals-statusapproved)), made with the per-request confirmation of
   [APR-REQ6](Interactive-Login-Requests.md#apr-req6-only-the-person-can-decide-a-request-or-drive-its-surface-even-on-the-agents-own-host-statusapproved) (the OS prompt locally, a passkey on a hosted server). The setup agent never
   decides it.
2. **A setup session never changes the capability policy, grants, presets or the organization
   cap.** These are reserved decisions under [APR-REQ10](Interactive-Login-Requests.md#apr-req10-only-a-person-changes-the-policy-every-change-is-audited-and-held-steps-follow-the-policy-in-force-statusapproved), needing `org.change` and a
   person, so they are never among a setup plan's typed operations.
3. **A setup step that is a capability** (a message, a connector write, a payment) **resolves under
   the workspace policy like any other session's step** ([APR-REQ7](Interactive-Login-Requests.md#apr-req7-every-capability-has-an-effect-set-by-the-workspace-admin-statusapproved) to
   [APR-REQ9](Interactive-Login-Requests.md#apr-req9-how-the-policy-composes-with-the-other-layers-and-what-it-records-statusapproved)). There is no setup-specific bypass.
4. **Setup never approves, promotes or publishes a site-pack version.** Those are a person's
   decisions ([SITE-REQ2](#site-req2-global-sites-ship-bundled-regional-sites-come-from-the-marketplace-agent-written-packs-can-be-promoted-statusapproved), [SITE-REQ3](#site-req3-pack-code-is-trusted-code-so-only-signed-or-person-reviewed-packs-run-in-a-credentialed-browser-statusapproved)).
5. **A setup that writes browser `siteModes`** for an Extension's site pack follows
   [SITE-REQ4](#site-req4-a-pack-carries-its-sites-terms-posture-which-sets-the-default-mode-statusapproved) and [Bundled packs (SP4)](#bundled-packs-sp4): one rule per uncovered
   domain, an existing operator rule never touched, and the pack recorded as the rule's source.

### `[[voice_apps]]`

A voice app ([Voice Apps](Voice-Apps.md)) is an Extension part, `[[voice_apps]]`, with the fields
of [Voice Apps → Packaging as Extensions](Voice-Apps.md#packaging-as-extensions). It joins the
closed part-type discriminator with its own validator, install handler and runtime handler. It is
not code-bearing: its files are prompts, rules and schemas, and its tools come through the
Extension's ordinary parts, whose grants are shown and approved as today. Its triggers are
bindings of the voice trigger source ([Trigger Bindings](Trigger-Bindings.md#source-adapters)).
An Extension with a voice app carries the `voice-app` category ([Categories](#categories)).

## Planned Changes: Trigger and Action Adapters

☐ Extensions may supply versioned event-source and integration-action adapters
with option/payload schemas, credentials references, capability grants,
subscription/polling lifecycle, and declared delivery guarantees. Use existing
installation/update authorization; source removal preserves binding history and
unfinished obligations. See [Trigger Bindings](Trigger-Bindings.md#source-adapters).

## Planned Changes: Practice Extension Points

[Enabled Practices](Enabled-Practices.md) are delivered as Extensions. This
section adds the manifest fields and part kinds they need. Each part kind joins the
closed type discriminator of
[Type-aware plugin management](#type-aware-plugin-management), with its own
validator, install handler and runtime handler; none of them executes code at
install time. Every field is optional, so existing manifests remain valid.

✓ Implemented by Enabled-Practices EP1: `categories`, `provides` and the slot
registry, `depends_on`, `conflicts`, the final enablement-resolution step, the
`duration` option type, per-scope `ah extensions enable|disable`, and built-in
Extensions with their default enablement (`default_enabled`). ✓ Implemented
by EP2: `[[prompt_fragments]]`. ☐ Still planned: `[[schedules]]` (EP5),
`[[landing_branch_rules]]` (EP6) and `[[persistent_agents]]` (EP11).

```toml
# extension.toml
name     = "agents-branch-workflow"
title    = "Agents branch workflow"
version  = "1.0.0"
description = "Shared agents integration branch with automatic promotion to dev."
categories = ["practice"]
provides   = ["branching-model"]      # exclusive slot (see Slots)
conflicts  = []                       # other Extension names
depends_on = []                       # other Extension names

[[options]]
key  = "repository-class"
type = "enum"
enum = ["product", "specification", "infrastructure", "third-party-fork"]
required = true

[[options]]
key  = "promotion-check-interval"
type = "duration"
default = "30m"

[[prompt_fragments]]
id     = "branching-rules"
target = "base"                       # base | role | task
roles  = ["implementation", "reviewer"]  # optional; default all roles
tiers  = ["full", "lite"]             # optional; default both
order  = 200
path   = "prompts/branching-rules.md" # or: program = "prompts/branching-rules.ts"

[[schedules]]
id        = "promotion-check"
scope     = "repository"              # repository | workspace
when      = "${options.repository-class} == 'product'"
every     = "${options.promotion-check-interval}"
concurrency_policy = "Forbid"
on_retire = "finish"                  # finish | cancel the in-flight run
workflow  = "ah-lib://workflows/promote-agents-to-dev"

[[persistent_agents]]                 # (declared by the coordinator practice)
id          = "coordinator"
alias       = "coordinator"           # addressed as @coordinator
description = "Workspace overview and interventions"
scope       = "workspace"
role        = "coordinator"
prompt_mode = "fork"                  # questions are answered in forks
context     = "accumulating"          # accumulating | materialized
feed        = "workspace"             # accumulating: event subscription
compaction_budget = "${options.context-token-budget}"
cache_lifetime = "long"               # long | short; optional, default long
# materialized instead declares:
# artifact = "spec-index"             # the artifact the session has read
# max_edit_percent = "${options.max-edit-percent}"
```

### Categories

✓ `categories` is a list of presentation labels. The registered categories are
`practice`, `workspace-template`
([Workspace Templates](Workspace-Templates.md)), `saas-connector`,
`department-preset`
([Department SaaS Connectors](Department-SaaS-Connectors.md)) and, planned,
`voice-app` ([`[[voice_apps]]`](#voice_apps)). The WebUI and TUI
list `practice` Extensions in their Practices view and the CLI filters with
`ah extensions list --category <c>`. A category grants no authority and changes
no enablement rule, with one launch-time exception: naming a `saas-connector` or
`department-preset` Extension with `--with` also selects its transitive
`depends_on` Extensions (see
[Department SaaS Connectors → `--with`](Department-SaaS-Connectors.md#with-selection)),
whereas `--with` of any other Extension leaves an unmet `depends_on` to the final
enablement-resolution step below. Unknown categories are rejected at manifest
validation, so the set stays curated; a list may not repeat a category.

### Slots

✓ `provides` names slots the Extension fills. A slot is registered by Agent
Harbor, in a closed core registry, with:

- **cardinality** — `exclusive` (at most one effective provider per scope) or
  `multiple`;
- a **contract** — option keys and types every provider must declare, which core
  code reads from the active provider. The `branching-model` contract is
  `landing-branch` (optional string) and `publish-landing-branch-on-start`
  (boolean, default `false`), plus optional `[[landing_branch_rules]]` tables
  that core validates a milestone landing branch against
  ([Enabled Practices → Branching practices](Enabled-Practices.md#branching-practices));
  `build-tool` declares none. A manifest that declares `[[landing_branch_rules]]`
  without providing `branching-model` is rejected (the rules arrive with EP6).

The registered slots are `branching-model` and `build-tool`, both `exclusive`.
A manifest that provides an unregistered slot is rejected at manifest
validation. A contract option must be declared with the contract's key **and
type**; one declared with another type fails the final step like a missing one.
When a contract option resolves to no value (no stored value, no default),
core reads the contract's own default (`false` for
`publish-landing-branch-on-start`), so a provider need not repeat it.

A new final step of [Enablement Resolution](#enablement-resolution), after the
entitlement and disabled-state clamp of step 3, rejects two effective providers of an exclusive slot in one scope, and rejects a
provider that does not declare the contract's options. `depends_on` and `conflicts`
between named Extensions are checked at the same step: every Extension named in
`depends_on` must also be effective in the scope, and none named in `conflicts`
may be. The Extension-name list is `depends_on`, not `requires`, because
`[requires]` is already the capability-facets table of the
[superset manifest](#the-superset-manifest--one-workspace-add-on-unit). Each failure is a
configuration error reported before session launch and explained with the
origins of both enablement keys. Core code queries "the active provider of slot
S" and never names an Extension.

An enablement key's origin names the layer the winning value came from and its
file or source, as `ah config --explain` does — for example
`extensions.feature-branches.enabled = true at repo scope (/src/app/.agents/config.toml)`,
`extensions.x.enabled = true as the built-in default of ah-lib://extensions/x`,
`--with x (launch override)`, or, for a `depends_on` Extension no layer
enables, `extensions.x.enabled is not set at any scope`. A pinned key also names
its pinning scope. `ah agent start` and the `ah <agent>` launchers run the step
before any other launch side effect and refuse the launch; the server's executor
refuses a task session whose Extension set fails it: the agent is not started,
the session fails, and its event record carries the explained failure.

### Per-scope enable and disable

✓ `ah extensions enable <name>` and `ah extensions disable <name>` write
`extensions.<name>.enabled = true` or `false` at a scope, and `--clear` removes the
key there. Unlike `add` and `remove`, they install, verify and purge nothing and
never touch the disabled state. `disable` is the only command that turns off a
built-in that is enabled by default, because only an explicit `false` overrides
the built-in's lowest-precedence default. Both refuse a key pinned by a more
foundational scope than the one written — a pin masks the key out of every layer
above the pinning one, so the written value could never take effect — naming the
pinning scope. Both refuse a write that would make the final resolution step
above fail; a failure the configuration already had before the write does not
refuse it, so a broken configuration can be repaired one key at a time. They are
specified in
[CLI → Extensions → Planned Changes: Enabled Practices](CLI/extensions.md#planned-changes-enabled-practices).

### `[[prompt_fragments]]`

✓ Implemented (EP2): `ExtraManifest::prompt_fragments`
(`crates/ah-extensions/src/schema.rs`). `id` is unique within the Extension;
`order` defaults to `0`; `roles` and `tiers` (`full`, `lite`) default to all;
exactly one of `path` and `program` is set. A plain `path` and a `program` are
payload files, captured with the Extension's content address and checked at
install (a fragment file must be UTF-8 and carry no include marker); `ah-lib://`
and `ah-db://` paths are resolved at assembly. An `ah-db://` fragment is read
from the virtual-files store at the session's scope: the REST server's spawn
paths read the organization's `config_files`, and a local CLI launch with no
server configured reads the local deployment's (tenant zero's) in this
machine's database; the session's snapshot records the content it read. A local
launch configured to use a remote server refuses the fragment, naming the
server route (`--server`) (see
[Enabled Practices → Prompt assembly](Enabled-Practices.md#prompt-assembly)). A missing virtual
file fails assembly.
`${options.<key>}` interpolates into fragment file text, and an option a
fragment needs that has no value fails assembly. A `program`-form fragment makes
the Extension privileged.

A fragment contributes instruction text to sessions whose resolved Extension set
contains the Extension, filtered by `target`, `roles` and `tiers`. `path` is a
file reference (a plain path inside the Extension, `ah-lib://`, or an admin
`ah-db://` virtual file). `program` names a prompt program run under the
[workflow-command](Workflows.md) contract, resolved through the ah-lib overlay
chain, receiving `{ "options": …, "slots": { "<slot>": "<provider>" }, "role": …,
"tier": … }` as JSON on stdin, and producing the fragment on stdout. A program's
output must depend only on that input and the Extension's version. The assembly
order and session snapshot are defined in
[Enabled Practices → Prompt assembly](Enabled-Practices.md#prompt-assembly).
Fragment text is not an `ah-lib` prompt asset: an
[`<!-- ah-lib:include … -->` marker](Configuration.md#shared-fragments-in-role-prompts)
in a fragment file is rejected at install-time validation, and one in a
program's output fails assembly. `affects_sessions` derives `true` for any
Extension with a fragment, and a manifest that declares `affects_sessions = false`
beside a fragment is rejected, as for Active Proxy parts, because a fragment only
takes effect in sessions.

### `[[schedules]]`

A schedule template the server materialises as an owned
[scheduled task](Scheduled-Tasks.md#planned-changes-extension-owned-schedules)
in every instantiation `scope` where the Extension is effective and the optional
`when` expression over its options holds. `every`/`cron`, the concurrency policy,
and the target (`workflow` or a task template) accept `${options.*}`
interpolation; changing an option updates the materialized task in place.
`on_retire` chooses what happens to an in-flight run when the schedule is retired.
`every` takes a duration in the [`duration` option syntax](#options--schema-driven-dialogs),
converted at materialization to the scheduler's
[interval trigger](Scheduled-Tasks.md#interval-syntax) in whole seconds
(`every_secs`); a value that is not a
whole number of minutes, at least one, fails reconciliation for that part, as the
scheduler fires at one-minute precision.
A `workflow` target materializes as the scheduler's `workflow` target and a task
template as its `task` target
([Scheduled Tasks → Planned Changes](Scheduled-Tasks.md#planned-changes-extension-owned-schedules));
either fires as the Extension's execution principal.

### `[[persistent_agents]]`

A durable agent session the server keeps alive per instantiation `scope`, of the
[persistent agent](Persistent-Agents.md) type: its `id`, `alias` and `description`,
the `role` it runs, its `prompt_mode`, its `cache_lifetime` where the agent lets
Agent Harbor choose one, and how it holds `context` — `accumulating` (an event
`feed` bounded by `compaction_budget`, a positive integer of context tokens) or
`materialized` (a synthetic session over an `artifact`, rebuilt once its edit log
exceeds `max_edit_percent` of the artifact's size). `max_edit_percent` is an
integer from 1 to 100: option types have no fractional number, and a percentage
needs none. After `${options.*}` interpolation, a budget or percentage that is not
an integer in range, or fields of the other context kind, fail reconciliation for
that part, as an `every` that is not a whole number of minutes does. An alias is
unique per workspace. Its lifecycle — creation, delivery of unread events, consumption
checkpoints, suspension at a safe point when retired, resumption of the same
session when re-enabled, rebuilds — is specified in
[Persistent Agents](Persistent-Agents.md#lifecycle).
Persistent agents are session-affecting and require the same capability grants a
human-launched session of that role would.

### Owned-resource reconciliation

Materialized schedules and persistent agents carry the owner key
`(tenant, extension, part kind, part id, instantiation scope)` and are reconciled
from resolved configuration, never from enable/disable events, as specified in
[Enabled Practices → Practice-owned server resources](Enabled-Practices.md#practice-owned-server-resources).
Extension removal, the disabled state, an update that drops a part, and lapsed
entitlement all retire owned resources through that one path.

### Built-in Extensions

✓ Agent Harbor ships Extensions inside ah-lib under `ah-lib/extensions/<name>/`
(`extension.toml` plus payload), addressable as `ah-lib://extensions/<name>` and
replaceable through the ah-lib overlay chain. Built-ins are installed by default;
each declares its default enablement, which is the lowest-precedence value of its
`extensions.<name>.enabled` key and is overridden and pinned like any other.

- **Resolution.** A built-in is a directory, resolved whole from one tier of the
  chain: the overlay's `extensions/<name>/`, else the base's, else the copy
  compiled into the binary (written once to a content-addressed directory under
  `$AH_HOME/cache/builtin-extensions/` when its payload is needed; where
  `$AH_HOME` is read-only, as for `ah agent start` inside
  `ah sandbox --mode static`, under the user's private
  `ah-builtin-extensions-<uid>` directory of the temporary directory instead,
  used only when it is the user's own and closed to everyone else; and
  `ah sandbox` writes the embedded copies before it starts its workload, for a
  sandbox whose temporary directory is read-only too). One tier's
  manifest never describes another tier's payload. The chain is the one the
  configuration's **trusted** layers select: `ah-lib.overlay-path` from an
  untrusted layer (the in-tree repository files, a workspace file not at its
  enrolled revision) is ignored for built-ins, and `ah-lib.path` counts only
  from the person's own settings, never from a repository's or workspace's
  configuration ([Configuration.md § "`[ah-lib]` Section"](Configuration.md#ah-lib-section)),
  so a cloned repository cannot substitute one. Either counts only as an
  absolute path. The REST server resolves the packaged
  or embedded chain.
- **Installed by default.** A built-in answers for its name wherever an installed
  Extension does — `info`, `options`, `enable`, launches and the server's task
  materialization — without `ah extensions add`. An Extension installed into the
  store under the same name shadows the built-in and its default. Where an entry of
  that name, or the store, cannot be read, no built-in answers for the name.
  _Pending approval._
- **Default enablement.** A built-in's manifest declares it with
  `default_enabled = true | false` (absent: no default). The declared values form
  one configuration layer at the lowest precedence of all, below the system
  scope ([Configuration → Layers](Configuration.md#configuration-layers-and-precedence)),
  which `ah config extensions.<name>.enabled --explain` reports as the
  `built-in` layer. Only a built-in may declare `default_enabled`: the store
  refuses to install a manifest that does, rather than ignore it, because an
  installed Extension is enabled by configuration alone.
- A built-in whose manifest is missing, ambiguous, invalid, reserved or named
  differently from its directory is left out and reported by
  `ah extensions list`.
- **Parsed once per text.** Every configuration resolution discovers the
  built-ins, and a daemon resolves its configuration every few seconds, so a
  process parses and validates each manifest text once and reuses the result
  while that text is unchanged (an edited manifest is parsed again; a manifest
  that does not parse is reported on every discovery with the same message).
  The daemon logs its reads every ten minutes while they change
  (`built-in manifest reads since the start`, `hits` and `misses`, on the
  `ah_hub_perf` target).

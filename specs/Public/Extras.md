<!-- SPDX-License-Identifier: Apache-2.0 -->

# Extras — User-Defined Agent Capability Bundles

> **Status:** Design draft, 2026-07-13. Plans an unbuilt feature; the
> implementation plan is [Extras.milestones.org](./Extras.milestones.org).
> "Extra" is deliberately distinct from the
> [Agent-Capability-Model](./Agent-Capability-Model.md) (which describes
> what an agent _can do_); an Extra is what a _user adds_ to an agent.

## Summary

An **Extra** is a named, versioned bundle that a user defines once and
reuses across machines, workspaces, and agents. A single Extra can carry
any of: **skill files**, **MCP servers**, **plugins/extensions**, and the
**credentials** those pieces require. Agent Harbor translates one
source-format-neutral Extra into each coding agent's _native_ format at
launch — a Claude Code `SKILL.md` + `.mcp.json` entry, a Cursor
`.cursor/mcp.json`, a Goose `--with-extension`, a Codex `config.toml`
block — and injects the required credentials from the encrypted vault.

The Figma wireframing setup is the motivating example: it is one Extra
(`figma-wireframing`) = the `figma-wireframing` skill + the official
Figma MCP server + a `figma-pat` credential. Today a user wires those by
hand, per machine, per agent; an Extra makes it one declaration.

Users control a **default set of Extras per workspace and per
repository** (repo defaults apply to every workspace that includes the
repo), and **add or remove** specific Extras per task at launch. Extras
are shared and discovered through the **Extras Marketplace** on the AH
website.

## Motivation & Principles

- **One declaration, every agent, every machine.** The pain this removes
  is exactly what we hit standing up Figma: an MCP server, a credential,
  and a skill file, replicated by hand per agent and per machine. An
  Extra is declared once and materialized everywhere.
- **Credentials are first-class, not env-var afterthoughts.** An Extra's
  secrets live in the encrypted, synced vault
  ([Credentials-Management](./Credentials-Management.md),
  [Platform-Login-and-Credential-Sync](./Platform-Login-and-Credential-Sync.md)),
  not in a plaintext `.mcp.json` env field.
- **Honest per-agent translation, never silent drop.** Where an agent
  cannot host part of an Extra (no MCP transport, no skills), the
  translator surfaces it as _unsupported_ per the
  [Agent-Capability-Model](./Agent-Capability-Model.md) honest-unknown
  discipline — it does not pretend the Extra is fully active.
- **Layered, governed by pins.** Extras carry code execution, network
  egress, and secret access, so **Extra grants remain security-critical**;
  enablement rides the general configuration merge and a org/team admin
  enforces policy by **pinning** `extras.<name>.enabled` via the `extras`
  fragment's `enforced` array
  ([Configuration → Non-overridable pins](./Configuration.md#non-overridable-pins-generalized)).
  Because the keys are per-extra and namespace-disjoint, different scopes
  enabling different Extras accumulate as a union by construction, while a pin
  forces a mandated or forbidden Extra against any higher layer.
- **Marketplace trust is explicit.** Third-party Extras run code; their
  distribution, signing, capability auditing, and sandbox posture are
  designed in, borrowing the deferred adapter-marketplace framing
  ([Agent-Messaging-and-Presence-Adapters](./Agent-Messaging-and-Presence-Adapters.md)
  §"Adapter marketplace").

## The Extra Model

An Extra is a manifest plus its payload. The manifest is
source-format-neutral; the payload is whatever the pieces need.

```toml
# extra.toml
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
kind = "bearer_token"          # reuses Credentials-Management auth classes
scopes = ["file_content:read"]
inject_as = { env = "FIGMA_API_KEY" }

[[plugins]]                    # optional agent-native plugins/extensions
# ...

[requires]                     # capability facets the Extra needs
mcp = true
skills = true

[pricing]                      # OPTIONAL — present only for a PAID Extra
sku = "extra-figma-pro"        # platform price-catalog SKU; gates install/launch
```

- **Paid Extras** declare a `[pricing]` table with a `sku`. A free /
  skills-only Extra omits it. At launch the `sku` is checked against the
  platform entitlement (`GET /api/v1/orgs/:org/entitlements/:sku`) through an
  injectable `EntitlementSource`; an org that is **not entitled** to the SKU is
  **refused fail-closed** — no materialization, no credential injection —
  exactly like a revoked version. See the EX9 milestone.

- **Resolution** produces an _effective Extra set_ for a task (see
  Layering). **Translation** (per agent) emits the native artifacts.
  **Injection** places credentials into the launched agent's sandbox.
- Extras are **versioned** and content-addressed for provenance; the
  Marketplace distributes signed versions.

### The superset manifest — one workspace add-on unit

The Extra is the **single add-on unit** of a workspace: one declaration,
one install path, one enablement record. Beyond the agent-affecting
pieces above it carries the presentation, options, and workspace-surface
fields that let it be an org's whole "install this capability" primitive:

```toml
# extra.toml (the superset)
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
  [File references and virtual files](./Configuration.md#file-references-and-virtual-files):
  a plain path (committed in the Extra), a built-in `ah-lib://<path>` asset, or an
  admin-managed `ah-db://$org/<name>` / `ah-db://$team/<name>` virtual file.
  **Secrets are excluded from virtual files** — a `secret-ref` option resolves
  through the vault instead (see Options & Schema-Driven Dialogs).
- **`[[ui_plugins]]`** is the unification (below): each entry is a
  directory holding an `ah-plugin.json`, bundling one or more
  [Plugin-Framework](./Plugin-Framework.md) UI plugins (`panel`,
  `inbox-item`, `activity-feed`, `slot`).
- **`affects_sessions`** is the machine-readable answer to "does this
  Extra affect agent sessions?" It is **derived**: `true` iff the Extra
  contributes any `[[skills]]`, `[[mcp_servers]]`, `[[credentials]]`,
  agent-native `[[plugins]]` or `[[active_proxy_plugins]]`; a pure `[[ui_plugins]]`-only Extra is
  workspace-surface-only and derives `false`. An author may **declare** it
  to override the derivation, except Active Proxy parts always require `true`.
  The flag **gates** where the Extra is
  selectable (per-task/per-role vs per-workspace — see Enablement
  Resolution).
- **`[[options]]`** is the typed options schema (below); values
  interpolate into any piece via `${options.<key>}`.
- **`superseded_by`** is an optional author-side deprecation pointer to a
  replacement Extra (a ref or URL); it complements the admin-side removal
  remediation (see Removal → Disabled State).

The manifest stays `deny_unknown_fields`; every field above is a **known
field** of the one superset schema — there is no second manifest format.

### One Extra, agent pieces + workspace surfaces

Historically two "extras" notions coexisted: this spec's `extra.toml`
(skills / MCP / credentials / agent plugins) and the
[Plugin-Framework](./Plugin-Framework.md)'s `ah-extra.json` `ExtraBundle`
(UI plugins + bundled agent skills + assets). The unified model **folds
the Plugin-Framework bundle into `extra.toml` as `[[ui_plugins]]`**, so a
single Extra carries agent-affecting pieces **and** workspace UI surfaces
under **one install/enable path**:

- `[[skills]]` / `[[mcp_servers]]` / `[[credentials]]` / `[[plugins]]`
  materialize into each agent at launch (Per-Agent Translation).
- `[[ui_plugins]]` install into the Plugin Host and render into the WebUI
  and TUI surfaces the Plugin-Framework defines.

Installing the Extra installs every part into the right place; enabling it
sets **one** `extras.<name>.enabled` key (Configuration-Backed Enablement); resolving
it consults **one** `affects_sessions` classification. The Plugin-Framework's
`ah-extra.json` envelope is retired in favor of the `extra.toml` superset;
a Plugin-Framework plugin directory (`ah-plugin.json`) is now referenced
_from_ an Extra via a `[[ui_plugins]]` entry rather than wrapped by a
separate manifest.

### Type-aware plugin management

The Extras service is the single management plane for every plugin part. The
part table in `extra.toml` is a closed type discriminator: agent-native
`[[plugins]]`, `[[ui_plugins]]`, and `[[active_proxy_plugins]]` have distinct
validators, compatibility rules, grant presentations, installation handlers,
and runtime handlers. An unknown code-bearing part type fails installation. The
Marketplace never guesses a runtime from a filename or executable extension.

For example, a response-correction Extra identifies its part explicitly:

```toml
name = "environment-corrections"
version = "1.0.0"
description = "Correct environment-sensitive tool calls."

[[active_proxy_plugins]]
id = "direnv-enforcer"
manifest = "active-proxy/direnv/active-proxy-plugin.toml"
```

Publishing and installation sign and content-address the entire Extra, including
every referenced part manifest and executable. Validation is atomic: no UI or
agent part becomes visible when an Active Proxy part is invalid, incompatible,
or escapes the package root. Install-time inspection never executes a plugin or
an author-defined install hook. `ah extras info`, Marketplace cards, and the
install confirmation group grants by part type so response inspection/mutation
cannot be mistaken for a UI contribution.

Runtime ownership is deliberately local. The Extras/plugin manager resolves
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

Enablement has two gates for an Active Proxy part. The Extra must be installed,
entitled, trusted, enabled, and present in the effective session Extra set; the
session must then separately opt into `observe`, `correct`, or `enforce` and
select the plugin/rule IDs. Ordinary Extra enablement alone never changes an LLM
response. The resolved plugin versions and order are frozen for the session.
Updates apply to new sessions, and an emergency revocation terminates or demotes
the affected active lease without hot-swapping a process during an item.

### Concrete Active Proxy package schema (EX18e)

`[[active_proxy_plugins]]` is a strict table with exactly `id` and `manifest`.
IDs must be unique ASCII identifiers; manifest paths must be unique portable,
Extra-root-relative paths. An explicit `affects_sessions = false` is invalid.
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
  `macos-x86_64` and `macos-aarch64`. Each entrypoint has an Extra-root-relative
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
mutable `Extra.manifest`, parsed catalog metadata and CLI/HTTP display cannot
become grant authority. All inspection paths share the captured typed projection
and label it **grant-blocked / runtime unavailable**. They never reopen nested
files to derive authority or execute install hooks. Installation and ordinary
Extra enablement do not activate correction.

This slice is packaging and inspection, not owner approval, an immutable session
launch plan, or implemented PluginHost confinement. Actual installed-store and
configuration updates still use the existing non-transactional path; successful
immutable verification/staging must not be confused with an atomic installation.
Persisted authenticated grants, atomic installation, runtime enforcement and
original EX18 / Active Proxy M1 completion remain open.

### Capability-bearing parts and grants

`privileged` is retained in catalog and API projections for compatibility, but
has one narrow meaning: **the Extra requests at least one security-sensitive
capability**. In the current schema that is true for credentials, MCP servers,
and agent-native plugins; Active Proxy and other code-bearing plugin part types
also derive it. A skills-only Extra remains repo-appropriate. Unknown part types
or capabilities fail closed and are treated as capability-bearing until a
trusted host understands them.

This classification answers whether lower-trust configuration may enable the
Extra by itself. It does **not** grant process execution, network, secrets,
filesystem access, provider-content access, response mutation, or any other
authority. Those decisions use a normalized **capability envelope**:

```text
CapabilityRequest {
  name,                       # versioned registry name
  scope,                      # canonical structured scope, never display text
  required,                   # false means the part can operate without it
  reason
}

CapabilityGrant {
  extra, part_type, part_id,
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

`ah-extras::capability` is a pure comparison/resolution foundation. Its validated
identity includes Extra name, part type/ID, publisher account, and signing key.
Constructing an authority does not authenticate an approver or verify a signed
manifest. Typed part adapters, trusted configuration writes, persisted approval
provenance, launch projection, and broker enforcement remain EX18 integration
work; the compatibility `privileged` flag is not an input to this resolver.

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

An Extra version remains one signed, content-addressed, atomic artifact; Agent
Harbor never mixes plugin files from different versions. Therefore **all**
affected policy subjects must permit the candidate before an automatic update
can install. A package-level `extras.<name>.update-policy` governs non-plugin
payload and is the default for plugins without an override;
`extras.<name>.plugins.<part-type>.<part-id>.update-policy` supplies the requested
per-plugin policy. If any changed part says manual, any same-capabilities check
fails, or any hard blocker applies, the whole candidate stays pending. Unchanged
parts do not create a barrier.

A release changing only version/signature bookkeeping still consults the package
default. Having no changed payload or plugin parts never authorizes unattended
installation by itself.

Update policy and grants are security-critical keys in the `extras`
configuration fragment and participate in normal precedence and pins. Installed
versions retain their exact grant fingerprint for provenance. An update affects
new plugin processes and new agent sessions; runtimes that freeze versions for a
session, including Active Proxy, never hot-swap a candidate into an in-flight
transaction.

`ah-extras::update_policy` evaluates a complete supplied snapshot and returns
global and per-changed-subject blockers. Each hard check must be explicitly
passed; absent or unchecked evidence blocks automation. The caller must verify
the signed whole-artifact snapshot, supply release ordering and authenticated
delegation from configuration, and revalidate before an atomic install. This
pure decision API performs no installation or grant persistence and does not
claim that `auto-update-always` consent has been collected by constructing an
enum value.

### Pending-update reconciliation and suppression

The Marketplace reconciler compares each installed Extra with the highest
eligible signed candidate after catalog reload and periodically thereafter. A
candidate that cannot auto-update is a **standing condition**, not a one-shot
toast. The reconciler publishes one level-triggered
`ExtraUpdateAvailable` notification per installed instance, with a stable
correlation identity derived from tenant/install identity, Extra, and publisher.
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

An Extra's `[[credentials]]` reuse the existing vault with **no new
crypto**: each secret is another sealed object with its own per-secret
DEK under the RUK → UMK → identity → DEK envelope
([Platform-Login-and-Credential-Sync](./Platform-Login-and-Credential-Sync.md)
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
Extra declares (`inject_as = { env = … }`, a keychain entry, or a config
file), never persisted in the repo.

### Migrating the Figma setup off a plaintext `.mcp.json`

The repo-root `.mcp.json` historically wired Figma the hand-rolled way — a
`figma-context` server with a plaintext env field:

```jsonc
// .mcp.json (the pre-Extras hand-wiring)
"figma-context": {
  "command": "npx",
  "args": ["-y", "figma-developer-mcp", "--stdio"],
  "env": { "FIGMA_API_KEY": "${FIGMA_API_KEY}" }
}
```

That entry carries **no secret in the repo** — `${FIGMA_API_KEY}` is an
env _reference_ that resolves from each developer's shell. The Extras path
replaces the reference (and the per-machine `export FIGMA_API_KEY=…` it
depends on) with a synced, sealed vault credential:

1. **Seal the token into the vault** (EX1). The token is taken from you
   here; it is never written to the repo:

   ```sh
   ah credentials add --service figma --credential figma-pat --kind bearer_token
   ```

2. **Add the shipped `figma-wireframing` Extra** (EX5). `ah` ships this
   Extra in its standard library at `ah-lib/extras/figma-wireframing/`
   (embedded in the binary), so it is installable from the shipped
   directory:

   ```sh
   ah extras add figma-wireframing --from ah-lib/extras/figma-wireframing
   ```

At launch (EX4) `ah` translates the Extra into each agent's native format
and injects the sealed `figma-pat` as the `FIGMA_API_KEY` env var into the
agent-spawned MCP — the same variable the `.mcp.json` entry named, now
sourced from the vault instead of a plaintext env field.

**Non-breaking transition.** The `.mcp.json` `figma-context` entry is kept
as-is (`.mcp.json` is strict JSON and cannot carry an inline comment), so
developers who still `export FIGMA_API_KEY` in their shell keep working
during the transition; the vault-backed Extra is the recommended path
going forward. (The Extra's `figma` MCP is the official remote Dev-Mode
server at `https://mcp.figma.com/mcp`, which reads+writes; the legacy
`figma-context`/Framelink stdio server was read-only.)

## Layering, Defaults & Per-Task Overrides

Extras enablement, options, capability grants, and update policies are ordinary
configuration, resolved through the layered system in
[Configuration](./Configuration.md). Extras owns one named
**config fragment** — the `extras` fragment — at each configuration scope, and
its state is expressed as **per-extra keys** rather than a single array:

- **Enablement:** `extras.<name>.enabled = true | false`.
- **Options:** `extras.<name>.options.<key> = <value>`.
- **Capability grants:**
  `extras.<name>.plugins.<part-type>.<part-id>.grants = […]` (trusted scopes
  only).
- **Update policy:** `extras.<name>.update-policy` with optional per-plugin
  overrides under `extras.<name>.plugins.<part-type>.<part-id>.update-policy`.

```toml
# .agents/config.toml (repo scope) — applies to every workspace including this repo
[extras.figma-wireframing]
enabled = true
[extras.spec-review]
enabled = true

[extras.repo-stats.options]
project = "storefront"
window  = "90d"
```

The same keys appear in the reform's `config_fragments` table as the `extras`
fragment at each database scope (`org` | `team` | `workspace` | `repo`); the
resolver assembles the config-file layers and the database `extras` fragments and
merges them with the **general, source-agnostic merge engine** — Extras adds no
bespoke merge logic.

- **Per-extra keys realize the "default = union of scopes" intent by
  construction.** Different scopes enabling _different_ Extras accumulate under
  the standard merge — the union is what the disjoint `extras.<name>.enabled`
  keys produce, with no special union pass. A conflict on the _same_ Extra (one
  scope sets `extras.<name>.enabled = true`, another `false`) resolves by the
  normal layer precedence, and a **pin** can force the outcome.
- **Precedence** follows the standard chain
  ([Configuration Layers and Precedence](./Configuration.md#configuration-layers-and-precedence)):
  a database repo `extras` fragment sits above the in-tree repo scope, so an
  admin can override a committed `extras.<name>.enabled` without a commit, and a
  database-repo-vs-in-tree conflict resolves database-wins with a warning surfaced
  in `ah config <key> --explain`.
- **Security decisions are enforced by pins, not a bespoke floor.** Enablement,
  capability grants, and update delegations are security-critical. An org/team
  admin can mandate or forbid an Extra and cap its grant/update keys through the
  fragment's `enforced` array (see
  [Grants via Pins](#grants-via-pins-security-critical-enablement)).
- **Per-task overrides** are launch flags on `ah <agent>` /
  `ah agent start` (NOT a session command): `--with <extra>` /
  `--without <extra>`, resolved _after_ the config layers merge (the
  `manager.auto-answer` pattern) and mirrored by a REST field on task
  creation: **`CreateTaskRequest.extras = { with: [...], without: [...] }`**
  (serde default — omitting it falls through to the layered defaults),
  exactly as `manager.auto_answer` is carried on `CreateTaskRequest`.
- **Repo defaults propagating to every workspace** = the repo-scope
  `extras` fragment / `.agents/config.toml` layer, inherited by any workspace
  that includes the repo.

### REST surface

- **Task creation** gains the `CreateTaskRequest.extras` field above.
- **Extras management** (for the CLI, GUI, and Marketplace) adds
  endpoints under `/api/v1/extras` — list/info, add/remove on a scope's
  default set, install (fetch + verify + add-from-file), and publish
  (gated by `publication.approve`). Specified in EX5/EX6.
- **Grant and update management** adds per-part grant inspection/change,
  per-package/per-plugin update policy, pending-candidate list/approve/suppress,
  and capability-diff endpoints. These are specified in the EX18–EX20 plan.
- The management endpoints carry per-extra **options** and a **scope**
  (org/workspace/repo); the `with` selector accepts a structured
  `{name, version?, options?}` (see Options & Schema-Driven Dialogs).

## Relationship to the Configuration-System Reform

Extras enablement, options, capability grants, and update policy are governed by
the general
[Configuration-System Reform](./Configuration-System-Reform.milestones.org)
mechanism rather than a bespoke DB-config subsystem of their own:

- **CFG1** (unified layer model + universal pins) supplies the precedence lattice
  the `extras.<name>.enabled` / `extras.<name>.options.<key>` / grant / update
  policy keys merge through, and the pins that enforce their ceilings.
- **CFG3** (`config_fragments` table, store, fragments, injection) supplies the
  `extras` named fragment and its storage/injection at the `org` | `team` |
  `workspace` | `repo` scopes.
- **CFG7** (file references + virtual files) supplies the `ah-lib://` / `ah-db://`
  file-reference schemes that Extras' file-valued fields use.

Extras therefore owns exactly ONE named fragment (`extras`) and no bespoke
configuration tables; enablement, options, grants, update policy, and
disabled/remediation state ride the general engine. Pending-update delivery and
per-user suppression reuse Notification Routing's generic notification and
suppression records rather than an Extras-only inbox table.

## Configuration-Backed Enablement

Extras owns a named **`extras` config fragment**. Enablement, per-extra options,
capability grants, update policy, **and** the admin disabled/remediation state
live in the reform's
`config_fragments` table as the `extras` fragment at each scope
(`org` | `team` | `workspace` | `repo`), keyed by
`(org_id, scope, scope_key, fragment_name = "extras")` — NOT in bespoke
tables. The stored `document` holds the per-extra keys:

- **Enablement:** `extras.<name>.enabled = true | false`.
- **Options:** `extras.<name>.options.<key> = <value>`.
- **Capability grants:**
  `extras.<name>.plugins.<part-type>.<part-id>.grants = [<canonical grant>…]`.
- **Update policy:** `extras.<name>.update-policy = <policy>` plus optional
  `extras.<name>.plugins.<part-type>.<part-id>.update-policy = <policy>`.
- **Disabled state:** `extras.<name>.disabled = true` with
  `extras.<name>.disabled-reason` and the remediation keys
  `extras.<name>.remediation` (an inline message string) /
  `extras.<name>.remediation-file` (a file reference) — the
  admin-set state that an offered Extra was removed (see
  [Removal → Disabled State](#removal--disabled-state--remediation)). This is
  configuration too: an admin's removal is a configuration act that drives the
  server's in-memory state and thus the end-user surface, and modeling it as
  fragment keys gives it pins and `--explain` visibility for free.

The fragment's `enforced` pins array governs every security-critical enablement,
grant, and update-policy
dimension (see [Grants via Pins](#grants-via-pins-security-critical-enablement)).
Because the keys are **per-extra** and namespace-disjoint, the effective default
set is the UNION of every scope's enabled Extras **by construction** under the
general merge — different scopes enabling different Extras simply accumulate, and
a conflict on the same Extra resolves by layer precedence (a database repo
`extras` fragment above the in-tree repo scope, etc.), with the reform's
database-repo-vs-in-tree conflict surfaced as a warning. There is no bespoke
union-of-three pass and no "database authoritative when present" reconciliation:
the general merge engine and the reform's conflict warning subsume both.

### Grants via Pins (security-critical enablement)

Capability-bearing Extras may carry code execution, network egress, secret
access, or response mutation, so enablement, grants, and advance update consent
remain **security-critical**. What was formerly a bespoke monotonic floor for
privileged Extras is now the reform's generalized **pins**
([Configuration → Non-overridable pins](./Configuration.md#non-overridable-pins-generalized)):

- A org/team admin **mandates** an Extra by pinning
  `extras.<name>.enabled = true`, or **forbids** it by pinning
  `extras.<name>.enabled = false`, via the org/team `extras` fragment's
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
rehydrated on boot — is replaced by the resolved `extras.<name>.enabled` keys. On
host reload the enablement file is **regenerated from the resolved configuration**
(the merged `extras` fragment across scopes): configuration is the source of
truth, the file is a read-only cache the supervised host consumes, and enablement
therefore **survives restart**. A pure `[[ui_plugins]]`-only Extra enables through
the same `extras.<name>.enabled` key, so one enablement model serves both
agent-affecting and UI-surface Extras.

## Enablement Resolution

The effective Extra set for a task is a resolution over the merged configuration,
the per-task/per-role overrides, and the operational disabled-state:

1. **Base set = the merged `extras.<name>.enabled = true` keys.** The general
   merge engine combines the `extras` fragment across every scope
   (`org` | `team` | `workspace` | `repo`) with the config-file layers; the
   set of Extras whose merged `extras.<name>.enabled` is `true` is the base
   default set. Because the keys are per-extra and disjoint, this is the union of
   all scopes' enabled Extras by construction — no bespoke union pass. Pins on
   `extras.<name>.enabled` are honored here (a pinned `false` cannot be
   re-enabled by a higher layer; a pinned `true` cannot be removed).
2. **Per-task and per-role overrides.** `--with` / `--without` (and their
   REST/role equivalents) apply on top of the merged base, `--without` beating a
   simultaneous `--with`, exactly as the `manager.auto-answer` pattern resolves
   after merge.
3. **Clamped by the entitlement gate + disabled-state.** The base-plus-overrides
   set is then clamped by (a) the **paid-SKU entitlement** gate (EX9), and (b) the
   **disabled-state**: an Extra whose merged `extras.<name>.disabled` key is `true`
   is excluded and surfaced with its remediation (`extras.<name>.remediation-file`
   markdown when set, else the inline `extras.<name>.remediation` string). Both are read
   from the same merged configuration — the disabled marker is a fragment key like
   any other. Grant enforcement itself is not a post-merge clamp any more — it is
   the pins applied _during_ the merge in step 1.

Where an Extra resolves depends on its classification:

- **`affects_sessions = true`** Extras resolve **per-task and per-role**
  (they change what an agent session can do).
- **`[[ui_plugins]]`-only (`affects_sessions = false`)** Extras resolve
  **per-`(org, workspace)`** and are **always-on** for that workspace's
  surfaces — never per-task or per-role, because a workspace UI surface has
  no task to attach to.

`affects_sessions` is **manifest-derived** (see The Extra Model), not a
configuration key.

### Disabled State & Remediation (config keys)

The disabled/remediation state is **configuration**, not a bespoke table: an
admin's removal of an offered Extra is a configuration act, and the resulting
state drives the server's in-memory behavior and the end-user surface — exactly
what configuration does. It lives in the `extras` fragment as per-extra keys,
written at the scope the admin manages (typically org/team):

- `extras.<name>.disabled = true` — the admin disabled marker.
- `extras.<name>.disabled-reason` — why (e.g. "removed from the offered catalog").
- `extras.<name>.remediation` — an inline remediation **message string** (a short
  admin message, e.g. "install the replacement Extra from `<URL>`").
- `extras.<name>.remediation-file` — a **file reference** the admin may set instead
  of (or in addition to) the inline string: an `ah-db://$org|$team/<name>` virtual
  file, an `ah-lib://<path>` asset, or a plain repo-relative path (the admin's
  choice of source, per the reform's
  [file-reference model](./Configuration.md#file-references-and-virtual-files)).
  When `remediation-file` is set the consumer renders that file's markdown content;
  otherwise it renders the inline `extras.<name>.remediation` string. Both may be
  set — the file is the richer form, the string a fallback/summary.

- **Pinned by the admin (fail-safe).** Removal **pins** `extras.<name>.disabled`
  in the org/team fragment's `enforced` array, so no higher-precedence layer
  (a workspace/repo fragment, a repo config file, or a per-task `--with`) can
  resurrect a removed Extra. The pin is the fail-safe: a disabled Extra stays out
  until the admin clears it.
- The resolver excludes any Extra whose merged `extras.<name>.disabled` is `true`
  and surfaces its remediation — the `extras.<name>.remediation-file` markdown when
  set, else the inline `extras.<name>.remediation` string (Enablement Resolution step 3b);
  see [Removal → Disabled State & Remediation](#removal--disabled-state--remediation).
- **Explainability for free.** Because the disabled marker is a fragment key,
  `ah config extras.<name>.disabled --explain` reports the owning `extras`
  fragment and pin state — no bespoke inspection path.
- The `[[options]]` **schema-driven form** stays extras-specific UI, but only the
  stored VALUES are configuration keys (`extras.<name>.options.<key>`).

## Options & Schema-Driven Dialogs

The `[[options]]` schema drives the first **schema-driven form** in the
product. Each option declares `key`, `type` (`string` | `bool` | `int` |
`enum` | `secret-ref`), `label`, `description`, `default`, `enum` (for the
enum type), and `required`. Option **values** are user-settable and stored as
`extras.<name>.options.<key>` keys in the `extras` config fragment at the chosen
scope, and interpolated into skills and MCP servers via `${options.<key>}`. The
schema itself (the FORM) stays extras-specific UI; only the stored VALUES are
configuration keys.

The schema renders into two dialogs:

- **The general settings dialog** — a per-extra options editor with a
  **scope picker** (`org` / `team` / `workspace` / `repo`), writing the
  `extras.<name>.options.<key>` keys into the `extras` fragment at that scope.
- **The launch-options dialog** — per-task option overrides for
  session-affecting Extras, layered over the resolved scope options for
  that one task.

Surfaces:

- **CLI** — `ah extras options <name> --set key=value [--scope
org|team|workspace|repo]` writes the `extras.<name>.options.<key>` keys;
  per-task `--with <name>:key=value` overrides at launch. `ah config
  <key> --explain` surfaces the owning `extras` fragment and any pins for these
  keys.
- **REST** — `ExtrasRequest` extends so `with` carries a structured
  `{name, version?, options?}` rather than a bare name; the management
  endpoints edit the `extras` fragment keys and scope.
- **TUI** — mirrors the settings and launch dialogs.

A `secret-ref` option resolves through the **vault** to a sealed credential
rather than a plaintext value, so an option can name a secret without ever
carrying it in configuration. Secrets are excluded from the reform's virtual
files by design — the vault, not the `ah-db://` / `ah-lib://` file-reference
store, is the only source for secret material.

## Per-Role & Sub-Agent Extras

A **role** carries its own Extra set, unioned with (and overridable
against) the task's session-affecting Extras. A role is either a review
role or a session sub-agent (planning / implementation / reviewer / …).
Only `affects_sessions = true` Extras are eligible per-role — a
workspace-surface-only Extra has no role to attach to.

- **Review roles.** `[[review_agents]]` in `.agents/config.toml` gains an
  `extras` / `with` / `without` field, so a reviewer runs with its own
  Extras in addition to prompt + model + blocking + trigger (today
  reviewers carry no Extras).
- **Session-loop roles.** A general per-role Extras config attaches an
  Extra set to each session-loop role.
- **Launch wiring.** The CLI and REST carry per-role Extra selection at
  launch; each role's effective set is `UNION(task session-affecting set,
role set)` with the role's `without` removing from that union.

## Per-Agent Translation

At launch the translator materializes the effective Extra set into each
agent's native surfaces, hooking the existing `<agent>-setup` bootstrap
and `ah-lib`/`.agents` delivery:

| Piece      | Claude Code                      | Cursor             | Goose                     | Codex         |
| ---------- | -------------------------------- | ------------------ | ------------------------- | ------------- |
| Skill      | `.claude/skills/<name>/SKILL.md` | (n/a)              | (n/a)                     | (n/a)         |
| MCP        | `.mcp.json` entry                | `.cursor/mcp.json` | `--with-remote-extension` | `config.toml` |
| Plugin     | plugin install                   | extension          | `--with-extension`        | —             |
| Credential | env/keychain per `inject_as`     | env/keychain       | env/keychain              | env/keychain  |

The translator queries the [Agent-Capability-Model](./Agent-Capability-Model.md)
(`supports_skills()`, MCP/plugin facets) to decide feasibility; an agent
that cannot host a piece yields an honest _unsupported_ result, surfaced
to the user, never a silent no-op.

## Extras Marketplace

The AH website gains an **Extras Marketplace** to publish, browse, and
install Extras. Design borrows the deferred adapter-marketplace framing
(distribution, signing, capability auditing, dispute resolution) and:

- **OSS vs Commercial.** The marketplace **framework** — browse/search,
  Extra detail, install + enable/disable of free & OSS Extras, the
  schema-driven options editor, the per-scope default editors, the launch
  toggle, the disabled card, and self-hosted-admin catalog management — is
  **OSS-available** in the WebUI (single-tenant tenant-zero). Only the
  **paid-Extra purchase/entitlement flow** and the **multi-tenant admin**
  (managing enablement/options/defaults and offered catalogs for orgs
  other than the local one) are **commercial-gated**. The definitive WebUI
  surface, endpoint, and gating spec is
  [Extras-Marketplace-WebUI.md](./Extras-Marketplace-WebUI.md).

- **Publishing an Extra outward is gated by `publication.approve`**
  ([Organizational-Context](./Organizational-Context.md)); org-internal
  Extras live in the versioned `.ah/org/` set.
- **Trust:** signed, versioned, content-addressed; the manifest's
  declared capabilities (which MCP servers, which credential scopes,
  which network egress) are the **audit surface**; third-party Extras run
  under the sandbox posture of
  [Inbound-Agent-Policies](./Inbound-Agent-Policies.md).
- **Paid Extras** (if any) entitle through the platform versioned price
  catalog (`platform/specs/Platform-Commercial.md`). A paid Extra declares
  `[pricing] sku`; the CLIENT-SIDE entitlement gate (EX9) consults an
  injectable `EntitlementSource` at launch and refuses an unentitled SKU
  fail-closed. The platform SKU catalog + per-SKU entitlement endpoint is the
  server side, tracked as PM1 (cross-repo `platform/`).

### Immutable verified payload boundary

An artifact consists only of `extra.toml`, every declared skill and readme,
the complete trees of declared UI plugins (including code, assets, and empty
directories), and Active Proxy nested manifests plus every referenced executable,
resource and compatibility fixture. Unrelated root files are not published. The loader, publisher,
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
a readme, UI tree or Active Proxy part use the complete-payload v2 domain and sign all captured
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
`AH/extra/publish/v2`. The signed message is that ASCII domain followed by the
four fields `(publisher_account, name, version, content_hash)`, in that order.
Each field is its UTF-8 byte length as an unsigned 64-bit big-endian integer,
followed by the exact UTF-8 bytes. The signing scheme is independent of the
payload hash's v1/v2 framing: even a skill-only bundle with a legacy content
address receives a new account-authenticated signature when published today.

`publisher.toml` declares `signature_scheme = "AH/extra/publish/v2"`. Verification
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
`AH/extra/publish/v1` domain and the length-framed three-field tuple
`(name, version, content_hash)`. A missing scheme selector means this historical
format only; an explicit `AH/extra/publish/v1` selector also selects it. Genuine
legacy signatures still verify and stage the captured bytes, and their sidecar
identity fields retain the old advisory-only lookup behavior. They authenticate
the key and tuple, **not the account label**. `VerifiedArtifact::publisher_id()`
therefore remains a registry-selected label. The separate
`authenticated_publisher_id()` accessor returns an account only for verified v2
evidence, and returns `None` for v1 even when its key is also used by v2
publishers. Legacy evidence cannot be promoted to account-bound capability
consent. Historical UI artifacts with incomplete payload coverage remain
rejected regardless of the signature scheme.

Both Extra schemes use strict Ed25519 verification, deliberately rejecting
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
registry** directory (`--marketplace <DIR>` / `AH_EXTRAS_MARKETPLACE`) and
an admin-managed server **offered set** (the subset an admin chooses to
surface). "Adding a Marketplace item" means either publishing a signed
Extra into the registry directory or adding it to the offered set;
"removing" is the inverse.

Refreshing the catalog is **one subsystem of the general, admin-gated
server-configuration reload** — it is not a marketplace-specific RPC. The
general reload is **`POST /api/v1/config/reload`** (CLI `ah config reload
[--subsystem marketplace]`), specified in
[API.md → Config Reload](./REST-Service/API.md) and
[CLI.md → `ah config reload`](./CLI.md). It re-reads server configuration
**without a server restart** and reports **per-subsystem effects**. The
**`marketplace` subsystem's contribution** re-scans the signed registry and
re-reads the offered set and returns the new catalog plus a **diff**
(`added` / `removed`). An admin therefore changes what the Marketplace
offers live: publish (or unpublish) in the registry directory, or edit the
offered set, then reload. A `removed` entry drives the removal → disabled
flow below (its transitions are reported in the same reload result).

## Removal → Disabled State & Remediation

Removing an offered Extra never silently breaks a session in progress. Disabled
state is **configuration** — an admin's removal is a configuration act that drives
the server's in-memory state and the end-user surface — so it lives in the
`extras` fragment as the `extras.<name>.disabled` / `extras.<name>.disabled-reason`
/ `extras.<name>.remediation` / `extras.<name>.remediation-file` keys (see Enablement Resolution → Disabled State),
NOT in a bespoke table. When an admin removes an Extra that orgs or workspaces
have enabled, the org/team fragment gets **`extras.<name>.disabled = true`
(pinned)** — the enabling `extras.<name>.enabled` key is left untouched; the pinned
disabled marker shadows it:

- The admin may attach **remediation** at removal time as two keys: an inline
  message string in `extras.<name>.remediation` (for example, "navigate to `<URL>`
  to install the replacement Extra"), and/or a file reference in
  `extras.<name>.remediation-file` pointing at an `ah-db://$org|$team/<name>`
  virtual file, an `ah-lib://<path>` asset, or a repo-relative path for richer
  long-form markdown — set alongside `extras.<name>.disabled-reason`. When
  `remediation-file` is set the consumer renders that file's markdown; otherwise it
  renders the inline `remediation` string; both may be set (the file the richer
  form, the string a fallback). This complements the author-side `superseded_by`
  hint on the manifest.
- **Fail-safe rendering.** A disabled `affects_sessions = true` Extra is
  **not injected** into any session — the resolver excludes it (Enablement
  Resolution step 3b), and the pin keeps any higher layer from re-enabling it. A
  disabled `[[ui_plugins]]` Extra renders a **disabled card** showing the
  remediation markdown (the `remediation-file` content, else the inline
  `remediation` string) instead of its live surface, so the user sees what to do
  rather than a broken panel.
- **State machine.** `enabled → disabled(reason, remediation) →
{re-enabled on re-add | cleared on explicit removal}`. Re-adding the Extra clears
  the `extras.<name>.disabled` key (and its pin), so `extras.<name>.enabled`
  resumes governing enablement; an explicit, deliberate removal clears both the
  disabled keys and the enabling key. The UI surfaces the disabled state as a
  badge / card so it is never invisible.
- **`affects_sessions`** stays manifest-derived, not a configuration key.

## CLI / GUI Surface

- `ah extras list | info <name> | add <name> [--from <path>] |
remove <name> | install <name>[@version] | publish` — manage the
  declared/default set. `add` / `remove` write the `extras.<name>.enabled` key
  in the `extras` fragment at the chosen scope. `--from <path>` adds an Extra
  from a local file/directory (the primitive the Marketplace install reduces to).
- `ah extras options <name> --set key=value [--scope
org|team|workspace|repo]` — write the `extras.<name>.options.<key>` keys into
  the `extras` fragment at a scope.
- `ah <agent> --with <extra>[:key=value] --without <extra>` and
  `ah agent start --with … --without …` — per-task overrides (and per-task
  option values) at launch.
- The GUI/web surface exposes the same, plus Marketplace browse/install,
  the schema-driven options editor with its scope picker, and the disabled
  card + remediation surfacing.

## Testing Strategy

Per [Designing-Automated-Tests](../../docs/contributors/Designing-Automated-Tests.md):
land tests at the lowest meaningful layer, add non-negotiable
higher-layer coverage, and stay deterministic by mocking **only the
LLM** — everything else (CLI, launch, materialization, credential
injection, the agent binary, its tools/MCP) runs for real.

- **Lowest layer** — unit tests for the manifest parser/validator, the
  effective-set resolver, the `load_extra(path)` add-from-file primitive,
  the per-extra-key merge + pin-governed resolution, and each per-agent
  translator's materialization output, in `crates/ah-cli` /
  `crates/ah-agents`.
- **Higher layer** — real agents driven through the **LLM API Proxy**
  (scripted LLM responses) in the
  `tests/e2e-tests/acp-client-runs-scenario/` harness, in an isolated
  `AH_HOME` temp dir against a test vault, **matrixed across agents**.
  The flagship asserts an Extra resolves, its per-agent artifacts
  materialize, its credential is injected into the session sandbox
  (never into the repo tree), and — the load-bearing proof — the agent
  **surfaces the Extra to the model**: the proxy-captured LLM request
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

Adding an Extra from a **local file/directory** is the first-class
primitive; the Marketplace install reduces to fetch → verify →
add-from-file, so both share the one integration-tested path.

## Executors

Agents run on **executors**, so an Extra must be live _there_, not only on
the client. Both halves reuse existing machinery: credentials ride the
**cross-executor vault sync** (the vault is already "available to every
agent session on every executor" —
[Platform-Login-and-Credential-Sync](./Platform-Login-and-Credential-Sync.md)),
and the Extra's payload (skill/MCP/plugin definitions) is delivered to and
materialized **on the executor** as part of launch. Injection therefore
happens on the executor, for the session lifetime, and is never persisted
in the repo.

### Network egress for third-party Extras

A third-party Extra that declares `http`/`sse` MCP servers needs those hosts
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
  the Extra's declared MCP-host allowlist (exact + `*.suffix` wildcard /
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

The base allowlist that seeds this resolver is NOT only the Extra-declared MCP
hosts: whenever the egress firewall is active it **always also includes the
agent's own LLM endpoint host** (the `--llm-api`/proxy URL when set, otherwise the
agent's provider endpoint — `api.anthropic.com`, `api.openai.com`, ...). Without
it the deny-by-default ruleset would block the agent's own model traffic and the
sandboxed agent could not function. This is minimal — only the LLM endpoint is
always-allowed; every other host still requires an Extra declaration or a runtime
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
entirely off (deny-by-default, never open). First-party / no-Extras sessions are
unchanged. **macOS** has no per-host egress primitive (SBPL `network-outbound` is
IP-literal, no SNI), so the macOS launch path keeps the coarse clamp for any
restricted posture rather than faking per-host enforcement.

The enforcement is layered into tiers of increasing strength: **(1)** static-IP
allowlist (resolve declared hosts once at launch — the EX8 interim, superseded);
**(2)** DNS-informed dynamic allowlist (the mechanism above — EX8b, current);
**(3)** a transparent **SNI-inspecting proxy** in the netns (the full brokered-
egress tier — [Sandbox-Profiles](./Sandbox-Profiles.md), follow-up). The honest
residual of tier 2 is that DNS-based filtering authorizes _IPs_ keyed on the
_name the guest asked for_; it does not verify the TLS **SNI** actually sent, so
domain-fronting, a shared-CDN edge IP reused by an unintended origin (the
shared-IP class), or a guest that does its own **DoH/DoT** resolution can still
reach an origin the allowlist did not intend. Tier 3 (SNI inspection in the
netns) closes that gap and is the ultimate hardening step.

## Cross-References

- [Extras.milestones.org](./Extras.milestones.org) — the implementation plan (EX0–EX17; the EX10–EX17 corrective series renders this unified model).
- [Extras-Marketplace-WebUI.md](./Extras-Marketplace-WebUI.md) — the definitive WebUI Marketplace surface spec (screens, endpoints, schema-driven forms, and the OSS/commercial gating boundary).
- [Plugin-Framework.md](./Plugin-Framework.md) — the UI plugins folded into `[[ui_plugins]]`; its per-`(org, plugin)` enablement is replaced by the `extras.<name>.enabled` keys here.
- [Credentials-Management.md](./Credentials-Management.md), [Platform-Login-and-Credential-Sync.md](./Platform-Login-and-Credential-Sync.md) — the vault this reuses.
- [Configuration.md](./Configuration.md) — the layered config engine, the `extras` fragment, universal pins, and the file-reference schemes this rides.
- [Configuration-System-Reform.milestones.org](./Configuration-System-Reform.milestones.org) — the general mechanism (CFG1 layer model + pins, CFG3 `config_fragments`, CFG7 file references) Extras enablement/options depend on.
- [Agent-Capability-Model.md](./Agent-Capability-Model.md) — consumed for per-agent feasibility.
- [Organizational-Context.md](./Organizational-Context.md) — `publication.approve` gate.
- [Inbound-Agent-Policies.md](./Inbound-Agent-Policies.md) — sandbox posture for third-party Extras.

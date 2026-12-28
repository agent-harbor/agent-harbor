# Enabled Practices

<!-- cspell:words fixpoint -->

> **Status:** ☐ Proposed practices delivered as Extensions. ✓ The practice
> model's extension points in manifests and enablement are implemented
> (milestone EP1: categories, slots, `depends_on`/`conflicts`, the final
> enablement step, `duration` options, built-in Extensions,
> `ah extensions enable|disable` and `list --category`). ✓ Prompt assembly
> is implemented (milestone EP2: base-prompt keys, `[[prompt_fragments]]`,
> prompt programs, one assembly function and per-session snapshots on every
> launch path: the CLI launchers, `ah acp client`, the open server's spawn
> paths and sessions placed on an organization's executors, assembled when
> they are placed; resumes and continuations of archived sessions on enrolled
> executors reuse the snapshot; admin `ah-db://` fragments on server sessions
> and on local launches with no server configured). ✓ The standard practice
> content is implemented (milestone EP3: the default-enabled
> `spec-driven-development`, which carries the spec-driven guidance the base
> and role prompts held before, and the opt-in `feature-branches`,
> `agents-branch-workflow` and `reprobuild`, with the pinned branching-policy
> snapshot their agreement test reads; the promotion schedule is planned in
> EP9). The other consuming subsystems below are not implemented.

## Overview

An enabled practice is a development convention a user opts into: spec-driven
development, a branching model, a build tool, a persistent Spec Index. Turning
one on changes how Agent Harbor works for that scope — the instructions its agents
receive, the schedules the server runs, the defaults its workflow commands use.

**A practice is an [Extension](Extensions.md).** There is no separate practices
configuration namespace, resolver, or lifecycle. A practice is an Extension whose
manifest declares `categories = ["practice"]`; it is enabled with
`extensions.<name>.enabled`, parameterised with its typed `[[options]]`, governed
by the same scopes, pins, entitlement, disabled state and `--explain` origins as
every other Extension, and installed, signed and updated the same way.

What this spec adds is therefore not a mechanism but a set of **extension points**
— the surfaces a practice modifies — plus the standard practices Agent Harbor
ships and the user experience for finding and configuring them. The extension
points are specified in
[Extensions → Planned Changes: Practice Extension Points](Extensions.md#planned-changes-practice-extension-points);
this spec defines how Agent Harbor's subsystems consume them.

Practices are distinct from skills (a capability the agent may invoke) and from
general Extensions (any bundle). The `practice` category is a discoverability and
presentation label; it grants no additional authority.

## Goals [status:proposed]

- Let a user see the available practices in one place, enable or disable each per
  scope, and set its parameters, in the WebUI, the TUI, and the CLI.
- Deliver every practice through the Extension model, so practices need no
  second configuration system and third parties can publish their own.
- Assemble each session's prompts from the base prompt, the role prompt, and the
  prompt contributions of the session's enabled Extensions, deterministically.
- Let practices own scheduled tasks and persistent agents that are created when
  the practice is enabled and reliably retired however it becomes disabled.
- Ship a standard set: spec-driven development, feature branches, the agents
  branch workflow (with automatic `agents` → `dev` promotion), reprobuild, and
  the Spec Index agent. (The workspace Coordinator was in this set; it is
  superseded by the [fleet manager](Manager-Agent.md#the-fleet-manager).)
- Make `ah repo init` populate practice selections through the same model.

## User Experience

### The Practices view

The WebUI settings page and the TUI settings dialog each gain a **Practices**
view. It lists installed Extensions whose manifest declares the `practice`
category — the built-in set and any third-party practice — with:

- the title, one-line description, and rendered `readme`;
- an enable toggle per writable scope (user, workspace, repository), showing the
  effective value and the scope it came from, and refusing to toggle a pinned key
  with the pinning scope named, exactly as `ah config --explain` reports it;
- the practice's options as the schema-driven form already specified in
  [Extensions → Options & Schema-Driven Dialogs](Extensions.md#options--schema-driven-dialogs);
- the slot it fills (for example "Branching model") and, for an exclusive slot,
  the practice currently filling it;
- a **preview** of what enabling it contributes: the prompt text it adds (rendered
  for the current role and tier) and the schedules and persistent agents it would
  own.

The view is a filtered presentation of the ordinary Extensions settings, not a
separate store. The same Extension remains visible in the general Extensions list.
The CLI equivalent is `ah extensions list --category practice`, the
`ah extensions enable|disable` commands that write one scope's enablement key, and
the existing `ah extensions options` command. `list --category`, `enable` and
`disable` are implemented (EP1) and write the configuration files (user,
repository, repository-user); the view itself and its database-scope toggles
are planned (EP4). See
[CLI → Extensions → Planned Changes: Enabled Practices](CLI/extensions.md#planned-changes-enabled-practices).

### Where the WebUI writes

The WebUI writes the database-backed workspace and repository configuration
scopes. The configuration engine merges any database layer it is given at that
layer's precedence position. A session's configuration resolution selects its
workspace's layer (by the workspace identity the task names) and its
repository's layer (by the catalog repository its task runs in, recorded on the
session), and the client merges an enrolled workspace's layer
([Configuration → Configuration Layers and Precedence](Configuration.md#configuration-layers-and-precedence)). The WebUI
never edits a repository's committed `.agents/config.toml`; that file is written by
`ah repo init` and by people, and is reviewed like other source. The TUI settings
dialog continues to write the file scopes it already supports (user, project,
repo-user). A database scope and a file scope that disagree resolve through the
normal precedence and are explained by origin.

### Exclusive choices

Some practices are alternatives — a repository has one branching model. They
declare the same exclusive **slot** (`provides = ["branching-model"]`).
Enabling a second provider of an exclusive slot in a scope where another is
already effective is a configuration conflict, reported at enablement resolution
and before any session launch; the Practices view offers to switch rather than
add. A switch writes `enabled = true` for the new provider and `enabled = false`
for the displaced provider at the same scope, in one write, so the displaced
provider stays off there even when a lower-precedence scope or its built-in default
enables it. A switch that needs a key pinned by a more foundational scope is
refused with the pinning scope named. No provider for a slot is valid and means
"no practice of this kind".

## How Subsystems Consume Practices

### Prompt assembly

✓ Implemented (EP2). The assembly function is
`ah_prompt_assembly::assemble` (`crates/ah-prompt-assembly`), shared by the CLI
launchers and the REST server's task executor and hosted dispatch. The CLI assembles every
launch from its own configuration, once per launch: the refusal check before
any side effect, the delivered prompt and an empty start's first follow-up
read that one assembly, and a relaunch of the same launch (the delegated
cgroup scope, the branch view) receives it rather than assembling again. A
`--role` launch is assembled for its role. A launch without `--role` is
delivered the base prompt too
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) ANC-AREQ4):
its system text is the base prompt of its tier and the `target = "base"`
fragments of the task's Extension set that name no role, its task turn the
`target = "task"` fragments that name none; it has no role prompt and no
`target = "role"` fragment, its mode is `prompts.system-prompt-mode` (else
`auto`), and its snapshot records an empty role. The
server assembles every session whose labels name a role the registry knows
(`sdk.role`, else `role`) and hands the launcher the snapshot through the
internal `--prompt-snapshot` flag, which delivers it verbatim. A session with
no role, an execution session and a role without a prompt (the SDK's
`coordinator` and `synthesizer`) get no server-assembled snapshot; an agent
the server starts for one through `ah agent start` is given the no-role
prompt that launcher assembles from its own configuration. Snapshots are
recorded in `session_prompt_snapshots` (one row per session, written once). A
sub-session inherits from the first session in its `parent_session_ids` that
recorded a snapshot, including the parent's per-task option selections, its
task request's per-role selections and the virtual files it read; a
sub-session with no such parent assembles from its own configuration. A REST
task request's per-role selection (`extensions.roles.<role>.with/without`) shapes
that role's prompt as it shapes the role's materialized Extensions, its
options layered over the task's.

A session the server places on an organization's executor (a hosted
deployment's sessions, and a single-user hub's sessions that name an enrolled
executor) is assembled the same way when the server places it, from the
request that creates it (a task request's per-role selections included), and
its snapshot is recorded in the transaction that places it; every dispatch,
including one recovered after a restart, sends that recorded snapshot in the
executor command (`ExecuteAgent`'s `prompt_snapshot`) and assembles nothing.
The executor delivers it unchanged, as `--prompt-snapshot` does. Such a
session is placed only on an executor that advertises
`sessions.prompt_snapshot`, because one built before the field would run the
agent without its instructions
([Hosted-Tenant-Isolation.md → Assembled prompts](Hosted-Tenant-Isolation.md#assembled-prompts)).
On hosted PostgreSQL `session_prompt_snapshots` is a request-signed tenant
relation.

A resumed session reuses its snapshot on every resume path. The server's own
executor re-applies a session's recorded snapshot when it resumes it. The
continuation of an archived session that a hub places on an enrolled executor
([Fleet-Session-Archive.md §5](Fleet-Session-Archive.md)) records its source's
snapshot byte for byte, as a fork does, and its `ResumeAgent` carries it; the
executor applies the system text again on the agent's own system-prompt
channel, which the resumed transcript does not hold, while what rode the
source's first user turn (the task fragments, and the system text of an agent
without such a channel) is in the transcript already. Such a continuation is
placed only on an executor that advertises `sessions.prompt_snapshot`. A
native session resumed in place on an executor (FSA7b) is one Agent Harbor
never recorded, so it has no snapshot: Agent Harbor adds no prompt to it, and
the resumed run has only what the agent's own resume restores from its store.

`ah acp client` takes the snapshot like every launcher, and assembles a
`--role` launch itself. An external ACP agent has no system-prompt channel, so
its delivery is `assembly`: the system text, then the task fragments, in front
of the first user turn; a server session whose agent is an ACP launch command
is assembled for that delivery.

An admin `ah-db://` fragment is read from the virtual-files store at the
session's scope. The server's spawn paths read it from the organization's
`config_files`. A local CLI launch with no server configured runs in the local
deployment, whose organization is tenant zero and whose database this
machine's server shares, and reads the file there (`$org` is that
organization; `$workspace` the enrolled workspace of the launch's DB workspace
layer; the launch has no team or catalog repository). A local launch configured
to use a remote server (`AH_REMOTE_SERVER`, a configured `remote-server`,
`AH_API_BASE_URL`) cannot read that server's virtual files and refuses the
fragment, naming `--server`, the route through which that server assembles
the prompt.

A launch that is a _sub-session launch_ (launched by another agent session)
additionally receives the sub-session reporting fragment; which launches qualify
and what it says are owned by [Sub-Session-Reporting.md](Sub-Session-Reporting.md).
Every launch whose session a notification reader reaches also receives the
notification section of its delivery tier, a launch-time fragment like that
one and, like it, not part of the snapshot; which section and where it goes are
owned by
[Agent-Notification-Channel.md § "The session prompt's notification section"](Agent-Notification-Channel.md#the-session-prompts-notification-section).

All launch paths that give an agent Agent Harbor instructions — `ah agent
start` with or without `--role`, the `ah <agent>`, `ah acp client` and `ah session new` launchers, SDK
and workflow spawns (including sub-sessions a session spawns for itself,
wherever they are placed), and review agents — use one assembly function:

1. Resolve and validate the effective configuration, including the session's
   resolved Extension set (task set ∪ role set, minus the role's `without`, per
   [Extensions → Per-Role & Sub-Agent Extensions](Extensions.md#per-role--sub-agent-extensions)).
2. Load the base prompt of the delivery tier (`prompts.base-lite-prompt` or
   `prompts.base-full-prompt`, planned in
   [Configuration → Planned Changes: Enabled Practices](Configuration.md#planned-changes-enabled-practices))
   and the role prompt (`prompts.roles.<role>.<tier>-prompt`, then
   `prompts.<tier>-prompt`, then the built-in; a launch without a role has
   none) through the existing ah-lib
   replacement and overlay resolution, expanding
   [include markers](Configuration.md#shared-fragments-in-role-prompts) in both.
3. Add the `[[prompt_fragments]]` contributed by the resolved Extensions for
   this role and tier, ordered within each target by declared `order` with the
   Extension name and fragment id as tie-breakers. The system text is the base
   prompt, then the `target = "base"` fragments, then the role prompt, then the
   `target = "role"` fragments. `target = "task"` fragments go into the task
   turn.
4. Keep dynamic task context — milestone status, diffs, progress — in the task
   turn, never in the reusable system prefix. The system text is a function of
   the resolved configuration, the Extension set and the asset versions only; the
   assembly function receives no task input for it, so two sessions with the same
   role, tier and resolved configuration get a byte-identical system prefix
   whatever their tasks.

A fragment is either a file or a **prompt program**. A prompt program follows the
[workflow-command](Workflows.md) contract (stdout becomes prompt text), with
two additions: it receives the resolved configuration relevant to its Extension
(its options and the active slot providers) as JSON on stdin, and it is resolved
through the ah-lib overlay chain rather than `PATH`. Its output must be a pure
function of that input and the asset versions: no clocks, no repository state, no
network. This is a correctness requirement, not a style preference — a forked
session reuses its parent's prompt cache only if the system prefix is
byte-identical (see [Persistent Agents → How a fork is made](Persistent-Agents.md#how-a-fork-is-made)).
The runner gives the program no input that could vary between runs: it starts in
an empty temporary working directory, with an environment of only `PATH` (the
ah-lib runtime's: the `PATH` of the Agent Harbor process that assembles the
prompt, so a `#!/usr/bin/env node` program finds its interpreter),
`LANG=C.UTF-8` and `TZ=UTC`, and no repository, session or credential
variables. A program that does not finish within 30 seconds — counting until
everything it started has released its output — is killed together with its
process group and fails assembly. A `program`-form fragment is code the launching host runs, so
it makes its Extension privileged under the monotonic policy floor
([Extensions → Capability-bearing parts and grants](Extensions.md#capability-bearing-parts-and-grants)). A program that reads the clock or the network itself
still violates the contract; the runner cannot prevent that, so built-in
practices are tested for byte-identical output across runs.

Assembly happens once per session, at creation. The session records the expanded
prompt text (or a content-addressed reference to it), the resolved Extension set
with versions, and the configuration origins, so the instructions can be explained
and reproduced. A resumed or forked session reuses that snapshot; enabling or
disabling a practice affects sessions created afterwards. A **sub-session** — a
session another session spawns, such as an SDK sub-session or a reviewer —
inherits its parent's configuration snapshot, task Extension set and Extension
versions. It resolves its own role's Extension set from that snapshot by the
per-role rules above and assembles its own role's prompt, so a practice disabled
after the parent started still reaches the parent's sub-sessions. A fork has the
parent's role and reuses the parent's expanded prompt byte for byte.

**Delegated agents are not a launch path for practices.** A
[Delegated Agent Layer](Delegated-Agent-Layer.md) session runs the locked,
host-chosen system-prompt template with the workspace's `AGENTS.md` appended as
policy (see its Prompt-isolation conventions). It receives no base prompt, role
prompt or `[[prompt_fragments]]`: practices are development conventions for
Agent Harbor's own coding sessions, and an Extension contribution inside that
security envelope would let an Extension change a host-enforced template.

Platform security boundaries, configuration pins, and workflow protocol rules
stay in the mandatory base prompt and cannot be removed by any Extension.
Workflow protocol rules include the milestone closure gate: completion goes
through `ah milestone check` and `ah milestone complete`, and `:status:` is never
edited by hand. Every launch path that runs `ah implement` or the milestone loop
depends on that rule, whichever practices are enabled. Fragments only add text
after the base prompt; none replaces or removes it, and no Extension can set the
base-prompt keys. A fragment must not contradict the base prompt; selectable
methodology guidance is therefore moved out of the base and role prompts into
the practices that own it. Missing assets, program failures, or unresolved option
values fail assembly rather than silently dropping instructions.

### Practice-owned server resources

A practice may declare `[[schedules]]` and `[[persistent_agents]]`. The server
materialises one scheduled task per declared schedule, and one persistent agent
session per declared persistent agent, per instantiation scope (repository or
workspace, as the part declares) in which the practice is effectively enabled,
and retires it when it no longer is. Both kinds follow the same ownership and
reconciliation rules; the rules below say "schedule" where the difference matters.

Retirement must hold however the practice stops being effective, and most of the
ways are not events the server observes directly: a toggle in the UI, an admin pin
to `false`, an override at a higher-precedence scope, a commit that changes
`.agents/config.toml`, uninstall, catalog removal or the disabled state, an
Extension update that no longer declares the schedule, an option change, lapsed
entitlement, or deletion of the workspace. Cleanup is therefore **desired-state
reconciliation keyed by ownership**, not an on-disable hook:

- Every practice-owned resource carries an owner key
  `(tenant, extension, part kind, part id, instantiation scope)`. The part kind
  (`schedule` or `persistent_agent`) is part of the key for both kinds, so one
  reconciler, generic over part kind with one applier per kind, serves both, and
  a schedule and a persistent agent that share a part id stay distinct. Manually
  created scheduled tasks and sessions have no owner and are never modified or
  removed by reconciliation.
- Reconciliation computes the desired set from resolved configuration, compares
  it with the owned rows, and creates, updates in place, or retires. An option
  change updates the existing row; it never duplicates it.
- Reconciliation runs on configuration-fragment writes and reloads, on Extension
  install, update, and removal, at server startup, and on a periodic sweep that
  catches repository-file changes and anything missed.
- At fire time the dispatcher re-checks that the owning Extension is still
  effectively enabled for the scope. A schedule whose practice has just been
  disabled never fires, even before reconciliation has retired it.
- A retired schedule stops firing immediately. Its run history and the tasks it
  created are retained; an in-flight run is cancelled or allowed to finish per the
  schedule's declared policy. Re-enabling revives the same identity.
- A retired persistent agent stops receiving deliveries and is suspended at its
  next safe point — never mid-turn — with its session, consumption checkpoint and
  history retained. Re-enabling resumes the same session from that checkpoint
  rather than creating a new one; only an explicit reset discards it.
- Owned resources are shown as "managed by practice <title>". Their parameters
  are changed through the practice's options; a user may pause one.

The scheduler changes this requires are specified in
[Scheduled Tasks → Planned Changes: Extension-Owned Schedules](Scheduled-Tasks.md#planned-changes-extension-owned-schedules);
the persistent-agent lifecycle in
[Persistent Agents → Lifecycle](Persistent-Agents.md#lifecycle).
A local-only installation has no server to run either: the Practices view shows
them as inactive there.

### Slot-driven core behaviour

Some behaviour belongs to Agent Harbor's own code, not to an Extension's
contributions — which branch `ah implement` designates, whether that designation
is published. The core reads such settings from **the active provider of a
slot**, through option keys that the slot's contract defines (see
[Extensions → Slots](Extensions.md#slots)). Core code never names a specific
Extension; any Extension that provides `branching-model` and declares the
contract's options can drive it.

## The Standard Practice Set

Agent Harbor ships these as built-in Extensions under `ah-lib/extensions/<name>/`,
resolved as `ah-lib://extensions/<name>`, installed by default and replaceable
through the ah-lib overlay mechanism like any other ah-lib asset.

✓ `spec-driven-development`, `feature-branches`, `agents-branch-workflow` and
`reprobuild` ship (EP3) with their options and prompt fragments; the promotion
schedule of `agents-branch-workflow` is added with the promotion workflow (EP9),
and so are its landing-branch rules, once EP6 adds the rule schema and the
landing-branch validation. `spec-index`
is planned (EP13). ✓ `accounting-operations` and `marketing-operations` ship
(operator decision K of 2026-11-15, delivered by milestones M4 and M5 of
[Department SaaS Connectors](Department-SaaS-Connectors.md); this text
approved 2026-11-21 by operator, relayed by fm-mgr).

| Extension                 | Slot              | Default  | Contributes                                                                                                                      |
| ------------------------- | ----------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `spec-driven-development` | —                 | enabled  | Prompt fragments: the spec-first workflow, and the `specs/` and `.milestones.org` authoring conventions.                         |
| `feature-branches`        | `branching-model` | disabled | Prompt fragments for one named feature branch per change landing through review.                                                 |
| `agents-branch-workflow`  | `branching-model` | disabled | Prompt fragments for repository-class mainlines and the shared `agents` branch; the promotion schedule; landing-branch defaults. |
| `reprobuild`              | `build-tool`      | disabled | Prompt fragments for environment, build, and verification with `repro`.                                                          |
| ~~`coordinator`~~         | —                 | —        | Withdrawn (2026-10-21): superseded by the [fleet manager](Manager-Agent.md#the-fleet-manager). Not built.                        |
| `spec-index`              | —                 | disabled | A maintainer schedule and a materialized `[[persistent_agents]]` part (`@spec-index`) answering `ah spec ask`.                   |
| `accounting-operations`   | —                 | disabled | One skill: the accounting operating loop of `ah-lib/skills/Accounting-Operations.md`.                                            |
| `marketing-operations`    | —                 | disabled | One skill: the marketing operating loop of `ah-lib/skills/Marketing-Operations.md`.                                              |

`spec-driven-development` is enabled by default because the guidance it carries
is in today's base and role prompts; extracting it into a practice must not
remove it from anyone who did not opt out. Every other built-in requires explicit
selection, so users who never select them see no change.

`spec-driven-development` takes the methodology: specifications are authoritative
and are consulted or updated before code, specs describe target reality, specs and
milestone files stay separate, plans carry greppable milestone IDs, the research →
spec → plan workflow, and the
`ah-lib/guides/Spec-Driven-Development.md` reference. Each piece of guidance
keeps its position in the assembled prompt: what the base prompts carried is a
`target = "base"` fragment of the same tier, and what the `implementation` and
`planning` role prompts carried is a `target = "role"` fragment of that role
and tier. The milestone closure gate
is not part of it. It is a workflow protocol rule of Agent Harbor's own milestone
tooling, so it stays in the base prompt (see
[Prompt assembly](#prompt-assembly)). Disabling the practice removes the
methodology and leaves the gate.

### Branching practices

Both branching practices provide the `branching-model` slot and its contract
options:

| Option                            | Type             | Meaning                                                                                   |
| --------------------------------- | ---------------- | ----------------------------------------------------------------------------------------- |
| `landing-branch`                  | optional string  | Default landing branch for milestone files when task input names none.                    |
| `publish-landing-branch-on-start` | boolean, `false` | Commit and publish a newly assigned `:landing_branch:` before dispatching implementation. |

A provider may also declare **landing-branch rules**, against which core
validates every designation (see [Milestone Landing Branch](#milestone-landing-branch)):

```toml
[[landing_branch_rules]]
when  = "${options.repository-class} == 'product'"   # optional; same syntax as [[schedules]]
allow = ["agents", "dev"]                            # branch-name glob patterns
deny  = ["stable", "agents-to-dev-*"]                # optional
```

Rules are evaluated in order and the first whose `when` holds (a rule without
`when` always holds) applies: a designation must match one `allow` pattern and
no `deny` pattern. Patterns accept `${options.*}` interpolation. When no rule
applies, or the provider declares none, any valid branch name is accepted. Core
never names a provider or a repository class; class-dependent rules live in the
provider that defines the class. `feature-branches` declares no rules.

`agents-branch-workflow` adds `repository-class` (enum `product`,
`specification`, `infrastructure`, `third-party-fork`; required) and
`promotion-check-interval` (duration, default `30m`). Its `landing-branch`
defaults to `agents`, a product repository's agent landing branch; a repository
of another class sets it to its mainline (a fork, to its product-named branch).
`feature-branches` gives `landing-branch` no default, because the branch its
reviews merge into differs between repositories, so a dispatch with no
designation takes the repository's branch roles when present, else requests one.
Both default `publish-landing-branch-on-start` to
`false`. Both contribute their rules to the `implementation` and `reviewer`
roles. Its landing-branch rules
follow the branch rules listed below: `product` allows `agents` and the PR-gated
`dev`; `specification` allows `latest`; `infrastructure` allows `live`;
`third-party-fork` allows the branch its `landing-branch` option names. Every
class denies `stable`, which changes only by promotion, and the
`agents-to-dev-*` branches the promotion workflow owns. Every class but
`product` also denies `agents`, which the policy forbids there, so the
`agents` default of `landing-branch` does not count as set
([source 2](#finding-a-repositorys-landing-branch)) in a repository of another class that has not set the option (a `third-party-fork` rule allows
the option's value, which would otherwise be that default). Its rules restate the
Metacraft
[branching policy](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/branching-policy.md)
and its
[promotion procedure](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/how-to-promote-agents-to-dev.md).
They are written by hand and tested for agreement with a pinned snapshot of both
documents committed in the Agent Harbor repository, together with the source
commit and a content hash per file (`fixtures/metacraft-branching-policy/` and
its `SOURCE.toml`). The test reads only the snapshot, so it needs
no `metacraft-dev-guidelines` checkout and runs the same in CI. Refreshing the
snapshot is an explicit, reviewed change: `just refresh-branching-policy-snapshot
[<checkout>]` (default `../metacraft-dev-guidelines`) refuses a checkout that is
dirty or not on `latest`, copies both files and rewrites the provenance, and
a policy change then fails the agreement test until the fragment follows it. The
rules are:

- Mainlines: product `dev`, release `stable`, specification `latest`,
  infrastructure `live`, adapted fork's declared product branch.
- Product features land on `agents` after local gates; no CI runs there. Other
  repository classes have no `agents` branch and land on their mainline.
- Promote through one `agents-to-dev-<YYYY-MM-DD>` pull request with required
  checks; merge `dev` back into `agents` afterwards.
- PR-gated branches land as merge commits on an up-to-date branch. Catch up by
  merging the mainline, never by rebasing reviewed work. Direct-push branches
  land by fast-forward. No gate bypass, no destructive force-push.

☐ Planned (EP9). For a `product` repository the practice owns one schedule: every
`promotion-check-interval`, run the [promotion workflow](Server-Initiated-Workflows.md#agents-to-dev-promotion)'s
reconciliation pass, which owns the concurrency and lifetime rules. Other
repository classes own no schedule.

### The reprobuild practice

Supplies environment, build, and verification instructions using `repro` to the
`implementation`, `reviewer` and `auditor` roles. It has no options. It is
independent of the branching model. A project overlay may provide a different
`build-tool` practice; two build-tool providers in one scope are a conflict.

### The Coordinator practice

Withdrawn (2026-10-21) and not built: the [fleet manager](Manager-Agent.md#the-fleet-manager)
consumes the [workspace feed](Workspace-Feed.md) and takes over this role. The text
below records what the practice was to contribute.

`coordinator` contributes one accumulating `[[persistent_agents]]` part,
instantiated per workspace and aliased `@coordinator`: the
[Coordinator](Coordinator-Agent.md), a durable session that consumes the wide event
feed, provides cited overviews, and messages affected sessions. Its option
`context-token-budget` (positive integer, required) is its compaction budget. It is
independent of branching, is not the Auditor, and promotion works without it.
Its lifecycle, forks and cost follow [Persistent Agents](Persistent-Agents.md).

### The Spec Index practice

`spec-index` contributes the [Spec Index agent](Spec-Index-Agent.md): a schedule
that runs the maintainer when specs change, keeping a size-bounded index of every
spec in the workspace, and a materialized `[[persistent_agents]]` part aliased
`@spec-index` that answers `ah spec ask` in short-lived forks. Its options are
`index-token-budget`, `max-edit-percent` and the pinned `agent`. When it is
effective, `ah spec ask` defaults to the session backend and the Manager's triage
prompt is filled from its answer; without it, `ah spec ask` uses the Semantic Index.

### The department operating practices

`accounting-operations` and `marketing-operations` each package one
department's operating loop as a single `[[skills]]` entry: the
acquire → reconcile → report → approve → file → learn loop of
[Accounting-Operations](../ah-lib/skills/Accounting-Operations.md), and the
monitor → draft → approve → post → learn loop of
[Marketing-Operations](../ah-lib/skills/Marketing-Operations.md). They have no
slot, no options, no `depends_on` and no prompt fragments, and are opt-in.

A payload path may not leave its package, so each practice ships a copy of its
skill at `skills/<name>.md`. The copy is the `ah-lib/skills/` file with its
relative links re-rooted for the package directory and nothing else changed;
the `ah-lib/skills/` file stays the source, and a test fails when the two
differ otherwise.

They are what the department presets of
[Department SaaS Connectors](Department-SaaS-Connectors.md#department-preset-bundles)
depend on (`finance-suite` on `accounting-operations`, `marketing-suite` on
`marketing-operations`), and what the `solo-full-company`, `finance-and-legal`,
`marketing-and-docs` and `zero-human-company`
[Workspace Templates](Workspace-Templates.md) bundle, so a workspace created
from one of those templates enables them.

## Milestone Landing Branch

The optional `:landing_branch:` property in a milestone file's `* Document` drawer
names the VCS branch where ongoing updates to that file land, in `.milestones.org`
and `.plan.org` files alike. It is usually absent while planning; absence remains
valid and existing files need no change.

```org
* Document
  :PROPERTIES:
  :next_steps: Implement M1
  :last_updated: 2026-10-06
  :current_milestone: M1
  :landing_branch: agents
  :END:
```

The property is added to the agent-facing
[milestone file format](../ah-lib/specs/Milestones-Files.md) when it is
implemented, not before: agents read that document while working and must not be
told about properties the tooling does not yet honour.

At the first actual implementation dispatch (for example through `ah implement`):

1. Reuse an existing designation. Otherwise take it from explicit task input,
   else from the active `branching-model` provider's `landing-branch` option,
   else from the repository's branch roles when present
   ([sources 2 and 3](#finding-a-repositorys-landing-branch)). Do not guess from the forge default branch, and do not confuse an execution or
   sandbox branch with the landing branch. If still unresolved, request a
   designation before dispatch.
2. Validate the name, then set `:landing_branch:` and `:last_updated:`. The name
   must be a valid branch name (`git check-ref-format --branch`) and must satisfy
   the active `branching-model` provider's
   [landing-branch rules](#branching-practices), which is how the repository
   class constrains it. An existing designation is validated too, so a
   repository-class change that invalidates it is reported. A refusal names the
   provider, the applying rule and the origin of each option the rule reads,
   blocks dispatch, and requests another designation; nothing is written.
3. If `publish-landing-branch-on-start` is `false` or no branching practice is
   active, leave the transition as a local edit for the normal landing workflow and
   report that it is unpublished, with the reason (option off, or no branching
   practice), in the dispatch output and the task's events, as a published
   designation reports its commit.
4. If `true`, create a commit containing only that metadata transition and publish
   it before dispatch: a fast-forward push where direct push is permitted, the
   required pull-request flow where the branch is PR-gated.

Dry runs, planning, and standalone review never assign or publish the property.
A conflicting existing designation is reported, not overwritten, and requires
explicit reassignment. Retries reuse the designation and any commit already
created. A failed publication blocks dispatch, keeps the local commit, and can be
retried without resetting user work or bypassing hooks. Unrelated changes are
never staged into the start commit. Concurrent starts detect intervening file or
remote changes and reconcile compatible assignments or report conflicting ones.
Publication is not evidence that a milestone completed.

The branch belongs to the repository owning the milestone file. A root index
designation is inherited by its detail pages, which may declare a compatible
override; in a split-only directory each page owns its designation. Starting a
subset assigns nothing to unrelated pages.

Every writer of milestone files must preserve Document properties it does not
model. The TypeScript whole-file writer currently re-emits only three properties
and must be fixed before any file carries `:landing_branch:`.

### Finding a repository's landing branch

☐ Not implemented. Decided by the operator, 2026-12-27: "The use of agents
branch, a dev branch, etc is optional. Having that said, agent harbor can be
configured to be aware of these branches. Right now, we have a notion of a
target landing branch of milestone campaigns. Agent harbor also has the system
of practices (a special kind of extensions) where we aim to have our branching
model based on the agents branch, described as a practice. Another adjacent spec
is the branch roles in reprobuild. Agent harbor can know about reprobuild, but
it cannot require it." Source 4 below was decided 2026-12-27 by the principles
council.

Core has no built-in branch names: no command, view or server read assumes that
a branch called `agents`, `dev`, `latest`, `main` or `master` exists or has a
meaning. One exception stands until a practice can declare which branches take
changes only through a pull request: `ah cloud land` refuses `dev`, `stable` and
`live` by name. Whatever needs a repository's landing branch takes the first of
these that is set:

1. **The milestone file**: the `:landing_branch:` of the milestones file the work
   runs, where a file is in play. It holds for the repository that owns the file
   and for each other repository of the workspace that has a branch of that
   name; in another repository without one, this source is not set.
2. **The practice**: the `landing-branch` option of the active `branching-model`
   provider, as configured for the repository. The Extension's own default counts
   only where the provider's landing-branch rules accept it for the repository;
   otherwise this source is not set. A configured value the rules refuse is
   reported, not skipped.
3. **The branch roles** reprobuild declares for the repository
   (`repro ws branch-roles`), when the workspace has them: its `unstable` role
   branch, else its `mainline` role branch. A workspace without reprobuild skips
   this source, with no warning.
4. **The repository's default branch**, for labels and comparisons only: the
   branch the remote's `HEAD` names, as the clone records it
   (`refs/remotes/<remote>/HEAD`). `<remote>` is the remote the checked-out
   branch tracks, else `origin`. Nothing is fetched to learn it.

The first source that is set decides. A branch it names that the repository does
not have is reported as missing; a later source does not replace it. The branch
is read as its remote-tracking ref when one exists, else as the local branch.

Output that depends on the landing branch names it and where it came from:
`landing branch: <name> (milestone file)`, `(practice <extension>)`,
`(branch roles)` or `(the repository's default)`, followed by `, missing` when
the repository does not have it. When no source gives one, it prints
`landing branch: unknown (the clone records no default branch)`. In both cases
nothing counts as landed.

**Pushing is never guessed.** A command that pushes, commits to or opens a pull
request into a landing branch uses an explicit argument or sources 1 to 3. With
none of them set it refuses and asks for the branch; the repository's default
branch is never a push target by default.

A repository's **mainline** is its `mainline` role branch where branch roles are
known, else its default branch (source 4), for labels only in the same way. A
practice that knows better, such as one declaring the repository's class, does not
change it.

## Repository Initialization

`ah repo init` enables practice Extensions at repository scope and sets their
options through the configuration writer, then uses that effective configuration
for prompt assembly and scaffolding. Its setup questions are the practices'
option schemas; its existing tooling flags map to practices as those are
registered (`--task-runner`/`--devenv` reprobuild choices select `reprobuild`).

Selections are made by `ah repo init` itself before its agentic task launches,
through option flags or an interactive front end in a terminal; the task runs
non-interactively and asks no practice question (see
[CLI → ah repo init → Planned Changes](CLI/repo.md#planned-changes-enabled-practices)).
Inferred selections from existing repository files are shown for the user to
accept; detection alone enables nothing. Existing explicit values survive a rerun
unless replaced. Conflicts with pins or exclusive slots are reported before any
change. A dry run shows the configuration delta, the assembled prompt, and the
schedules that would be owned, without writing files, creating branches,
committing, pushing, or registering automation. Later configuration changes take
effect for new sessions and through schedule reconciliation without rerunning
repo init.

## Acceptance Criteria

- The Practices view lists exactly the installed `practice`-category Extensions,
  toggles them per scope, honours pins with the pinning scope named, renders their
  options, and previews their prompt and schedule contributions.
- Two providers of an exclusive slot in one effective scope are rejected before
  launch; switching providers is one action.
- Identical resolved Extension sets and asset versions produce byte-identical
  prompts across every launch path; a disabled practice leaves no instructions in
  sessions created afterwards; resumed and forked sessions reuse their snapshot.
- Every way a practice can stop being effective retires its owned schedules and
  persistent agents; no schedule fires and no persistent agent receives a delivery
  afterwards; manual resources are untouched; option changes update rather than
  duplicate; re-enabling resumes the same persistent session from its checkpoint.
- Landing-branch assignment, validation against the provider's rules, publication
  and the unpublished report, retry, conflict, inheritance and dry-run behaviour
  follow the rules above against real Git remotes.
- For each supported agent, a fork of a running session answers a question, its
  first request reproduces the parent's prefix, and the parent's next request
  contains neither the question nor the answer.
- Repo init enables practices once, from flags or interactive answers, applies
  inferred selections only when accepted, preserves them on rerun, and its dry run
  is read-only.

## Related Specifications

- [Extensions](Extensions.md) — the model practices are delivered through
- [Scheduled Tasks](Scheduled-Tasks.md) — the substrate for practice-owned schedules
- [Server-initiated workflows](Server-Initiated-Workflows.md) — promotion workflow and Coordinator lifecycle
- [Coordinator](Coordinator-Agent.md)
- [Workflow commands](Workflows.md) — the prompt-program contract
- [Configuration](Configuration.md)
- [ah-lib overview](ah-lib/ah-lib-overview.md)
- [Repository initialization](CLI/repo.md#ah-repo-init)
- [Milestone file format](../ah-lib/specs/Milestones-Files.md)
- [Implementation workflow](CLI/ai-workflow.md)
- [Implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)

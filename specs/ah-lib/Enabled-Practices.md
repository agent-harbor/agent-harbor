# Enabled Practices

<!-- cspell:words fixpoint -->

> **Status:** ☐ Proposed practices, prompt assembly, and server automation; not implemented.

## Overview

An enabled practice is a user-selected development convention with typed
configuration. It can contribute prompt instructions, scheduled tasks, and
persistent server workflows. Branching models and build tools are choices;
independent practices can be booleans; selected practices can have scalar parameters.
`ah repo init` persists these selections through Agent Harbor configuration.
Practices are distinct from skills (capabilities) and extensions (bundles).

## Goals [status:proposed]

- Represent boolean practices, mutually exclusive choices, and typed parameters
  in the existing configuration system.
- Assemble ah-lib system prompts from the effective practices for each session,
  without imposing an organisation's branching model on every user.
- Offer the agents branch workflow, reprobuild, and workspace Coordinator as
  independent practices.
- Reconcile practice-owned server automation, including automatic promotion
  campaigns whenever `agents` is ahead of `dev`.
- Record a milestone file's landing branch when implementation starts, with
  configurable immediate commit and push of that metadata transition.
- Make repository initialization populate the same configuration used by later
  workflow commands and agent launchers.

## Planned Changes

### Typed configuration

The proposed namespace is `[practices]` in the existing configuration files,
including repository scope `.agents/config.toml`. Existing precedence, origin
reporting, validation, and non-overridable pins apply; practices do not create a
second configuration resolver. This is an illustrative selection, not defaults:

```toml
[practices]
spec-driven-development = true

[practices.branching]
model = "agents-branch-workflow"
repository-class = "product"
integration-branch = "agents"

[practices.build]
tool = "reprobuild"

[practices.coordinator]
enabled = true
context-token-budget = 24000

[practices.milestones]
publish-landing-branch-on-start = true
```

| Key                                                    | Type                                                                     | Meaning                                                                                        |
| ------------------------------------------------------ | ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------- |
| `practices.spec-driven-development`                    | Boolean                                                                  | Include the selectable spec-driven development guidance.                                       |
| `practices.branching.model`                            | Choice: `none`, `feature-branches`, `agents-branch-workflow`             | Select branching instructions and server automation; `none` disables both.                     |
| `practices.branching.repository-class`                 | Choice: `product`, `specification`, `infrastructure`, `third-party-fork` | Required parameter when the agents branch workflow is selected.                                |
| `practices.branching.integration-branch`               | Optional string                                                          | Shared landing branch permitted by the selected model.                                         |
| `practices.build.tool`                                 | Choice: `none`, `reprobuild`, `custom`                                   | Select build-tool guidance. `custom` uses a registered project overlay practice.               |
| `practices.milestones.publish-landing-branch-on-start` | Boolean, default `false`                                                 | Immediately commit and push a newly assigned landing branch before dispatching implementation. |
| `practices.coordinator.enabled`                        | Boolean, default `false`                                                 | Maintain the persistent workspace Coordinator.                                                 |
| `practices.coordinator.context-token-budget`           | Positive integer, required when enabled                                  | Compaction budget in tokens, subject to agent/fork capacity.                                   |

A practice definition declares its stable identifier, value type, default,
allowed choices or scalar bounds, applicability, dependencies, conflicts, and
contributions: prompt resources, schedule templates, or persistent controller
definitions (scope, condition, pinned workflow revision, completion predicate). Scalars may be strings, integers, numbers, or durations as
appropriate; they MUST NOT be coerced into booleans or treated as practice IDs.
Choices select exactly one variant. Boolean `false` and choice `none` suppress
all contributions from that practice, including inherited contributions.

Merge scalar leaves using the normal configuration precedence. Type-check all
supplied values; after merging, check required parameters and cross-practice
constraints for the selected variants. Parameters inherited for an inactive
variant contribute no behavior and are reported as inactive in configuration
explanations. Unknown identifiers, invalid choices, missing required parameters,
and conflicting active practices are errors before session launch.

Initial defaults for existing guidance MUST preserve current behavior; adding
this mechanism alone must not silently remove existing engineering guidance.
The agents branch workflow and reprobuild require explicit selection.
New practice definitions can ship in ah-lib or be supplied through its existing
replacement and overlay mechanisms. Definitions and fragments remain versioned
runtime assets; user selections and parameters remain configuration values.

### Server-managed contributions

The server reconciles effective practices for enrolled repositories/workspaces
at configuration changes, startup, and periodic repair. CLI-only overrides affect
the invoking session; durable server contributions require persisted configuration.

- Use stable `(tenant, practice, contribution, scope)` identities. Upsert owned
  schedules/controllers; never duplicate or modify manually created resources.
- Practice-owned schedules use [Scheduled Tasks](../Scheduled-Tasks.md).
  Sources and workflow references use [Trigger Bindings](../Trigger-Bindings.md);
  graph/program definitions share [Graph Workflows](../Graph-Workflows.md).
  Persistent controllers use [Server-Initiated Workflows](../Server-Initiated-Workflows.md).
- Enabling the practice authorizes its declared automation within the configured
  principal's existing permissions and budgets. No approval per campaign is needed;
  required repository approvals and security gates still apply.
- Disabling stops new launches and pauses owned workflows at a safe checkpoint;
  retain sessions, commits, PRs, and recovery state. Re-enabling resumes them.
  Configuration generations fence obsolete controllers; disabling takes effect
  even when an existing session retains its original prompt snapshot.
- Explain contributions, observed state, task/session IDs, and blockers through
  ordinary configuration and task observability. A local-only installation records
  server contributions as inactive until an authorised server manages the scope.

### Coordinator practice

`practices.coordinator.enabled` maintains one persistent
[Coordinator](../Coordinator-Agent.md) per workspace. It consumes the wide event
feed, provides cited overviews, and messages affected sessions. It is independent
of branching and is not the Auditor that verifies implementation evidence.

Use the server controller to create/resume its durable session and subscription;
wake it through `Session.deliver` when unread events exist. Persist the feed cursor
and activity references; replay after restart without losing unprocessed events.
Apply its context-token budget and the Coordinator spec's compaction/capability
contract. Disable pauses ingestion and the owned session; re-enable catches up
from the cursor. Promotion campaigns remain functional without a Coordinator.

### Dynamic system prompt assembly

All launch paths that inject ah-lib system prompts, including workflow commands
and delegated agents, use one assembly contract:

1. Resolve and validate effective configuration before dispatch.
2. Load the base lite or full prompt and the applicable role prompt using the
   existing ah-lib replacement/overlay resolution.
3. Append applicable fragments for enabled practices in a stable dependency
   order, with identifiers as the tie-breaker; render only declared parameters.
4. Retain dynamic task context in the task turn rather than placing milestone
   status, diffs, or progress in the reusable system prefix.

Assembly is dynamic at session creation and stable across turns within that
session. Record the effective selections, origins, and asset versions with the
session so that its instructions can be explained and reproduced. A resumed
session retains its snapshot; applying changed practices requires an explicit
new assembly boundary. Delegated sessions inherit the resolved snapshot unless
an explicit permitted override is supplied. Existing adapter delivery modes and
sandbox materialization apply to the resulting prompt and its referenced assets.

Selected practices MUST NOT contradict the base prompt. Move selectable
branching, build-tool, and methodology instructions out of unconditional prompt
text, including unconditional references that would reintroduce disabled rules.
Platform security boundaries, configuration pins, and workflow protocol rules
remain mandatory and cannot be disabled by a practice. Missing assets or
unresolved parameters fail assembly rather than silently dropping instructions.
Practice settings do not grant permission to run a command or bypass a gate.

### Branching practices

`feature-branches` uses a named feature landing branch. The optional
`agents-branch-workflow` ships in ah-lib with these rules:

- Mainlines: product `dev`, release `stable`, specification `latest`,
  infrastructure `live`, adapted fork's declared product branch.
- Product features land on `agents` after local gates; no CI runs there.
- Promote through one `agents-to-dev-<YYYY-MM-DD>` PR with required checks;
  merge `dev` back into `agents` afterward.
- PR-gated branches require green checks on an up-to-date branch and merge
  commits. Catch up by merging the mainline, without rebasing reviewed work.
- Direct-push branches land by fast-forward. No gate bypass or destructive
  force-push. Integration branches must match the selected model and class.

For enrolled product repositories, enabling `agents-branch-workflow` also enables
[automatic promotion](../Server-Initiated-Workflows.md#agents-to-dev-promotion).
The server tracks divergence and drives promotion campaigns to a fixpoint.
Other repository classes register no agents-to-dev controller.

Project-specific settings remain overlays. Branching and build practices are
independent. The reprobuild practice supplies environment, build, and verification
instructions; reject incompatible tooling selections.

### Milestone landing branch and implementation start

The proposed optional `:landing_branch:` property lives in the milestone file's
`* Document` property drawer: this is Org-mode front matter, not YAML. It names
the VCS branch where ongoing updates to that file should land. A feature branch
or shared integration branch is valid when allowed by the selected practice.
The property is usually absent while planning; absence remains valid and does
not imply that implementation has already started.

At the first actual implementation dispatch (for example through `ah implement`):

1. Reuse an existing designation. Otherwise resolve the intended landing branch
   from explicit task input and the selected branching practice. Do not guess
   from the GitHub default branch or confuse an execution/sandbox branch with
   the landing branch. If unresolved, request a designation before dispatch.
2. Validate the branch name and its compatibility with the effective model, then
   set `:landing_branch:` and update `:last_updated:` in the affected file.
3. If `publish-landing-branch-on-start = false`, leave that transition as a local
   edit for the normal landing workflow; report that it is unpublished.
4. If `true`, create a dedicated commit containing only the metadata transition
   and publish it through the owning repository's permitted landing mechanism
   before dispatch. Use a fast-forward push when direct push is permitted; use
   the required PR and merge flow when the designated branch is PR-gated.

Dry runs, planning, and standalone review do not assign or publish the property.
Existing designations are not overwritten by a conflicting invocation: report
the conflict and require an explicit reassignment. Retries of the same start
reuse the designation and any already-created commit; they do not duplicate it.
A failed publication blocks dispatch, records the local commit and failure, and
supports retry without resetting user work or bypassing hooks. Successful branch
publication is not evidence that a milestone completed or tests passed.

This metadata transition does not itself set a milestone's execution status;
existing status transitions still occur at their normal workflow boundaries.
Concurrent starts must detect intervening file or remote changes and reconcile
compatible assignments, or report conflicting assignments, before dispatch.
Never stage unrelated changes to the file or repository into the start commit.

The branch belongs to the repository owning the milestone file. A campaign that
modifies other repositories resolves each implementation repository's landing
policy separately. A root index designation is inherited by its detail pages;
a detail page may declare its own compatible override. In a split-only directory,
each selected page owns its designation. Starting a subset does not assign
branches to unrelated pages; inherited designations are not copied needlessly.

### Repository initialization

`ah repo init` populates practices at repository scope through the normal
configuration writer, then uses that effective configuration for prompt assembly,
scaffolding, and declared server contributions in enrolled scopes. The same practice definitions supply setup questions, choices,
validation, and defaults; repo-init flags are inputs to this schema rather than
an independent set of prompt fragments. Retain existing tooling flags and map
them to registered practices as those definitions become available.

Explain inferred selections from existing repository files and let the user
choose them; detection alone does not enable a practice. Existing explicit values
survive repeat initialization unless the user supplies a replacement. Report
conflicts with pins or incompatible selections before making changes. Dry run
shows the configuration delta, composed prompt, and server contributions without writing files,
creating branches, committing, pushing, or registering automation. Later config
changes update server contributions and new sessions without rerunning repo init.

## Acceptance Criteria

- Boolean, choice, and scalar settings round-trip through scoped configuration;
  precedence, inactive parameters, origins, and pins work as specified.
- Identical effective configurations and assets produce identical prompts across
  full/lite delivery and workflows; disabled practices leave no instructions.
- The agents branch workflow and reprobuild can be selected independently and do not affect users
  who did not select them.
- Inline, indexed, and split-only plans accept absent landing branches; actual
  start, review, dry run, subset selection, inheritance, and conflict handling
  follow the specified transition rules.
- Real local Git remotes verify publication, hook refusal, unrelated dirty work,
  retries after push failure, concurrent starts, and PR-gated routing.
- Practice-owned schedules/controllers reconcile idempotently across enable,
  disable, re-enable, scope changes, and server restarts.
- Level-triggered promotions converge after finite incoming work; duplicated or
  missed events, concurrent servers, and failures cannot duplicate campaigns.
- Coordinator enable/disable preserves its identity, cursor, and compaction
  budget; Auditor behavior and promotion do not depend on it.
- Repo init writes typed selections once, preserves existing selections on rerun,
  and produces a read-only configuration delta in dry run.

## Related Specifications

- [Server-initiated workflows](../Server-Initiated-Workflows.md)
- [Coordinator](../Coordinator-Agent.md)
- [Configuration](../Configuration.md)
- [ah-lib overview](ah-lib-overview.md)
- [Repository initialization](../CLI/repo.md#ah-repo-init)
- [Milestone file format](../../ah-lib/specs/Milestones-Files.md)
- [Implementation workflow](../CLI/ai-workflow.md)
- [Implementation plan](../../milestones/2026-10-06-Enabled-Practices.milestones.org)

# Shared Execution Profiles

> **Status:** 🚧 Schema, resolution, normalization, revisions and the pure
> preview are implemented (WA4). Admission is implemented for every existing
> caller (manual, scheduled, delegated-agent, SDK sub-session, GW1 operation
> and conversation-dispatch launches), with the binding-level budget ledger
> and confined materializer fetches (WA5). Graph workflow operations, trigger
> bindings and persistent agents adopt it as they land (WA5b).

## Overview

An execution profile describes how a workflow or agent runs. Webhooks, schedules,
persistent agents, and incoming conversations reference the same profile schema.
Their source, cadence, condition, attention policy, and input mapping remain
separate. Profiles reuse ordinary task creation, sandbox profiles, placement,
workspace preparation, credential mediation, and policy enforcement.

## Goals [status:proposed]

- Configure sandbox, repositories, capabilities, credentials, and budgets once.
- Use one resolver and editor across manual and automated task launches.
- Preserve trigger-specific lifecycle and conversation identity semantics.
- Record the effective execution contract and enforce current authorization.

## Implemented: schema, resolution, revisions and pure preview (WA4)

✓ The schema, the resolver, inline normalization, child narrowing, immutable
revisions and the pure preview are implemented
(`crates/ah-config-types/src/execution_profiles.rs`,
`crates/ah-execution-profiles`, `crates/ah-local-db/src/execution_profiles.rs`,
`crates/ah-rest-server/src/handlers/execution_profiles.rs`,
`ah execution-profile`). Launches admit through them as described under
"Admission" below.

### Profile schema

`[execution-profiles.<name>]` is a keyed table of the configuration schema
(`config-core::schema::SchemaRoot`); every key is optional and an unknown key
fails the layer's validation. There is **no `concurrency` key** (see
"Concurrency is owned by the caller" below); a binding's execution keys
(`execution-profile`, `execution-profile-revision`, `execution-overrides`,
`credential`, `concurrency`) are a separate schema
(`ExecutionBindingBody`) that the trigger binding table (GW8) embeds.

| Field                                                                    | Shape                                                                                                               | Merge rule                      |
| ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| `description`                                                            | string; not part of a revision                                                                                      | replace                         |
| `workspace`                                                              | `ws_` identity or name within the team                                                                              | replace                         |
| `snapshot-preference`                                                    | list of snapshot providers                                                                                          | replace                         |
| `projects`                                                               | list of project names                                                                                               | replace                         |
| `repositories`                                                           | **grant**: list of repository IDs                                                                                   | intersect                       |
| `repository-source`                                                      | REST `repo` object                                                                                                  | replace                         |
| `workspace-path`, `working-copy-mode`, `starting-point`                  | strings (REST `workspace_path`, `working_copy_mode`, `fromSnapshot`)                                                | replace                         |
| `sandbox-profile`                                                        | a [sandbox profile](Sandbox-Profiles.md) name; a revision pins its digest                                           | replace                         |
| `sandbox`, `sudo`, `secret-shielding`                                    | the `[sandbox]`, `[sudo]`, `[secret-shielding]` tables; `sandbox.profile` is refused (use `sandbox-profile`)        | replace; `sandbox.sudo` apart   |
| `agent` + `model`, or `agents`                                           | shorthand (`claude`, `claude@1.2`) or the REST `agents` list; exclusive                                             | replace                         |
| `task-executor`, `extensions`                                            | REST `taskExecutor`, `extensions` objects                                                                           | replace                         |
| `auto-answer`                                                            | REST `manager.autoAnswer`: only `safety-prompts` takes effect (approval: pending); the rest is the mandate          | replace                         |
| `workspace-template`                                                     | a delegated agent's workspace template                                                                              | replace                         |
| `capabilities`                                                           | **grant**: names from the capability vocabulary                                                                     | intersect                       |
| `credential-refs`                                                        | **grant**: credential references (never values)                                                                     | intersect                       |
| `standing-approvals`                                                     | **grant**: list of [standing approvals](#standing-approvals) (connector capability, scope entries, limits)          | intersect                       |
| `tools.adapter-installs`, `tools.network-agnostic`, `tools.external-mcp` | **grants**: tool lists                                                                                              | intersect                       |
| `tools.per-adapter`                                                      | **grant**: tool lists per adapter install                                                                           | intersect per install           |
| `network`                                                                | `{ mode = none \| allowlist \| brokered \| host, allowlist }`                                                       | narrow                          |
| `allow-lower-tier-sandbox`, `allow-wildcard-egress`                      | permission flags                                                                                                    | narrow (`false` wins)           |
| `runtime`                                                                | REST `runtime` object                                                                                               | replace                         |
| `executor.requires`, `executor.required-hosts`                           | REST `requires` entries; executors (`ah task --executor`)                                                           | accumulate (only added)         |
| `executor.optional-hosts`, `executor.fleet`                              | REST `fleet.optionalHosts`; the rest of REST `fleet`                                                                | replace                         |
| `budget`                                                                 | `{ unit = tokens \| usd, total }` (the `TaskBudget` shape)                                                          | narrow (lower total, same unit) |
| `max-runtime`                                                            | `<n>s`, `<n>m`, `<n>h`, `<n>d`; subsumes `timeout_secs`                                                             | narrow (shorter)                |
| `delivery`                                                               | `{ mode = metadata-commits \| notify-only \| pr \| branch \| patch, target-branch }`; `metadata-commits` when unset | replace                         |
| `sub-sessions`                                                           | REST `sub_session_launch` without `supervisor`                                                                      | replace                         |

A field holding a REST object keeps that object's REST spelling, so an inline
launch and a profile describe it identically; the resolver checks it against
the REST type field by field. Diagnostics name fields and schema-derived
reasons and never quote the contents of a REST object or a value that failed
the schema, where an inline launch could carry a secret. They do name the
identifiers a fix needs: an unknown capability, a repository outside a grant,
a credential _reference_, a malformed duration.

A layer's origin records its trust tier. The resolver itself refuses
nothing by tier; admission does: an untrusted-tier layer (a repository's own
configuration, a workspace file at an unenrolled revision) that set
`sandbox-profile`, `sandbox`, `secret-shielding`, `network`,
`allow-lower-tier-sandbox`, `allow-wildcard-egress`, `sub-sessions` or
`standing-approvals` (a person must have approved each entry) — the
fields that decide how the run and its children are confined, the last
carrying the children's sandbox — is an `untrusted-layer` refusal naming the
field and the layer. This is the profile-level form of the sandbox catalog's
rule that an untrusted layer cannot turn the sandbox off or open egress
([Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md)). Only the origins of the value in effect count: an
untrusted value a configured layer replaced is not the run's.

`sudo` and `sandbox.sudo` have a rule of their own, applied earlier: no workspace or
repository layer sets or pins them, from a file or from the database, enrolled or
not. Such a value does not refuse the launch: the loader ignores it, with a warning,
before the layers reach the profile, and the launch goes on without it ([Configuration](Configuration.md#sudo-section)). An organization's or a
team's layer sets them.

### Standing approvals

> **Status:** ☐ Amendment, approved and not yet implemented (the field is not in
> the schema before its milestone).
> _Approved 2026-12-01 by ZK (standing approvals, without expiry)._ It carries out the
> profile route of decision DI9 of
> [Department SaaS Connectors](Department-SaaS-Connectors.md#the-approver-chooses-the-scope),
> on the operator's ruling of 2026-12-01 (relayed by fm-mgr) that the approver's
> **Always** answer may edit the execution profile.

A **standing approval** records that a person approved a connector capability for
later sessions: `{ capability, scope, limits }`, where `capability` is a connector or
tool capability key of the capability policy (not a name of the closed vocabulary
above), `scope` the scope entries approved and `limits` their limits. **A standing
approval has no expiry**: it lasts until someone removes it from the profile. The
entry does not record who approved it: the approval is audited when **Always** writes
it, and at launch the grant is issued under the policy ceiling and the right the
profile's publisher held, not under a person's.

- **Keys.** `capability` is unique within one layer's list (a duplicate is a
  `duplicate-standing-approval` error at resolution and publish).
- **Merge.** Entries are matched on `capability` across every contributor of the
  profile resolution (the layers, a binding's `execution-overrides` and a launch's
  explicit overrides). A contributor that sets the field narrows it: an entry
  survives only if every contributor that sets the field has it, with the
  intersection of their `scope` and, per limit, the stricter value (a limit that only
  one contributor states applies). An entry whose scope intersects to nothing is
  dropped. A contributor that leaves the field unset does not constrain it, and one
  that sets `[]` grants nothing, as for every grant. No contributor above the profile
  authorizes anything: **the bound that authorizes is the capability policy's
  ceiling at launch**. An untrusted-tier layer may not set the field (the
  `untrusted-layer` refusal above). **Always** writes the profile's own layer, and
  the screen reports the effective result, saying so when another contributor would
  drop the entry. A child's list must be a subset of the **entries its parent was
  issued** (same capability, scope within, limits no looser). An entry without
  `max_requests` is issued again for the child's session, not inherited. An entry
  with `max_requests` is issued to a child only as the part of the remaining number
  that its parent hands over, because the number belongs to one decision and one
  session ([Negotiated-Access-Standard.md → What `max_requests` counts](Negotiated-Access-Standard.md#what-max_requests-counts)).
- **Revision.** The list is part of the published revision, sorted by `capability`
  (unique), with each `scope` sorted by the RFC 8785 form of its entries. An unset
  field is omitted, so existing revisions keep their ids, and `[]` is published as
  `[]` (it differs from unset, because it constrains the other contributors). A
  live launch sees an edit of the layer at once; a launch through a binding sees it
  when the binding is re-pinned to the new revision. A running session keeps what it
  was issued. **Always** writes the layer by a configuration write that needs the
  right to write that layer's configuration, and then publishes. A launch that
  resolved through a pinned revision has no layer to write: **Always** then offers a
  new draft, publish and re-pin, and none for a launch that used no named profile.
- **At launch** each entry is issued as a session capability grant **inside the
  ceiling of that moment**, which is `approvalCeiling = "grant"` of the capability
  and the capability policy's limits: an entry wider than either is **dropped**, with a
  note to the operator, not clamped. It is also dropped when the policy no longer
  allows the capability, when its key is unknown (the connector is not installed),
  or when any action or scope entry it reaches carries a high-risk tag (`money`,
  `send`, `publish`, `delete`, `admin`), is of class `outward`, `spend` or `binding`,
  or is a `hold` entry (the exclusions of DI9). Publish does not check keys against
  the closed vocabulary and accepts such an entry; it warns, from the capability
  policy and the installed connectors it can read, of one the launch will drop. It
  changes no effect and no ceiling.

**The right.** Publishing a revision needs the permission that publication already
needs (`ah execution-profile publish`: the permission to manage the team's
resources); writing the layer needs the right to write the profile's configuration.
No new right is added. The approver also holds every capability the entry reaches
(APR-REQ4) when **Always** writes it, as for **Approve during session**. The
**Always** answer shows the profile route only to an approver who holds both rights,
and the workspace-policy route needs `org.change`.

### Merge and narrowing rules

A profile resolves from its layers (lowest precedence first, after pins),
then a binding's `execution-overrides`, then a launch's explicit overrides,
then the launch's inline fields:

- **Replace** fields take the highest-precedence value. `sandbox.sudo` is a field
  of its own: a layer that sets another key of `sandbox` does not replace it. An
  empty `sandbox.sudo` from a layer that may set it, or from an override, turns it
  off.
- **Grants** are intersected across every contributor that sets them; a
  contributor that leaves one unset does not constrain it, and one that sets
  `[]` grants nothing. Every contributor is recorded as an origin.
- **Narrow** fields keep the stricter value. Network modes are ordered `none`
  < `allowlist`, `brokered` < `host`; `allowlist` and `brokered` are unordered
  and meet at `none` (a warning), two allowlists intersect. Budgets of
  different units are an error.
- **Accumulated** executor requirements only grow.
- An **inline** field fills a field the profile leaves unset. The same field
  set inline and by the profile without an explicit override is an
  `ambiguous-field` error naming both origins; with an explicit override the
  override applies. `sandbox` is one field here, with its `sudo`: a request that
  sets either is ambiguous with a profile that sets either.

A child (sub-session, graph node) is narrowed from its parent's contract and
what the parent used (`narrow_child`): grants and the network allowance must
be within the parent's; executor requirements are the parent's plus the
child's; the child's budget is carved from the parent's remaining budget (the
remainder when unset); its `max-runtime` cannot exceed the parent's remaining
runtime; the envelope fields (`workspace`, `workspace-path`,
`repository-source`, `sandbox-profile`, `sandbox`, `sudo`, `secret-shielding`,
`sub-sessions`, `runtime`, `workspace-template`, `executor.fleet`) cannot
change; permission flags can only be turned off. Each violation is a
field-level diagnostic.

A profile or an override whose `secret-shielding` asks for anything but `off` is
not admitted, since the session would not get it
([Outbound-Secret-Shielding](Outbound-Secret-Shielding.md#launches-that-are-refused)).
Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider.

### Capability vocabulary

The vocabulary is product-owned and closed; it covers the operations the
connectors and integration bridges expose today (forge clients for GitHub,
GitLab and Linear; the forge write client; chat and email adapters;
notification routing). An unknown name is an `unknown-capability` error.

| Capability                                | Operations                                                                |
| ----------------------------------------- | ------------------------------------------------------------------------- |
| `issues.read`, `issues.comment`           | read issues and comments; comment (GitHub, GitLab notes, Linear)          |
| `pulls.read`, `pulls.comment`             | read pull/merge requests and their status; comment and review             |
| `pulls.create`, `pulls.merge`             | open and merge pull requests (forge write client)                         |
| `branches.read`, `branches.write`         | read, create and delete branches (forge write client)                     |
| `discussions.read`, `discussions.comment` | GitHub discussions                                                        |
| `messages.read`, `messages.send`          | chat and email messages (Slack, Email, Matrix, Zulip, WhatsApp, Telegram) |
| `attention.request`                       | request human attention through notification routing                      |

The prefixes do not collide with the Extension capability names (`project.`,
`network.`, `secret.`, …) or the project materializer's (`network.fetch`, …).

### Inline-field normalization

Every existing launch shape splits losslessly into an anonymous profile and
caller-owned input (`crate::normalize`): rebuilding the request from the
resolved contract and the input gives the original parameters.

- **`CreateTaskRequest`** (REST, `ah task`, the SDK, the WebUI): every field
  is classified (the normalizer matches every request field by name, without a `..` rest pattern). The
  profile takes `budget`, `repo`, `runtime`, `workspace`, `workspace_path`,
  `working_copy_mode`, `sandbox` (its `profile` becomes `sandbox-profile`),
  `secretShielding`, `sudo`, `agents`, `delivery` (unset is the
  `metadata-commits` default), `taskExecutor`, `manager.autoAnswer`, `extensions`,
  `sub_session_launch` (without `supervisor`), `fleet` (`requiredHosts`, which
  `ah task --executor` sends, becomes `executor.required-hosts`), `requires`
  and `fromSnapshot`. The caller keeps `prompt`, `org_id`, `project_id`,
  `labels`, `origin`, `webhooks`, `output`, `statistics`, `llmProvider` (it
  carries a secret; profiles carry references), `contextFiles`,
  `taskContextFiles`, `withDesktop`, `allowDesktopSharing`, `parentSessionId`,
  `priority` (how the caller ranks the work, not how it runs;
  [Inbox-Prioritization.md](Inbox-Prioritization.md)) and the envelope's
  `supervisor`. `sub_session_launch` is still refused from a
  tenant of a multi-tenant deployment (`refused-for-tenant`). An empty
  `agents` list (the request field is required) names no agent and sets no
  profile field; a contract that names no agent rebuilds `agents: []`. The
  request's `executionProfile` (the profile it names and its explicit
  overrides) is the launch's selection: neither a profile field nor launch
  input proper, it is carried with the input so a rebuilt request names what
  the original named.
- **Scheduled tasks**: a `task` target's payload normalizes as a
  `CreateTaskRequest`, and `timeout_secs` becomes `max-runtime`; a
  delegated-agent inbound target keeps its payload and takes its settings from
  the agent.
- **Delegated agents**: `workspace_id`, `sandbox_profile_id`,
  `workspace_template_id`, the tool scope and the two sandbox relaxation flags
  normalize; the template, owner, monthly cost budget and session concurrency
  stay with the agent.
- The local launcher's delivery switches (`create_metadata_commits`,
  `notifications`) map to `metadata-commits` and `notify-only`.

### Published revisions and bindings

Publication normalizes a launchable contract into a revision document
`{ schema-version, fields, pins }`: the workspace is stored as its `ws_`
identity (never its name), the sandbox profile is pinned to the catalog's
normalized revision (`pins.sandbox-profile = { name, revision, kind }`),
grant and requirement lists are sorted (the `standing-approvals` entries by the key of
[Standing approvals](#standing-approvals)), `description` is dropped. The
revision is `sha256:` of its RFC 8785 canonical JSON, so the same definition
is the same revision.

Revisions are stored per organization and team in
`execution_profile_revisions`; a binding (`execution_profile_bindings`, one
per consumer) pins one, and every pin is a row of
`execution_profile_binding_revisions`. Revisions and binding revisions are
immutable: a trigger refuses UPDATE and DELETE from any writer, and the hosted
request role holds SELECT and INSERT only. Editing the profile's
configuration creates a draft (it resolves to another revision); the
published revision and the bindings pinned to it are unchanged until the
draft is published and a binding is moved to it, which appends binding
revision n+1 for the writer that read n (a stale writer is refused). A stored
revision is verified against its content address when it is read.

The `extensions` field was `extras` before the Extensions rebrand. A
configuration file's `execution-profiles.<name>.extras` is read as
`extensions`, and `ah config` warns of it, naming the file and the key, as it
does for a role's retired key ([Configuration](Configuration.md)). A
published revision is never rewritten, because its id is the hash of its
document and bindings refer to it: a revision stored with `extras` is still
read, as `extensions`, and verified under its original id, and every revision
published now is written with `extensions` only. Republishing such a profile
therefore makes a new revision. Rewriting the old revisions is left to a
revision format change, if one is ever made
(`issues/2026-11-28-rewrite-the-extras-key-of-published-execution-profile-revisions-at-a-format-bump.org`).

### The origin of sudo settings

A profile, a revision or a request whose `sudo` and `sandbox.sudo` together allow
commands arms the sudo broker ([Sudo Broker](Sandboxing/Sudo-Broker.md)). The launch
runs with them only when their origin is proven; otherwise it is refused, never started
without them. All settings of both fields are judged, because each decides a part of what
runs. The refusal names the profile, the revision, the field and what to do, never the
value.

- **A live profile.** The settings came from the user, team, organization, system,
  managed or built-in layer. A server reads the organization's and team's layers only,
  so a profile of the user's file can neither be named in a task nor published there.
- **A published revision.** It records the layers of each field in
  `pins.sudo-origins`, and every one is of that list. A missing, empty or unknown entry
  proves nothing. Publishing refuses settings from any other origin, `--config`
  included. A revision that allows no command records nothing, so its id does not
  change. A revision published before the record existed is refused until the profile is
  published again; there is no transition period. A server that runs
  sessions itself names each such profile in its log when it starts: its newest revision, and one that a binding pins.
- **A request that states them** (`sudo`, `sandbox.sudo`, or an override). They count
  only for a person who may publish an execution profile in that team. The server decides
  from the credential, never from a field of the request. Anybody else gets `403` with
  the reason, and so does a launch over the control socket, which names no person. A schedule, a message or another launch that no person asks for may not
  state them; it names a published profile that has them. `POST /api/v1/sessions` accepts
  none, because its session has no contract.
- **A session.** Whatever credential it was given (session, SDK or Manager token, the
  control socket of its sandbox), it starts only launches that allow no command or that
  have exactly the settings of its own contract, whose origin must be proven too. Any
  other launch gets `422`. It
  publishes no profile that allows commands. A launch by anybody else that names a
  `parentSessionId` is held to that session's settings as well; the name gives nobody a
  right.
- **A task for a connected server.** That server sees the credential of this one, so this
  one checks who states a sudo setting, `run-as` alone included, before it sends it. A session sends neither sudo
  settings nor an execution profile there.
- **A binding.** It carries no sudo settings of its own; a contract that has them from a
  binding is refused.

The contract records the origin of each field, and `accepted` beside it when admission
took the setting from whoever asked. The right to state it is judged once, at admission.
A task that waited is judged by this record when
it is dispatched, a child by the contract it was narrowed from. A session with sudo
settings and no contract, or with other settings than its contract has, is not started.
A session that the server starts, for the first time or again, has the settings of its
contract and no others. No `AH_SUDO_*` or `AH_NET_*` variable reaches it from the server's
own environment, a Manager's launch configuration or a launch plan, and the user's `[sudo]`
does not either: when that would allow commands, the server says once, in its log and the
session's, that it is not used and where to set it. The same holds for an `ah agent start` inside the session, which finds
the variables of its session. A session placed on an enrolled executor cannot have any,
so such a task is refused.

On a single-user server every API key is the owner's, so whoever holds one may state
sudo settings.

**A server without REST authentication** cannot tell who asks, so it accepts sudo
settings in a request from nobody. A person starts `ah agent start` in a terminal or
names a profile of the organization's or team's settings. Every request to such a server may name every profile it has,
also one of a connected server. REST authentication is therefore required on a server
whose profiles allow commands and that others can reach.

### Pure preview

`POST /api/v1/execution-profiles/preview` and `ah execution-profile preview`
resolve a profile (live configuration or a published revision), explicit
overrides and an inline launch exactly as a launch resolves them, and return
the resolved fields with their origins, the pinned sandbox profile, the
workspace, the dependency closure (each repository with its reasons and
whether the grant covers it; a dependency outside the grant is a
`closure-outside-grant` error), the executor requirements, the credential
references, capabilities and standing approvals (each with every contributor
that set it and what the layers drop; what the **launch** would drop needs the
capability policy and is not part of the pure preview), the revision the profile
would publish as, and the diagnostics.

The preview is pure. The closure comes from the workspace materializer's
`plan`, run in the pure sandbox, over the resolution snapshot the preparer
recorded when it last resolved the workspace source
([Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol)):
by the commit the checkout's `HEAD` names now locally, by the enrolled commit
on a server. It never calls `resolve` (which fetches); a source nobody
resolved yet, and a checkout whose `HEAD` moved since it was last resolved (a
stale snapshot, which is never planned from), yield a `closure-unavailable`
warning instead of a closure. The server counts the
effects a launch performs where they happen (`ah_rest_server::side_effects`:
task creation, clones, process starts, credential release, subscriptions);
the preview moves none of them.

## Admission

✓ (WA5) Every launch the server performs is admitted through one
path (`ah_rest_server::admission`, with its pure half in
`ah_execution_profiles::admission`):

1. **Resolve.** The launch's settings resolve to one contract exactly as a
   preview resolves them: the profile it names (`CreateTaskRequest.executionProfile
{ profile?, revision?, overrides? }`, its layers in the launch's
   organization, team and inline workspace scope, or a pinned published
   revision), the explicit overrides, then the inline fields. A child launch
   (an SDK sub-session, an operation's session) is narrowed from its parent's
   admitted contract instead (`narrow_child`).
2. **Authorize** against what holds now: the workspace is one of the caller's
   team and not unenrolled; the sandbox profile resolves in the catalog and
   is pinned to its revision; no untrusted-tier layer set a confinement field; the
   origin of its sudo settings is proven
   ([The origin of sudo settings](#the-origin-of-sudo-settings));
   when the contract names projects, the dependency closure — planned purely
   from the workspace source's recorded resolution snapshot, never by
   fetching — lies within the repository grant (a dependency outside it is
   `closure-outside-grant`, naming the repository and why it was added, and
   nothing is cloned or created), and every credential the materialization
   needs is released by the contract's `credential-refs`
   (`credential-not-released`; an unset `credential-refs` releases nothing).
   Placement (fleet assignment, the executor feature matcher) and spending
   rights (the spend ceiling and its reservation) are authorized by the launch
   paths that own them, on the request rebuilt from the contract, before
   anything exists. A launch a binding started (a schedule, a conversation
   channel; a child is its parent's) is refused first when the binding's
   ledger is exhausted ("Binding budgets" below). A refusal is `422` with
   `{ error: "admission_refused",
detail, diagnostics }`.
   The repository LLM policy (`RAR3`) is part of the same resolution, not a
   second check: when the launch carries `LaunchSettings::repo_llm_policy`,
   `resolve_contract` adds a `disjoint-repository-llm-policy` error
   diagnostic and `seal` refuses it with the other diagnostics. The server
   does not see the requester's checkout, so it resolves the policy after
   planning the dependency closure, from that closure, the resolved
   configuration layers and the account labels the launching executor
   reports (`configured_accounts`, `{ agent, name, provider }`, no secret
   material; `RAR6`); a launch that reports no accounts leaves the policy
   unresolved on the server, and the launching client still enforces it at
   credential selection.
3. **Persist before dispatch.** The sealed contract is stored
   (`execution_contracts`, immutable) before the task row exists and before a
   session is published to the executor, which may claim a session from its
   cache before the session's own row is written.

The persisted record is an `ExecutionContractRecord`: the `ExecutionContract`
— schema version, profile and pinned revision, the normalized fields (the
workspace as its `ws_` identity, grant and requirement lists sorted), the
workspace, the pinned sandbox profile, the closure with each repository's
commit and reasons, the grant references (repositories, capabilities,
credential references, the credentials released to materialization), a
child's launch slot, the repository LLM policy when the resolution made one
(`llmPolicy`: `governedRepositories`, `allowedProviders`, `allowedAccounts`,
`associatedAccount`; a child carries its parent's forward), the contraction
of a session started from a named starting point (`contraction`: the
remaining and removed repositories, the cache artifacts removed or rebuilt,
the reason and, when admission chose it, each removed repository's reason
(`removalReasons`); an empty one for a session over the full selection; [Named
Starting Points](Named-Starting-Points.md#a-contracted-session-nsp4)), and the policy
revision (`sha256:` of the admission rules and the configuration pins in
force) — content-addressed by `digest`
(`sha256:` of its RFC 8785 canonical JSON). Caller-owned facts are outside the
contract: who launched (`caller.kind`: `manual`, `schedule`,
`delegated-agent`, `sub-session`, `operation`, `conversation`, `manager`, and its
`reference`), the
field origins, the idempotency key, the task, session and parent contract. So
**equivalent settings from any caller have the same digest**.
`GET /api/v1/tasks/{id}/execution-contract` and
`GET /api/v1/sessions/{id}/execution-contract` read them back.

**Retries.** `POST /api/v1/tasks` honours `Idempotency-Key`: a key that has a
contract is a retry, answered from the contract it was admitted under —
`200` with the original task when it exists, or the task created under the
persisted contract when the launch stopped before its task existed. Changed
configuration defaults do not apply to a retry; a key reused for a different
request is `409`. A key is the launching principal's in its team: a key
already used by another team or principal is `409` too, and the answer names
neither that launch nor its contract. The server keeps a key for at least
7 days after it admitted the launch. A client must not rely on a longer time:
once a server has dropped a key, the same request under it is a new launch.
A key the server made for a launch of its own (a schedule's run, a conversation
dispatch, a supervised launch) is kept for as long as the server may still
repeat that launch.
_Design choice, 2026-12-27._

**Dispatch.** When the executor launches a session it reads the session's
contract (its own, or its task's — through the store's cache binding while
the session's row is not written yet) and re-checks the grants in force: the
workspace still the team's and not unenrolled, the launching principal still
an active member of the team, and, for a contract resolved from a live
profile, every repository, capability and credential reference it holds still
granted by the profile as it resolves now. A grant revoked while the launch
waited is a `grant-revoked` refusal on the session's record; the persisted
contract is a record of what was admitted and never revives a grant. A
grant the contract was admitted with unconstrained (the profile left it unset)
that the profile now sets is revoked as well: the run would otherwise hold
more than the profile grants now. The executor reads the contract and makes
these checks in the session's organization's signed request transaction, not
on the background worker login it otherwise runs on: on hosted PostgreSQL
the request role is the one holding SELECT on `execution_contracts`,
`workspaces` and `team_members`. Under a
contract the sub-session envelope the executor renders is the contract's
`sub-sessions` field (the task row contributes only the supervisor channel,
which is bound at launch).

**Callers.**

| Caller                                  | Adapter                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /api/v1/tasks` (CLI, WebUI, SDKs) | caller `manual`; `ah task` and `ah exec` (its workflow task) name the enrolled workspace (`workspace.id`) when this machine's record of it is in force and the task goes to the local daemon                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Scheduled task                          | a `Task` target is created in process through the same path: caller `schedule`, reference `<schedule>/<run>`, idempotency key `scheduled-task-run:<run>`, `timeout_secs` as `max-runtime`                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Delegated agent                         | `SessionManager::with_admission`: a new session's contract (caller `delegated-agent`, reference `<agent>/<scope key>`) is persisted, keyed by the session's label, before anything is materialized, and the session is provisioned from it; the concurrency cap is checked first, and the template, owner, monthly budget and concurrency stay the agent's. ⚠ The REST server does not construct a delegated-agent session runtime yet ([Delegated Agent Layer](Delegated-Agent-Layer.md)), so no delegated-agent session launches in a served deployment; the runtime must be built `with_admission` when it lands |
| SDK sub-session                         | narrowed from the task's contract (caller `sub-session`), `spawnSession.execution` and `launchSlot` resolved against it ([Task Orchestration SDK](Task-Orchestration-SDK.md#the-sub-sessions-execution-contract))                                                                                                                                                                                                                                                                                                                                                                                                    |
| GW1 session operation                   | its session's contract (caller `operation`, reference the operation id); the `task_operations` record names it (`executionContract`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Conversation dispatch                   | an inbound chat message becomes a task through the same path ([External Conversation Routing](External-Conversation-Routing.md#conversation-dispatch)): caller `conversation`, reference `<channel>/<conversation>/<message>`, the dispatch as its idempotency key and the channel (`conversation:<channel-id>`) as its binding; the settings come only from the channel's registration (`execution_profile`), never from the message text                                                                                                                                                                           |
| Manager session                         | ☐ Proposed: a session the server spawns for one evaluation of the Manager ([Manager Agent](Manager-Agent.md#the-seed-fixed-order-append-only-fm-req22), "the fresh spawn host") is created in process through the same path: caller `manager`, reference `evaluation`, in the default organization as its owner on a single-user deployment; its settings come only from the server's Manager configuration (`manager.agent`, `manager.model`), its prompt only from the seed and the event; it has no idempotency key and no binding, so no binding budget counts it                                                |

## Planned Changes

### Configuration and revisions

Add `[execution-profiles.<name>]` to the existing configuration schema. Bindings
select `execution-profile` and may declare schema-validated execution overrides.
A profile requests resources; it is not an authorization grant. Existing scope
precedence, pins, and the security policy floor apply.

```toml
[execution-profiles.issue-triage]
workspace = "product-workspace"
projects = ["frontend"]
repositories = ["frontend", "shared"]
sandbox-profile = "restricted-container"
starting-point = "clean-build"
capabilities = ["issues.read", "issues.comment"]
credential-refs = ["issue-tracker-bot"]
agent = "triage-agent"
budget = { unit = "usd", total = 5.0 }
max-runtime = "30m"

[triggers.new-issue]
enabled = true
source = "http-webhook"
mode = "per-event"
workflow = "triage"
revision = "published-revision-id"
execution-profile = "issue-triage"
credential = "issue-tracker-webhook"
concurrency = "queue"
```

`workspace` names an enrolled workspace by its ID or by its name within the team;
the stored revision records the ID. `budget` has the shape of the existing
`TaskBudget` (`unit` is `tokens` or `usd`, default `tokens`). `max-runtime`
subsumes the scheduled-task `timeout_secs` and the task timeout. The trigger's
`credential` authenticates the event source and belongs to the binding
([Trigger Bindings](Trigger-Bindings.md#definition-and-configuration)); the
profile's `credential-refs` are released to the run. The two are never
interchangeable.

**Concurrency is owned by the caller, not the profile.** A profile describes one
run; how many runs may overlap depends on what starts them. Trigger bindings keep
`concurrency`, schedules keep `concurrency_policy`, delegated agents keep
`session_max_concurrent`, and persistent agents have exactly one session by
definition ([Persistent Agents](Persistent-Agents.md#lifecycle)).

✓ The capability vocabulary (`issues.read`, …) is defined above ("Capability
vocabulary"), scoped to the operations that connectors and integration bridges
already expose; unknown capability names are rejected.

Names select effective configuration; publication stores an immutable normalized
profile revision and resolved sandbox/workspace/workflow asset references.
Durable bindings pin that revision. Edits create drafts; activating an update
records a new binding revision. Graph nodes and child sessions may narrow the run's resources but
cannot widen its envelope: repositories, capabilities, credential references and
network allowances must be subsets of the parent's; executor requirements may only
be added; a child budget is carved out of the parent's remaining budget, and
`max-runtime` cannot exceed the parent's remaining runtime. Budget accounting
includes child operations/sessions. A run's own budget is the per-task one
(`ah-rest-server/src/budget.rs`); the cross-run budget of a binding is the
ledger below.

### Binding budgets

✓ (WA5) A **binding** starts launches on its own: a schedule
(`schedule:<id>`) or a conversation channel (`conversation:<channel-id>`, the
channel's `channels` row id, so each bot of an organization has its own
ledger; the channel type for a registration without a row). Admission records the binding on each launch's contract record (caller-owned,
outside the digest), and a child launch narrowed from it (an SDK sub-session,
an operation's session) inherits its parent's. A delegated agent is not a
ledger binding: it keeps its own monthly budget and concurrency.

A binding may carry a **lifetime spend ceiling with explicit top-ups**
(`binding_budgets`; `GET|PUT|DELETE /api/v1/binding-budgets/{binding}`,
organization owner or operator): raising `total` is the top-up, and nothing
resets per period. Only the ceiling is stored. The ledger
(`ah_rest_server::binding_ledger`) is derived on every read from the sessions
of every task admitted under the binding, child sessions included (a child is
a session its task admitted a child contract for), by the same derivation as
a task's own budget, so it survives a restart and no reservation can leak:
`spent`, `childSpent`, `remaining = total - spent`, and `exhausted` once
`remaining <= 0` (or when some usage cannot be priced in the unit).

**Exhaustion refuses the next launch, never the running work.** Admission
refuses any further launch of an exhausted binding before resolving anything
(`422`, diagnostic `binding-budget-exhausted` naming the binding, its spend and
its ceiling), its children included; a schedule occurrence fails its run with
the refusal and a conversation message is answered with it. Sessions already
running keep running and stay listed as the ledger's `unfinishedObligations`
(task, session, status, whether it is a child) until they finish, so what is
still owed stays visible.

### Shared launch contract

| Fields                                               | Contract                                                                                                                                                                                  |
| ---------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Workspace, projects, repositories                    | Explicit membership and access modes; resolve materializer dependency closure and starting-point selection. Workspace may be omitted for workflows needing only tools or accounting data. |
| Sandbox profile, starting point, working-copy mode   | Reuse the sandbox-profile catalog ([Sandbox Profiles](Sandbox-Profiles.md), SBP-M2) and filesystem providers; never downgrade silently when placement fails.                              |
| Agent, model, prompt/policy resources                | Versioned references using normal prompt assembly and enabled practices.                                                                                                                  |
| Capabilities, credentials references, network policy | Requested tools, data resources, operations, and egress; credentials references carry no secret values.                                                                                   |
| Executor requirements, fleet, resource limits        | Existing placement matcher and execution isolation envelope.                                                                                                                              |
| Runtime and cost limits                              | Per-run `max-runtime` and `budget`, with shared child accounting; exhausted budgets leave unfinished obligations visible. Concurrency stays with the caller (above).                      |
| Delivery and approvals                               | Existing branch/PR/artifact delivery and action-specific approval policies; no grant implied by delivery settings.                                                                        |

Projects describe materialization; repository grants bound what is visible and
writable. Compute the dependency closure before admission and show added repos
with their reason. A dependency outside the grant is a refusal requiring an
explicit configuration change, not a silently widened grant.

✓ (NSP5) **A launch from a named starting point**
(`executionProfile.namedStartingPoint`): admission reads the starting point's
current publication and offers the largest selection of its closure the
launch's agent is admissible on by the repository LLM policy below (each
candidate decided by the same `resolve_session_llm_policy`), refuses a
selection that would cut a dependency (`contraction-cuts-dependency`, naming
each `repository → dependency` edge), refuses a declined offer
(`contraction-declined`, the offer in the message) and an unknown or
unprepared starting point (`unknown-starting-point`), resolves the policy over
the offered selection with the history the launch inherits
(`inheritsFromSession`, and the session the server records the launch as
forking from), and seals the contraction record. The algorithm and its
guarantees are in [Named Starting Points](Named-Starting-Points.md#eligibility-at-admission-nsp5).

**Hosted named-starting-point launches amend RAR6's trust model
(NSP-REQ12, developer decision 2026-11-20).** For a launch from a named
starting point on a hosted executor (the server's own executor, which prepares
the view as an access boundary), admission does not take the accounts from the
caller: it decides the contraction from the accounts the server holds for the
launch's agent (the active accounts of the daemon's credential registry,
`ServerConfig::credential_registry`, which the executor's agent selects from),
and the caller's `configuredAccounts` labels only narrow that set (matched by
agent and name; a reported provider is not trusted). A launch whose accounts
the server cannot determine is refused (`session-accounts-undetermined`:
the launch brings its own `llmProvider` credential, names no single known
agent, or the server holds no registry or no active account of the agent), and
reported labels naming none of the server's accounts are refused
(`reported-accounts-not-held`); neither is admitted on the full selection. The
history rule reads the server's lineage (a task's `parentSessionId`, recorded
as the session it forks from, followed transitively through every session the
server records as a parent, fork origin or continued session) as well as the
declared `inheritsFromSession`, which can only add history; a session of the
lineage whose exposure the server cannot determine refuses the launch
(`session-history-undetermined`) instead of counting as an empty history. RAR6's own rule below (a launch that reports no
accounts leaves the policy unresolved on the server) stays in force for every
other launch, and **unchanged** are developer-machine contraction (a focus aid,
not an access boundary) and RAR6's client-side enforcement at credential
selection, which remains what keeps the agent on an account admitted on the
repositories of its view.

✓ (`RAR3`) From the resolved repository closure (`GovernedRepos(S)`, the union of the
remaining list of repositories visible to the run after project selection,
parent-session narrowing, or Manager workspace reduction and any
`HistoryExposedRepos(S)` inherited from a parent transcript; _Serves: `RAR-REQ1`,
`RAR-REQ2`, `RAR-REQ3`, `RAR-REQ4`_), `resolve_contract`
(`crates/ah-execution-profiles/src/contract.rs`) computes the run's **effective
LLM provider and account policy**: the intersection of `allowed-providers` and
`allowed-accounts` across every repository in `GovernedRepos(S)`, combined with
matching `[[credentials.routing.rules]]` from trusted scopes
([Credentials Management → Repository-Scoped Provider and Account Routing & Restrictions](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions)).
Untrusted repository scopes may only narrow this set, never widen a trusted rule
or pin. If the resulting provider or account intersection is empty for the
profile's selected agent (and the run is not a Manager entering manifest-only
triage mode per `RAR-REQ5`), admission and `execution-profile preview` refuse
with a `disjoint-repository-llm-policy` (`DisjointRepositoryLlmPolicy`)
diagnostic that lists the conflicting repositories and their rule origins.

Implementation (`RAR3`): `LaunchSettings::repo_llm_policy`
(`ah_execution_profiles::session_policy::RepoLlmPolicyInputs`: the workspace members with
their `[repo.llm-policy]` layers, the members parked in `<session-root>/.ah-parked/`, the
inherited history, the session role, the routing and `[manager_agent.llm-policy]` layers and
the configured accounts) makes `resolve_contract` derive `RemainingRepos(S)` (members not
parked and inside the `repositories` grant) and record `remaining_repositories`,
`history_exposed_repositories` (the inherited set plus the remaining repositories, i.e.
`GovernedRepos(S)`, which a fork or resume inherits), `parked_repositories`,
`manifest_only_triage`, `allowed_providers`, `allowed_accounts` and `associated_account`
(the requested account when permitted, else the profile agent's highest-ranked permitted
account) on `ResolvedExecutionContract`. A refusal is `ContractError` (on
`llm_policy_error`) plus a `disjoint-repository-llm-policy` error diagnostic on
`repositories`, so `launch_request` (admission) and the local
`ah execution-profile preview` refuse it. The server-side `POST /execution-profiles/preview`,
publish and launch admission (`RAR6`) hold no credential account registry and no view of
the executor's session root, so the caller reports its accounts as labels
(`PreviewConfiguredAccount`, `configured_accounts`) and the server resolves the policy
against the planned closure with no parked or history-exposed members. A launch from a named
starting point is the exception (NSP-REQ12, above): its accounts are the server's and the
caller's labels only narrow them.
`restore_parked_repository_in_place` always refuses a parked repository
(`parked-repository-restore-rejected`): expansion is a new preparation, and the refusal
also reports when the expanded governed set would be disjoint from the session's bound
account.

Resolve profile + permitted binding overrides once through the normal configuration
engine, then authorize the resulting contract. Collection fields have schema-defined
replace/narrow semantics; security grants are intersected, never accumulated by
merging configuration lists. Check tenant/workspace ownership, current principal
permissions, connector grants, credential release, policy pins, executor features,
repository LLM provider/account eligibility, and spending authorization. Return
field-level diagnostics and origins.

Persist a `ResolvedExecutionContract` with profile/binding revisions, normalized
fields, repository commits, `governed_repositories`, effective LLM
`allowed_providers` and `allowed_accounts` (plus the bound `associated_account`),
capability/credential grant references, policy revision, and launch idempotency
key before dispatch. Retries, crash recoveries, forks, and cross-executor
migrations recover it rather than reading new defaults, preserving the session's
`associated_account` for prompt-cache affinity and enforcing the repository
policy on any runtime credential switch. Current revocation/policy restrictions
govern dispatch and privileged operations; a historical snapshot cannot revive a
grant. A paused invocation may explicitly migrate at a safe checkpoint with
changed evidence recorded.

### Caller adapters

| Caller                        | Owns outside the execution profile                                                                                               |
| ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| Manual task/workflow          | Explicit invocation input and user-selected per-run overrides.                                                                   |
| Scheduled task                | Calendar, timezone, misfire and occurrence identity; includes practice-owned schedules.                                          |
| Delegated agent               | Template, owner, monthly cost budget and session concurrency.                                                                    |
| Messaging/email/issue handler | Install, sender identity binding, attention rules, thread context, reply destination and session reuse.                          |
| Webhook/event binding         | Connection, source authentication, filter/mapping, delivery identity and backlog.                                                |
| Persistent agent              | Feed, consumption checkpoint, ownership lease, aliases, fork mode and retirement.                                                |
| Voice app trigger             | Endpoints and room binding, trigger words, the verifier, the speaker gate and the authority level ([Voice Apps](Voice-Apps.md)). |

The first four exist today and are adapted first (WA5), together with the session
operations of [Graph Workflows](Graph-Workflows.md) GW1, which already admit
through the SDK's sub-session creation; ✓ all of them are adapted
("Admission" above). Graph workflow operations (GW2), webhook
bindings ([Trigger Bindings](Trigger-Bindings.md), GW8) and persistent agents
([Persistent Agents](Persistent-Agents.md), EP11) are themselves planned; each
adopts the profile when it lands (WA5b). Until then a practice-owned
schedule or persistent agent launches with its Extension's principal and the
default task profile, as [Enabled Practices](Enabled-Practices.md) states.

A message sender's authenticated network identity is resolved through existing
conversation bindings before execution; it cannot supply a profile, tenant,
credential, or permission in message text. Human commands may alter configuration
only through the authenticated configuration API and its existing permissions.
A webhook can feed a conversation adapter; route it through the same event receipt,
not a second independent launcher. Preserve conversation output ordering, draft
approval, and outbound effect receipts.

Fresh runs use the activated contract. A persistent agent or reused conversation
session retains its pinned contract until explicit restart/migration; revocation
immediately restricts further privileged actions. Resume does not create a new
periodic run or reset spend. Profile changes do not reset feed cursors or duplicate
messages. Coordinator profiles retain their messaging-only role; using this schema
does not grant file-editing authority. Accounting agents select their own declared
data/tools and need not materialize source repositories.

### API and WebUI

Use scoped configuration fragments for profile CRUD, with schema versions, ETags,
origins, and immutable publication references. Add a shared pure preview endpoint
that returns resolved fields, policy constraints, dependency closure, required
connections/executor features, and diagnostics without cloning, scripts, token
release, subscriptions, or task launch. Live connection tests are explicit actions.

Every caller editor embeds the same execution panel: workspace/projects/repos,
sandbox, agent/model, capabilities/connections, budgets, and delivery. Show inherited
values, overrides, origins, required authorization, and availability. Linking a
profile and copying it into an independent draft are distinct operations. Show
which bindings use a profile before activating a revision.

### Compatibility and implementation

Unify the existing launch paths into one versioned contract rather than adding
another launch engine. Today there are at least six, with different field sets:
`CreateTaskRequest` (REST), `CreateSessionRequest` and the SDK's sub-session
creation, the CLI's `TaskCreateArgs` and the local `CreateTaskParams`, scheduled
tasks (which store a `CreateTaskRequest` as opaque JSON), delegated-agent templates,
and conversation dispatch. Conversation dispatch (`RealAgentHandler` behind
`MessageHandler` in `ah-rest-server/src/channel_inbound.rs`) started an agent
process directly and never created a task, so adapting it meant moving it onto
ordinary task creation, not adding a field: ✓ (WA5) `RealAgentHandler` is
gone, and `ah_rest_server::conversation_dispatch::ConversationTaskHandler`
creates a task through admission for every inbound message
([External Conversation Routing](External-Conversation-Routing.md#conversation-dispatch)).
Adapt manual CLI/REST creation, scheduled-task
launch settings, delegated-agent templates, conversation dispatch and the existing
session operations first; adapt graph workflow operations, trigger bindings and
persistent agents as those land. Preserve existing APIs: old inline fields
normalize into an anonymous resolved profile. Ambiguous inline/profile duplicates
are rejected unless the command explicitly defines them as overrides.

Existing bindings retain behavior and grants during migration; do not activate
new automations or convert personal credentials to organizational credentials.
Advertise capability support; clients reject unsupported profile references before
resources are created. The product owns schema/resolution/admission; the platform
owns hosted connections, delegation, managed ingress, and its editor integration.

## Key Integration Tests

Items marked ✓ are covered by passing tests (WA4); the rest are planned. The
campaign file lists each test with its assurance fields.

- ✓ Property tests over the resolver: security grants (repositories, capabilities,
  credential references) are intersected and never accumulated by merging layers;
  collection fields follow their declared replace/narrow rule.
- ✓ Inline-field normalization: every existing `CreateTaskRequest`, scheduled-task
  payload and delegated-agent template in the test corpus normalizes to an
  anonymous profile whose resolved contract launches identically.
- ✓ Preview purity: preview against a server with counters on cloning, script
  execution, token release, subscriptions and task creation leaves every counter
  at zero (and a control call that does launch moves them).
- ✓ One admission-parity test per adapted caller, comparing its resolved
  contract with the manual launch of the same settings (schedule, delegated
  agent, SDK sub-session, GW1 operation, conversation dispatch).
- ✓ Negative tests: a child requesting a wider repository, capability or
  budget; a grant revoked while a launch waits; a closure outside the grant; a
  retry recovering its persisted contract; message text naming a profile,
  tenant, credential or permission (the same change through the channel's
  authenticated registration takes effect).
- ✓ A binding's ledger counts its tasks' child sessions; an exhausted binding
  refuses its next occurrence and its next child while the running sessions
  stay listed as unfinished obligations, and a top-up admits again.
- ✓ Confined materializer fetches: a fixture materializer writing outside the
  cache or staging directory, reaching the network without `network.fetch` or
  asking for an unreleased credential fails each attempt, while the plain Git
  adapter fetches a repository behind a released credential.

## Open Questions

- The capability vocabulary is product-owned and closed today (WA4). Should
  Extensions contribute names per connector, with the product owning only the
  namespace rules?
- Decided (WA5): a binding-level budget is a lifetime ceiling with explicit
  top-ups ("Binding budgets"), not a per-period reset like a delegated agent's
  monthly budget. Should a periodic reset be offered as an option when a
  binding kind needs one?

## Acceptance Criteria

- Equivalent launch settings from all caller types resolve to the same contract.
- Pins, scope conflicts, unauthorized dependency closure, placement, and revocation
  fail consistently across CLI, REST, WebUI, and child workflow operations.
- Profile edits preserve active-run evidence, message ordering, persistent cursors,
  schedule occurrence IDs, and budgets across restart.
- Existing inline task/schedule/delegated-agent APIs retain their launch behavior.

## Related Specifications

- [Configuration](Configuration.md)
- [Workspace Repositories](Workspace-Repositories.md)
- [Graph Workflows](Graph-Workflows.md)
- [Trigger Bindings](Trigger-Bindings.md)
- [Scheduled Tasks](Scheduled-Tasks.md)
- [External Conversation Routing](External-Conversation-Routing.md)
- [Delegated Agent Layer](Delegated-Agent-Layer.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Persistent Agents](Persistent-Agents.md)
- [Sandbox Profiles](Sandbox-Profiles.md)
- [Implementation campaign](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org)

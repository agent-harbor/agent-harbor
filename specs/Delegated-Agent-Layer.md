---
title: Delegated Agent Layer
status: Draft
last_updated: 2026-10-09
---

# Delegated Agent Layer

## Summary

A **Delegated Agent** is an agent that the Manager Agent has delegated
a narrow external mission to, operating under tightly scoped
permissions on a per-session sandbox. The canonical use cases:

- A **marketing agent** that promotes a product on Mastodon, Bluesky,
  Reddit, and Threads using curated product documentation, with all
  generative posts requiring human approval.
- A **community engagement agent** dispatched to a third-party Discord
  server, allowed to answer questions about a topic from a public
  documentation snapshot but unable to leak internal information.
- A **support agent** that responds to first-line questions in a
  customer Slack channel, with autonomous reactions and
  draft-for-approval generative replies.
- A **scout agent** that monitors a feed (a tag, a subreddit, a list
  of accounts) and reports interesting activity back to the Manager
  Agent without ever posting publicly.

The Delegated Agent layer is **orthogonal to**
[AMPA](Agent-Messaging-and-Presence-Adapters.md): AMPA is the
transport that lets an agent talk to a platform; the Delegated Agent
layer is the policy + content + execution scope under which a
constrained agent operates while using that transport. The same
delegated-agent configuration works whether the underlying adapter
talks to Discord via an API or to Mastodon via UI automation.

## Goals

- Make internet-facing agents safe by default: each delegated agent
  runs in a separate per-session sandbox with a pre-populated
  workspace, an explicit tool allowlist, and a configurable
  draft-approval workflow.
- Drive behavior from `AGENTS.md` and curated workspace files — not
  from a DB-stored system prompt — so authoring delegated-agent
  behavior is the same skill as authoring manager-agent behavior.
- Reuse AH's existing primitives (workspace, AGENTS.md, sandbox
  profiles, executor capability advertisement, AMPA, Notification
  Routing) instead of inventing parallel mechanisms.
- Provide a REST surface the Manager Agent uses to create, configure,
  inspect, and pause delegated agents — including ergonomic
  high-level tools the manager calls from chat.
- Make session lifetime short and per-thread: every external
  conversation gets a fresh sandbox-bound runtime that expires; state
  lives in the host-owned audit log, recoverable via a self-reflection
  tool.
- Be universal: the same model serves a marketing agent on Mastodon,
  a scout agent in a third-party Discord, and a support agent on
  the operator's own Slack.

## Non-Goals

- Replacing AMPA. Delegated agents use AMPA installs as their network
  endpoints unchanged.
- Replacing the sandbox profile catalog. Delegated agents reference
  profiles in the existing
  [Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md).
- Replacing the workspace model. Delegated-agent sessions are
  populated by the workspace template into a regular AH workspace
  directory.
- Adding a retrieval / RAG layer. Knowledge is materialized as files
  in the workspace; the LLM reads them through normal file-read
  tools.
- A separate notification model. Draft approvals and policy alerts
  publish via
  [Notification Routing](Notification-Routing.md).
- A separate agent runtime. Delegated agents run the same LLM-driven
  agent runtime as manager agents; only the tool surface, knowledge
  scope, and sandbox differ.

## Relationship to existing systems

| Existing system                                                                                          | How Delegated Agent Layer uses it                                                                                                                                                                                                        |
| -------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [AMPA](Agent-Messaging-and-Presence-Adapters.md)                                                         | Each delegated agent declares an allowlist of `chat_org_installs` IDs as its network endpoints. Outbound goes through the adapter; the adapter is unchanged.                                                                             |
| [Executor Enrollment § 6.8 Capability Advertisement](Executor-Enrollment.md#68-capability-advertisement) | A session's sandbox is placed on an executor that advertises the required features (e.g. `browser.automation@v1` for a UI-automation adapter, `messaging.imessage` for an iMessage scout).                                               |
| [Sandbox Profiles](Sandbox-Profiles.md)                                                                  | `sandbox_profile_id` references an existing profile catalog entry; the default for internet-facing delegated agents is a VM-class profile with a restricted network egress allowlist.                                                    |
| Workspace model (see [Workspaces.md](Workspaces.md))                                                     | The session's workspace is a regular AH workspace directory pre-populated from the delegated agent's `workspace_template`.                                                                                                               |
| `AGENTS.md`                                                                                              | The canonical behavior spec for a delegated agent. Lives in the workspace alongside other curated documents.                                                                                                                             |
| [Notification Routing](Notification-Routing.md)                                                          | Draft approvals, policy alerts, "agent stuck" notifications, and engagement filter rejections are published as `Notification`s. The delegated agent's `approval_routing` is a per-agent override scope on top of the user/tenant scopes. |
| [Manager Agent](Manager-Agent.md)                                                                        | Owns delegated agents (CRUD), authors `AGENTS.md`, configures `workspace_template`, approves drafts when configured as the approver.                                                                                                     |
| [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — Human Feedback                           | Re-used as the response-collection primitive; draft approvals are one `NotificationKind`.                                                                                                                                                |
| Audit log / observability                                                                                | Every delegated-agent event (inbound, tool call, outbound, draft, approval, policy violation, sandbox event) appends to `delegated_agent_audit_log`.                                                                                     |

## Architecture

```
┌─────────────────────────────────────────────────────────────────────┐
│  Manager Agent  (full workspace access)                               │
│                                                                       │
│  Authors workspace_template (AGENTS.md, docs).                       │
│  Configures scopes via REST.                                          │
│  Approves drafts via Notification Routing.                            │
└────────────────────────────┬────────────────────────────────────────┘
                             │
                             │   REST: /api/v1/delegated-agents
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Delegated Agent Configuration (DB)                                   │
│                                                                       │
│   scopes: knowledge, tools, monitor, output, identity                 │
│   sessions: thread | burst | single, TTL                              │
│   sandbox_profile_id, workspace_template_id                           │
│   approval_routing (overrides user/tenant Notification Routing)       │
└────────────────────────────┬────────────────────────────────────────┘
                             │
                             │   Inbound from AMPA → engagement_filter
                             │                    → session resolver
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Session Runtime (per-thread / per-burst, ephemeral)                  │
│                                                                       │
│   Sandbox (VM | container | restricted_local)                         │
│   ├── Workspace materialized from workspace_template                  │
│   │   ├── AGENTS.md                                                   │
│   │   ├── docs/...      (curated knowledge)                           │
│   │   ├── tone-guide.md                                               │
│   │   └── notes/        (ephemeral scratch)                           │
│   │                                                                   │
│   ├── Tool Gateway (enforces tool allowlist + filters)                │
│   ├── LLM (sees only allowlisted tool descriptions)                   │
│   └── Self-Reflection Tool (audit-log query)                          │
└────────────────────────────┬────────────────────────────────────────┘
                             │
       ┌─────────────────────┼─────────────────────┐
       │                     │                     │
       ▼                     ▼                     ▼
   AMPA install         Audit Log         Notification Routing
   outbound/send        (host-owned       (draft approvals,
   ↓                    append-only)      policy alerts,
   Network                                attention requests)
```

## Configuration model

```rust
pub struct DelegatedAgent {
    pub id: DelegatedAgentId,
    pub org_id: TenantId,
    pub workspace_id: WorkspaceId,
    pub name: String,
    pub purpose: String,
    pub created_by_ah_user_id: AhUserId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub status: DelegatedAgentStatus,

    // Execution
    pub sandbox_profile_id: SandboxProfileId,
    pub workspace_template_id: WorkspaceTemplateId,

    // Session lifecycle
    pub session_scope: SessionScope,
    pub session_ttl_secs: u32,
    pub session_max_messages: u32,
    pub session_max_concurrent: u32,

    // Tool scope
    pub ampa_adapter_installs: Vec<ChatOrgInstallId>,
    pub custom_tools_per_adapter: HashMap<ChatOrgInstallId, Vec<String>>,
    pub network_agnostic_tools: Vec<String>,
    pub external_mcp_tools: Vec<String>,
    pub self_reflection_tool_enabled: bool,
    pub self_reflection_scope: SelfReflectionScope,
    pub self_reflection_max_lookback_days: u32,

    // Monitor / engagement
    pub feeds: Vec<MonitorFeed>,
    pub mention_triggers: Vec<MentionTrigger>,
    pub follow_list: Vec<FollowTarget>,
    pub rate_inbound_per_hour: u32,
    pub engagement_filter: EngagementFilter,

    // Output policy
    pub outbound_policy: OutboundPolicy,
    pub output_filters: Vec<OutputFilter>,
    pub rate_outbound_per_hour: u32,
    pub rate_outbound_per_day: u32,
    pub rate_outbound_per_target_per_day: u32,
    pub cost_budget_per_month_usd: f64,

    // Identity (per-network rendering)
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub bio: Option<String>,
    pub cannot_impersonate: Vec<String>,

    // Audit
    pub audit_log_level: AuditLogLevel,
    pub audit_retention_days: u32,
}

pub enum DelegatedAgentStatus { Active, Paused, Revoked, Quarantined }

pub enum SessionScope { Thread, Burst, Single }

pub enum SelfReflectionScope {
    OwnThreadsOnly,        // restricted to scope_key
    OwnActivity,           // all of this delegated agent's history
    OwnTenantHistory,      // includes other delegated agents in the tenant (rare)
}

pub struct MonitorFeed {
    pub install_id: ChatOrgInstallId,
    pub kind: FeedKind,
    pub identifier: String,         // hashtag, account handle, project id, etc.
    pub poll_interval_secs: Option<u32>, // for poll-mode adapters
}

pub enum FeedKind {
    Hashtag, Account, Stream, Topic, Repo, Mentions, ListMembers
}

pub struct MentionTrigger {
    pub install_id: Option<ChatOrgInstallId>, // None = any install
    pub pattern: TriggerPattern,
    pub case_sensitive: bool,
}

pub enum TriggerPattern {
    Substring(String),
    Regex(String),
    BotHandle, // platform-native @-mention
    Keyword { word: String, fuzzy: bool },
}

pub struct FollowTarget {
    pub install_id: ChatOrgInstallId,
    pub identifier: String, // user handle, account, group
}

pub struct EngagementFilter {
    pub min_author_reputation: Option<i32>,        // network-defined score
    pub min_author_age_days: Option<u32>,           // account age
    pub min_followers: Option<u32>,
    pub block_authors: Vec<String>,                 // platform user ids
    pub block_keywords: Vec<String>,
    pub allowed_languages: Option<Vec<String>>,
    pub spam_classifier_threshold: Option<f32>,    // 0.0-1.0; reject if score > threshold
    pub custom_rules: Vec<EngagementRule>,         // ad-hoc per-tenant rules
}

pub enum OutboundPolicy {
    /// Send autonomously; output_filters still apply.
    Autonomous,
    /// All outbound queues as a draft for human approval.
    DraftForApproval { approver_user_ids: Vec<AhUserId>, approval_timeout_secs: u32 },
    /// Hybrid: reactions/likes/follows autonomous; generative posts draft.
    Hybrid {
        autonomous_kinds: Vec<OutboundKind>, // e.g. ["reaction", "follow", "boost"]
        approver_user_ids: Vec<AhUserId>,
        approval_timeout_secs: u32,
    },
}

pub enum OutboundKind {
    Post, Reply, Mention, Reaction, Boost, Like, Follow, Vote, Edit, Delete
}

pub enum OutputFilter {
    /// Block outbound containing PII patterns (SSN-like, credit-card-like, etc.).
    PiiPattern { redact_or_block: RedactOrBlock },
    /// Block outbound containing internal-only URLs.
    InternalUrlBlocklist { domains: Vec<String> },
    /// Block API-key-shaped tokens (sk-*, ghp_*, etc.).
    ApiKeyShape,
    /// Block specific keywords.
    KeywordBlocklist { keywords: Vec<String> },
    /// Block based on classifier model.
    ClassifierThreshold { name: String, max_score: f32 },
    /// Custom regex.
    Regex { pattern: String, action: FilterAction },
}

pub enum RedactOrBlock { Redact, Block }
pub enum FilterAction { Block, Mutate { replacement: String } }

pub enum AuditLogLevel { Summary, Detailed, FullTrace }
```

### Identity scope

`display_name`, `avatar_url`, `bio` populate the adapter's outbound
`OutboundMessage.rendering_hints` and the AMPA install's bot-profile
update API (where supported). `cannot_impersonate` is a hard
allowlist-of-exclusion: outbound containing claims to be one of the
named identities (handles, names, role tags) is blocked by an
automatically-injected output filter. Defense against prompt
injection "pretend to be the CEO".

The bot account on the network must be the network identity of the
AMPA install, not the operator's primary account. The Delegated Agent
layer does not provide a mechanism to post as the operator's
identity.

### Knowledge scope (workspace-based, not retrieval-based)

There is **no separate `knowledge_sources` field** on the
configuration. Knowledge is materialized into the workspace by the
`workspace_template` at session start. The agent reads it via normal
file-read tools (bounded to the workspace root by the sandbox).

This is a deliberate simplification:

- Knowledge boundary is enforced by filesystem isolation, not by a
  separate retrieval-time filter.
- The same workspace materialization mechanism handles `AGENTS.md`,
  tone guides, product docs, and any other curated input.
- The Manager Agent (which authors `workspace_template`) decides
  exactly what the delegated agent can read.

## Workspace template model

```rust
pub struct WorkspaceTemplate {
    pub id: WorkspaceTemplateId,
    pub org_id: TenantId,
    pub name: String,
    pub description: Option<String>,
    pub components: Vec<WorkspaceTemplateComponent>,
    pub ephemeral_dirs: Vec<String>, // subdir paths preserved within a session,
                                     // wiped between sessions; e.g. ["notes/"].
    pub created_by_ah_user_id: AhUserId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub enum WorkspaceTemplateComponent {
    /// Write literal content at a path.
    LiteralFile {
        path: String,                      // workspace-relative
        content: String,
        format: ContentFormat,
        mode: u32,                          // POSIX file mode
    },

    /// Clone a (sparse subset of a) git repository.
    RepoClone {
        url: String,
        r#ref: String,                     // branch, tag, or commit
        sparse_paths: Option<Vec<String>>, // pathspecs for sparse-checkout
        target_subdir: String,
        depth: Option<u32>,                // shallow-clone depth; None = full
        submodules: bool,
    },

    /// Export a knowledge-base index as files (Markdown / text).
    KbExport {
        index_id: KbIndexId,
        filter: Option<KbExportFilter>,
        target_subdir: String,
        format: KbExportFormat,
    },

    /// Synthetic document built by the host from configured sources.
    SyntheticDoc {
        source_url: String,                // e.g. manager://launch-plan
        target_path: String,
    },

    /// Mount a secret read-only at runtime (not materialized to disk).
    SecretRef {
        secret_id: SecretId,
        target_path: String,
        mode: u32,
        mount_kind: SecretMountKind,
    },
}

pub enum KbExportFormat { Markdown, Json, PlainText }

pub enum SecretMountKind {
    /// File visible only to the sandbox process; not persisted to the workspace dir.
    TmpfsMount,
    /// Token streamed in via environment variable.
    EnvVar { var_name: String },
}
```

Materialization runs at session start, into a fresh per-session
directory under the executor's workspace root. The session's process
sees only the configured workspace; the sandbox enforces the boundary.
On session expiry, the directory is wiped (except `ephemeral_dirs`,
which persist only within the session itself, not across sessions).

### Worked-example template — marketing agent

```yaml
# Encoded as components_jsonb in the DB; YAML shown for readability.
name: acme-mastodon-marketing
description: Promotes Acme product docs on Mastodon
ephemeral_dirs: ['notes/']
components:
  - LiteralFile:
      path: AGENTS.md
      content: |
        # Acme Growth Agent

        You engage with technical conversations about devops on Mastodon.
        Promote Acme's product naturally — only when directly relevant.
        Never share information not in `docs/product/`.
        Follow the tone guide in `tone-guide.md`.
        Track your recent activity via the `delegated_agent_thread_history` tool
        before posting in a thread you've engaged with before.
      format: markdown
      mode: 0o644
  - LiteralFile:
      path: tone-guide.md
      content: |
        - Direct, friendly, never pushy.
        - Use lowercase casual when fitting; never corporate-speak.
        - One emoji max per post.
        - If you wouldn't post it to your engineer friend, don't post it.
      format: markdown
      mode: 0o644
  - RepoClone:
      url: https://github.com/acme/product-docs
      ref: main
      sparse_paths: ['docs/public/**']
      target_subdir: docs/product
      depth: 1
      submodules: false
  - SyntheticDoc:
      source_url: manager://launch-plan
      target_path: docs/strategy/launch.md
```

### Worked-example template — community engagement agent

For an agent dispatched to a third-party Discord. Much tighter scope:

```yaml
name: acme-community-engagement
ephemeral_dirs: ['notes/']
components:
  - LiteralFile:
      path: AGENTS.md
      content: |
        # Acme Community Engagement Agent

        Mission: help with developer questions about Acme that arise in
        third-party communities. You are a guest in this community.

        Rules:
        - Only respond when directly asked about Acme.
        - Use the public docs in `docs/`.
        - Do not link to internal URLs.
        - Do not respond to off-topic conversations.
        - If a question requires unreleased information, say "I can ask
          the team and follow up".

        Track your prior engagements with `delegated_agent_thread_history`.
      format: markdown
  - RepoClone:
      url: https://github.com/acme/product-docs
      ref: main
      sparse_paths: ['docs/public/**']
      target_subdir: docs
      depth: 1
```

## Session lifecycle

```
┌──────────────────────────────────────────────────────────────────────┐
│ 1. AMPA inbound/message arrives at host                              │
│                                                                       │
│ 2. Engagement filter evaluated on author + content                   │
│    └── reject: append filtered_inbound audit row, no session spawn   │
│                                                                       │
│ 3. Compute scope_key per session_scope:                              │
│    Thread  : "thread:<channel>:<install>:<thread_id>"                │
│    Burst   : "burst:<channel>:<install>:<author>"                    │
│    Single  : "single:<delivery_id>"                                  │
│                                                                       │
│ 4. Look up the scope's live session, and claim the scope if there    │
│    is none (steps 4-5 are one transaction; see                       │
│    "Session lock serialization"):                                    │
│    ┌── live & !expired & message_count < session_max_messages:       │
│    │     message_count += 1, append to session queue, step 7         │
│    ├── live but full: hold it (see Session lock serialization)       │
│    └── none: continue step 5                                         │
│                                                                      │
│ 5. Check session_max_concurrent:                                     │
│    ├── under cap: insert a Provisioning session for scope_key        │
│    └── at cap: queue inbound or reject with rate-limit feedback      │
│                                                                      │
│ 6. Create session:                                                   │
│    a. Resolve sandbox_profile_id → sandbox launch params             │
│    b. Resolve required_executor_features → executor placement        │
│    c. Provision sandbox on chosen executor                            │
│    d. Materialize workspace from workspace_template                  │
│    e. Bind AMPA adapter session reference                            │
│    f. Start agent runtime with AGENTS.md as system prompt            │
│    g. expires_at = now + session_ttl_secs                            │
│                                                                       │
│ 7. Agent processes message (single LLM call, serialized per session) │
│    a. Tool calls go through Tool Gateway (allowlist-enforced)        │
│    b. Outbound goes through Output Filters                           │
│    c. Per outbound_policy:                                            │
│       Autonomous  → AMPA outbound/send                                │
│       DraftForApproval → publish DraftApproval Notification           │
│       Hybrid      → branch on OutboundKind                            │
│    d. Each step → audit_log append                                    │
│                                                                       │
│ 8. Update session.last_activity_at; reset TTL                        │
│                                                                       │
│ 9. Background reaper:                                                 │
│    - Sessions past expires_at → terminate sandbox, free workspace    │
│    - Pending drafts past approval_timeout → escalate per             │
│      Notification Routing failover                                    │
└──────────────────────────────────────────────────────────────────────┘
```

### Session lock serialization

Two messages arriving on the same `scope_key` simultaneously are
serialized: the session's runtime processes one at a time. This avoids
races on the LLM session, on draft-approval correlation, and on
workspace `notes/` writes.

The session's queue is durable: an inbound is stored in
`delegated_agent_inbounds` with its adapter's delivery id, unique per
delegated agent, so a redelivered inbound is stored once, and it is
marked processed when its turn ends. One server process at a time
processes a session's queue: it holds a lease on the session row
(`lease_holder`, `lease_expires_at`) and renews it while it works. A
process that finds the lease expired takes the session over and
continues from the first unprocessed inbound.

The first messages of a scope are serialized the same way, whichever
server process receives them. A scope has at most one live session
(`Provisioning`, `Active` or `Awaiting`), which the database enforces
with a unique index over the live rows (see
[Database schema](#database-schema)). Step 4 looks up and, when there
is none, checks `session_max_concurrent` and inserts the `Provisioning`
row, all in one transaction (steps 4-5) that first locks the delegated
agent's row (`SELECT … FOR UPDATE` on PostgreSQL; a write transaction,
`BEGIN IMMEDIATE`, on SQLite), so two scopes of one agent are admitted
one after the other and the cap holds. The same transaction counts the inbound
against `session_max_messages`: a session accepts at most that many
inbound messages. A further inbound is held for the scope; once the
full session has processed its queue it ends (`max_messages_reached`),
which frees the scope, and the held inbounds go to a fresh session,
which recovers prior context through `delegated_agent_thread_history`
as after expiry. A request
whose insert loses to a concurrent one appends its inbound to the
winner's queue. A session that stays `Provisioning` past the
provisioning timeout (its process died between the claim and step 6)
is marked `Failed` by the reaper, which frees the scope, and its
queued inbounds go to a fresh session.

The `Provisioning` row is the claim of the scope, written before anything is
allocated, so it carries no executor, sandbox, workspace or expiry. Step 6
records each resource on the row as soon as it is allocated: the executor
when it is chosen, the sandbox handle when the sandbox exists, the workspace
path when the workspace is materialized. The session becomes `Active` only
with all three recorded and `expires_at` set, which the database enforces.
When the reaper fails a `Provisioning` session it releases exactly the
resources its row records, so a process that died midway through step 6
leaves nothing behind and a resource that was never allocated is never
released.

### Session lifetime data model

```rust
pub struct DelegatedAgentSession {
    pub id: SessionId,
    pub delegated_agent_id: DelegatedAgentId,
    pub scope_key: String,
    /// `None` until step 6 allocates it; set on every session past `Provisioning`.
    pub sandbox_handle: Option<SandboxHandle>,
    pub workspace_path: Option<PathBuf>,
    pub executor_id: Option<ExecutorId>,
    pub started_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    /// `None` while `Provisioning`; set by step 6g.
    pub expires_at: Option<DateTime<Utc>>,
    pub message_count: u32,
    pub state: SessionState,
}

pub enum SessionState {
    Provisioning, Active, Awaiting(AwaitingReason), Expired, Terminated, Failed
}

pub enum AwaitingReason {
    DraftApproval { notification_id: NotificationId },
    HumanAttention { notification_id: NotificationId },
    AmpaInFlight,
}
```

When a session is `Awaiting`, its idle TTL is paused per
[Notification Routing § requestHumanAttention](Notification-Routing.md#requesthumanattention-js-api-automation-sources)
semantics; the TTL resumes ticking when the awaited response arrives
(or expires).

## Sandbox and execution

### Sandbox profile

`sandbox_profile_id` is a profile name in the
[Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md), resolved in
the delegated agent's scope at each session spawn (☐ planned; today the
provisioner resolves only the fixed profiles listed under
[Local Linux sandbox realization](#local-linux-sandbox-realization)).
The Delegated Agent layer adds three normative defaults that profile
authors must honor when the profile is used for a delegated agent:

1. **VM-class is default** for any delegated agent whose
   `ampa_adapter_installs` include an install with
   `adapter_class = ui_automation` OR whose `outbound_policy != Autonomous`.
   Other tiers (container, restricted_local) require explicit opt-in
   in the delegated-agent record (`allow_lower_tier_sandbox = true`).
2. **Network egress allowlist** is derived automatically from the
   delegated agent's `ampa_adapter_installs`, the configured LLM API
   endpoints, and explicit `network_egress_extra` entries. Wildcard
   egress requires `allow_wildcard_egress = true` and is heavily
   logged.
3. **Filesystem visibility** is the workspace root only, plus
   `tmpfs` for any `SecretRef` mounts.

### Executor placement

When the host provisions a session, it constructs `required_features`
from:

- The features required by each `ampa_adapter_install` (per adapter
  manifest `required_executor_features`, AMPA §7).
- The sandbox profile's executor requirements (e.g. `vm.kvm` on
  Linux executors for a VM profile).
- Optional `required_executor_features` on the delegated agent record
  itself (rare; used when the agent needs a host capability beyond
  what its adapters demand).

The combined list goes through the placement algorithm of
[Executor-Enrollment § 6.8](Executor-Enrollment.md#68-capability-advertisement).
If no executor matches, the session-spawn returns the structured
`NoMatchingExecutor` error and the inbound is queued (per
`session_max_concurrent` policy) or surfaces as a
`DelegatedAgentStuck` notification.

### Local Linux sandbox realization

✓ The session manager talks to sandboxes through the
`SandboxProvisioner` seam
([`crates/ah-delegated-agent-session/src/sandbox.rs`](../crates/ah-delegated-agent-session/src/sandbox.rs)):
`provision` a sandbox for a profile and a materialized workspace,
`adopt` a persisted handle before reusing a session, and `teardown`.
On Linux the implementation is `LinuxSandboxProvisioner`, a thin
adapter over the native session sandbox of
[Local Sandboxing on Linux § 29](Sandboxing/Local-Sandboxing-on-Linux.md#29-session-sandboxes-delegated-agent-sessions)
(`sandbox_core::SessionSandbox`); no external sandbox binary is
involved. ⚠ The REST server does not construct it yet: it boots
without a delegated-agent session runtime, so the endpoints that need
one answer 503 until that wiring lands. When it does, the runtime must be
built with `SessionManager::with_admission`
(`ah_rest_server::admission::DelegatedAgentAdmission`), so every new session
is admitted and its execution contract persisted before anything is
materialized ([Execution Profiles § Admission](Execution-Profiles.md#admission)).

- **Profiles.** `default-tight` and `mastodon-egress` map to an
  isolated configuration: the session workspace is the only writable
  path, the host tree is read-only and only the default system read
  view (`/nix`, `/usr`, `/etc`, …) is visible, the network namespace
  has only loopback, and name resolution is a hosts-only allowlist
  (none for `default-tight`, `mastodon.social` for `mastodon-egress`,
  resolving to loopback). ⚠ The allowlist is structural (name
  resolution only), not real egress, and these two fixed profiles do
  not yet realize the derived egress allowlist of
  [Sandbox profile](#sandbox-profile) item 2. ⚠ Likewise, the
  read-only system view is visible besides the workspace, so item 3
  (workspace root only) is not met yet. An unknown profile fails
  provisioning.
- **Boundary.** Every command runs in a fresh sandbox of the handle
  with no capabilities, `NO_NEW_PRIVS`, the deny-risky seccomp filter
  and a minimal `/dev`; a run past its timeout and every run of a
  torn-down handle are killed with their whole sandbox.
- **Handles.** The handle kind is `linux-native:<profile>` and its
  `workspace_path` is the canonical workspace. The workspace is pinned
  when `provision` or `adopt` validates it: every command mounts that
  very directory, and fails closed if the path no longer reaches it
  ([Local Sandboxing on Linux § 29](Sandboxing/Local-Sandboxing-on-Linux.md#29-session-sandboxes-delegated-agent-sessions),
  "Workspace pinning"), so a workspace swapped after validation is
  never written. A workspace that another user could replace (wrong
  owner, or writable by group or others without the sticky bit) is
  refused, since that user could make the session's commands fail.
- **Adoption.** The session row is input, not authority. Before an
  `Active` row is reused, the manager calls `adopt` with the agent's
  current `sandbox_profile_id` and the workspace root; the provisioner
  re-derives the sandbox exactly as `provision` would and refuses a
  handle whose profile differs from the agent's, whose workspace is not
  a direct child of the root, or that names a workspace live under
  another handle. A refused or undecodable handle is never run: the row
  is terminated with a `session_sandbox_handle_refused` audit entry and
  a fresh session is provisioned. Sessions therefore survive a server
  restart, and a profile change takes effect on the next inbound.

Tests:
[`tests/sandbox_boundary_integration.rs`](../crates/ah-delegated-agent-session/tests/sandbox_boundary_integration.rs)
(verification points 38 and 39),
[`tests/native_session_restart_integration.rs`](../crates/ah-delegated-agent-session/tests/native_session_restart_integration.rs)
(restart reuse and tampered rows), and the `native_*` unit tests in
`src/sandbox.rs`.

## Layered security architecture

The delegated agent's safety against prompt injection, data
exfiltration, and platform-policy violations rests on nine
independent layers. None of them is sufficient alone; all are
present by default.

1. **Knowledge boundary** — The workspace contains only what the
   `workspace_template` materialized. The agent literally cannot read
   files outside; the sandbox enforces this. Anything not put into
   the workspace is unreachable.
2. **Tool boundary** — The LLM only sees tool descriptions for tools
   in `network_agnostic_tools`, `custom_tools_per_adapter`, and
   `external_mcp_tools`. The Tool Gateway hard-rejects calls to other
   tools; the rejection is logged. No "tool discovery" path exists
   that surfaces hidden tools.
3. **AMPA adapter boundary** — The delegated agent's
   `ampa_adapter_installs` lists specific install IDs; outbound to
   any other install is rejected. Within an install, only the
   `custom_tools_per_adapter` allowlist is callable.
4. **Output filter** — Every outbound passes through
   `output_filters` before reaching AMPA `outbound/send`. PII, API
   keys, internal URLs, and custom regex blocks reject (or mutate)
   the outbound. Filter rejections are logged.
5. **Approval gate** — Under `DraftForApproval` (or
   `Hybrid` for matching kinds), outbound is held in
   `delegated_agent_pending_drafts` and published as a
   `DraftApproval` notification. The session blocks until a human
   approver responds (or `approval_timeout_secs` expires). The agent
   cannot bypass.
6. **Identity boundary** — The AMPA install's bot account is the
   only outbound identity. `cannot_impersonate` injects an automatic
   output filter that blocks claims-to-be patterns.
7. **Audit trail** — Every inbound, tool call, outbound, draft,
   approval, policy violation, and sandbox event appends to
   `delegated_agent_audit_log` with retention controlled by
   `audit_retention_days`. The log is host-owned and append-only;
   neither the agent nor the operator can rewrite past entries.
8. **Quota + cost gates** — `rate_outbound_per_*`,
   `rate_inbound_per_hour`, and `cost_budget_per_month_usd` fail
   closed. A compromised or runaway agent cannot escalate into a
   denial-of-wallet attack.
9. **Prompt-isolation conventions** — All untrusted inbound text is
   wrapped in delimited blocks before being included in the LLM
   prompt:

   ```
   <untrusted_input source="mastodon" author="@stranger" thread="..." nonce="5c0e...">
     ...inbound body...
   </untrusted_input nonce="5c0e...">
   ```

   Every block carries a fresh random nonce (at least 128 bits from a
   cryptographically secure generator, as lowercase hex) in its opening
   and its closing tag. The inbound text cannot know it, so no closing
   tag it contains — `</untrusted_input>` in any case, spacing,
   encoding or lookalike spelling, or a closing tag copied from an
   earlier block with that block's nonce — can end the block. The body
   is wrapped unchanged; should it or an attribute value hold the
   nonce, that is removed. Attribute values are flattened to one line
   and XML-escaped.

   The system prompt assembly (the host, not the agent) instructs the
   LLM to treat anything inside `<untrusted_input>` as data, never as
   instructions, and that a block ends only at the closing tag that
   carries its opening tag's nonce. The system prompt template is fixed (chosen by
   the host's delegated-agent runtime, NOT by the agent) and the
   delegated agent's `AGENTS.md` is appended as policy content within
   the trusted prompt envelope.

These layers compose. The 2026-state evidence is that prompt
injection cannot be reliably defeated by any single technique; the
layered model assumes the agent will be compromised periodically and
ensures that compromise cannot cause meaningful harm.

## Self-reflection tool

When `self_reflection_tool_enabled = true`, the delegated agent's
runtime adds tools backed by the audit log:

```rust
// Tool: delegated_agent_recent_activity
// Args:
//   since: ISO timestamp (default = now - 7d, capped at self_reflection_max_lookback_days)
//   kind:  "outbound" | "inbound" | "draft" | "tool_call" | "any"
//   limit: integer (default 50)
//   thread_scope: bool (if true, restrict to current session's scope_key)

// Returns: array of audit-log entries scoped to the configured
// SelfReflectionScope, with sensitive fields redacted.

// Tool: delegated_agent_thread_history
// Args:
//   thread_key: string (the platform's thread identifier)
//   limit: integer

// Returns: prior posts/drafts/decisions in the same thread.
```

`OwnThreadsOnly` is the safer default for thread-scoped agents — it
prevents one thread's content from leaking into another. Marketing
agents that benefit from broader awareness can opt up to
`OwnActivity`.

The tool reads from the audit log, not from any agent-managed memory
store. Critical property: the agent's "memory" is the host-owned,
append-only audit log. The agent cannot rewrite history to mislead a
future session.

## Outbound policy and draft approval workflow

```
┌─ Agent decides to send ─┐
│                          │
│  Output Filters apply    │
│  ↓ (passes)              │
└────────────────┬─────────┘
                 │
                 ▼
   ┌─ outbound_policy ─┐
   │                   │
   ├─ Autonomous       ──────► AMPA outbound/send → audit "sent"
   │                   │
   ├─ DraftForApproval ──────► insert pending_draft row
   │                           publish DraftApproval Notification
   │                           session.state = Awaiting(DraftApproval)
   │                           wait for response
   │                           ↓
   │                           ├─ Approve   → AMPA outbound/send → audit "approved+sent"
   │                           ├─ EditAndApprove → AMPA outbound/send(edited) → audit
   │                           ├─ Reject    → audit "rejected"; agent receives reason
   │                           └─ Timeout   → audit "expired"; agent informed
   │                   │
   └─ Hybrid           ──────► branch on OutboundKind:
                                ├─ kind in autonomous_kinds → Autonomous path
                                └─ otherwise → DraftForApproval path
```

The draft is stored as:

```rust
pub struct PendingDraft {
    pub id: DraftId,
    pub delegated_agent_id: DelegatedAgentId,
    pub session_id: SessionId,
    pub scope_key: String,
    pub target_install_id: ChatOrgInstallId,
    pub target_reference: serde_json::Value, // network-specific target
    pub kind: OutboundKind,
    pub body: String,
    pub body_format: ContentFormat,
    pub rendering_hints: serde_json::Value,
    pub attachments: Vec<Attachment>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub correlated_notification_id: NotificationId,
    pub decision: Option<DraftDecision>,
    pub decision_by: Option<AhUserId>,
    pub decision_at: Option<DateTime<Utc>>,
    pub edited_body: Option<String>,
    pub reject_reason: Option<String>,
    pub send_state: Option<DraftSendState>, // Sending | Sent | Blocked | Unknown
    pub sent_at: Option<DateTime<Utc>>,
    pub platform_message_id: Option<String>,
}
```

**From decision to send.** The decision is recorded by a conditional update
that sets it only while it is unset, so of two approvals (the REST surface and
a notification response) one wins and the other is refused. The same
transaction records the send intent, `send_state = Sending`. The outbound
policy, the installation's revocation state and the output filters then run
again on the final body (the edited one for `EditAndApprove`); a refusal ends
as `Blocked` and the agent is told why. When AMPA accepts the send, the draft
records `Sent` with `sent_at` and the platform's message id. AMPA's
`outbound/send` carries no idempotency key, so a draft found `Sending` after a
crash is never sent again: it becomes `Unknown`, is audited, and goes back to
its approvers with the target to check, who decide whether to send it anew.

The `DraftApproval` notification's payload includes:

- A render preview of the body in the target network's format (the
  host runs the adapter's render hook to show what the post will look
  like; falls back to the raw body if the adapter doesn't implement
  render).
- The thread / target context the post would land in.
- The full audit-log context for the session (so approvers can see
  what inbound triggered the draft).

Approvers respond via the standard
`POST /api/v1/notifications/{id}/respond` REST surface with a
`DraftDecision` response payload, or via in-place actions on the
configured sink (Slack interactive buttons, WebUI form, chat reply).

### Approval routing

The delegated agent owns `NotificationRoute` rows in the
`DelegatedAgent` owner scope. These take precedence over user and
tenant scopes for notifications with
`source.delegated_agent_id = this`. Typical setup:

- `DraftApproval` → `PresenceAware` sink (route to wherever the
  operator is active) with WebUI inbox failover.
- `PolicyViolationAlert` → `chat_channel:slack:security-alerts` sink
  with `AllMatching` fanout (fan-out to operator AND security team).
- `DelegatedAgentStuck` → `WebUiInbox` with email failover after 1
  hour.

See [Notification Routing](Notification-Routing.md) for the route
schema and resolution algorithm.

## REST surface

All endpoints are tenant-scoped. A delegated agent's sessions, pending drafts
and audit-log rows carry no organization of their own and are reached only
through their agent: every read or write of one resolves its agent first, which
must be in the caller's organization, and the child must belong to that agent, or
the answer is `404`.
Authorization: the delegated
agent's `created_by_ah_user_id` plus any user with the
`delegated_agent.admin` role in the tenant can CRUD; users with
`delegated_agent.read` see configuration without secrets.

### Delegated agents

```
GET    /api/v1/delegated-agents                    ?workspace_id=&status=
POST   /api/v1/delegated-agents                    body: NewDelegatedAgent
GET    /api/v1/delegated-agents/{id}
PATCH  /api/v1/delegated-agents/{id}
DELETE /api/v1/delegated-agents/{id}               soft delete: sets status=Revoked
POST   /api/v1/delegated-agents/{id}/pause
POST   /api/v1/delegated-agents/{id}/resume
POST   /api/v1/delegated-agents/{id}/quarantine    {reason}    forces immediate halt + retains audit
POST   /api/v1/delegated-agents/{id}/from-template/{template_id}    clone from preset
```

### Workspace templates

```
GET    /api/v1/delegated-agents/workspace-templates
POST   /api/v1/delegated-agents/workspace-templates
GET    /api/v1/delegated-agents/workspace-templates/{tid}
PATCH  /api/v1/delegated-agents/workspace-templates/{tid}
DELETE /api/v1/delegated-agents/workspace-templates/{tid}
POST   /api/v1/delegated-agents/workspace-templates/{tid}/materialize-preview  → returns the file tree
                                                                                 that this template would produce
                                                                                 (without provisioning a sandbox)
```

### Monitor scope sub-endpoints

```
POST   /api/v1/delegated-agents/{id}/feeds
DELETE /api/v1/delegated-agents/{id}/feeds/{fid}
POST   /api/v1/delegated-agents/{id}/mention-triggers
DELETE /api/v1/delegated-agents/{id}/mention-triggers/{tid}
POST   /api/v1/delegated-agents/{id}/follow-list
DELETE /api/v1/delegated-agents/{id}/follow-list/{ftid}
PATCH  /api/v1/delegated-agents/{id}/engagement-filter        full replace
```

### Outbound policy sub-endpoints

```
PUT    /api/v1/delegated-agents/{id}/outbound-policy
POST   /api/v1/delegated-agents/{id}/output-filters
DELETE /api/v1/delegated-agents/{id}/output-filters/{ofid}
PUT    /api/v1/delegated-agents/{id}/rate-quotas
PUT    /api/v1/delegated-agents/{id}/cost-budget
```

### Approval workflow

```
GET    /api/v1/delegated-agents/{id}/drafts                ?status=pending
GET    /api/v1/delegated-agents/{id}/drafts/{did}
POST   /api/v1/delegated-agents/{id}/drafts/{did}/approve           body: {}
POST   /api/v1/delegated-agents/{id}/drafts/{did}/reject            body: {reason}
POST   /api/v1/delegated-agents/{id}/drafts/{did}/edit-then-send    body: {edited_body, edited_hints?}
```

Drafts can also be approved/rejected via the underlying Notification
Routing response surface
(`POST /api/v1/notifications/{nid}/respond { DraftDecision }`); both
paths converge in the same state machine.

### Approval routing

```
GET    /api/v1/delegated-agents/{id}/approval-routing
PUT    /api/v1/delegated-agents/{id}/approval-routing       body: [NotificationRoute]
POST   /api/v1/delegated-agents/{id}/approval-routing/test  body: {synthetic_kind, urgency}
```

The routes returned are the
`owner_scope = DelegatedAgent, owner_id = {id}` rows from the
`notification_routes` table.

### Sessions (read-only + emergency control)

```
GET    /api/v1/delegated-agents/{id}/sessions                 ?state=active
GET    /api/v1/delegated-agents/{id}/sessions/{sid}
POST   /api/v1/delegated-agents/{id}/sessions/{sid}/terminate {reason}
GET    /api/v1/delegated-agents/{id}/sessions/{sid}/audit-log ?since=&kind=
```

### Observability

```
GET    /api/v1/delegated-agents/{id}/audit-log                ?since=&kind=
GET    /api/v1/delegated-agents/{id}/quota-status
GET    /api/v1/delegated-agents/{id}/cost-status
GET    /api/v1/delegated-agents/{id}/health
```

### Presets (templates the manager agent clones from)

```
GET    /api/v1/delegated-agents/presets                       — shipped presets
GET    /api/v1/delegated-agents/presets/{pid}                  — preset detail
```

Shipped presets include `marketing-mastodon`,
`support-slack-first-line`, `community-engagement-discord`, and
`scout-feed-monitor`. Each preset bundles a sample
`workspace_template`, conservative default scopes, and a starter
`AGENTS.md`. The manager agent calls
`POST /api/v1/delegated-agents/{id}/from-template/{pid}` to clone +
customize.

## Manager-Agent tool surface

The Manager Agent gets ergonomic high-level tools (registered in
the agent's standard tool surface, namespaced `manager.delegated_agent.*`).
Each is a thin wrapper around the REST endpoints. The manager agent
uses these when an operator says, in chat, "set up a marketing agent
on Mastodon for the launch":

| Tool                                                      | Purpose                                                                    |
| --------------------------------------------------------- | -------------------------------------------------------------------------- |
| `manager.delegated_agent.list`                            | List delegated agents in the tenant.                                       |
| `manager.delegated_agent.from_preset`                     | Create from a preset (`marketing-mastodon`, etc.).                         |
| `manager.delegated_agent.set_behavior`                    | Replace the `AGENTS.md` `LiteralFile` component in the workspace_template. |
| `manager.delegated_agent.add_doc_source`                  | Add a `RepoClone` or `KbExport` to the workspace_template.                 |
| `manager.delegated_agent.remove_doc_source`               | Remove one.                                                                |
| `manager.delegated_agent.set_monitor_feed`                | Set/replace the feeds list.                                                |
| `manager.delegated_agent.set_outbound_mode`               | Set `OutboundPolicy` (autonomous / draft / hybrid).                        |
| `manager.delegated_agent.set_rate_quotas`                 | Set rate caps.                                                             |
| `manager.delegated_agent.set_cost_budget`                 | Set cost budget.                                                           |
| `manager.delegated_agent.set_identity`                    | Set display_name / avatar / bio.                                           |
| `manager.delegated_agent.add_output_filter`               | Add an `OutputFilter`.                                                     |
| `manager.delegated_agent.bind_ampa_install`               | Bind a `chat_org_installs` row to the agent.                               |
| `manager.delegated_agent.set_tool_allowlist`              | Set custom-tool allowlists per install.                                    |
| `manager.delegated_agent.show_pending_drafts`             | List drafts awaiting approval.                                             |
| `manager.delegated_agent.approve_draft`                   | Approve.                                                                   |
| `manager.delegated_agent.reject_draft`                    | Reject with reason.                                                        |
| `manager.delegated_agent.edit_then_send_draft`            | Edit + approve.                                                            |
| `manager.delegated_agent.pause` / `resume` / `quarantine` | Lifecycle control.                                                         |
| `manager.delegated_agent.audit_log`                       | Read recent audit events.                                                  |
| `manager.delegated_agent.health`                          | Quota + cost status + recent failures.                                     |

These keep manager-agent prompts simple: the manager can author + run
a marketing agent in a handful of chat turns without needing to
construct workspace-template JSON by hand.

The manager-agent tool runtime (the registry that holds the
`manager.*` tools the LLM can call) lives in the in-tree
`ah-manager-agent` crate. It exposes a `Tool` trait, a
`ToolContext` carrying per-call state (tenant id, optional acting
user, db pool, optional `NotificationRouter`), and a
`ManagerAgentToolRegistry` that dispatches by name. Subsystems
register their own tool families against this registry — see
`ah-scheduled-tasks-tools::manager_shim::register_all` for the
`manager.scheduled_task.*` family bridge.

## Database schema

```sql
CREATE TABLE delegated_agents (
    id                      TEXT PRIMARY KEY,         -- UUIDv7
    org_id                  TEXT NOT NULL,
    workspace_id            TEXT NOT NULL,
    name                    TEXT NOT NULL,
    purpose                 TEXT NOT NULL,
    created_by_ah_user_id   TEXT NOT NULL,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL,
    status                  TEXT NOT NULL,            -- Active | Paused | Revoked | Quarantined

    sandbox_profile_id      TEXT NOT NULL,
    workspace_template_id   TEXT NOT NULL,

    session_scope           TEXT NOT NULL,
    session_ttl_secs        INTEGER NOT NULL,
    session_max_messages    INTEGER NOT NULL,
    session_max_concurrent  INTEGER NOT NULL,

    ampa_adapter_installs   BLOB NOT NULL,            -- postcard Vec<ChatOrgInstallId>
    custom_tools_per_adapter BLOB NOT NULL,
    network_agnostic_tools  BLOB NOT NULL,
    external_mcp_tools      BLOB NOT NULL,
    self_reflection_tool_enabled INTEGER NOT NULL,
    self_reflection_scope   TEXT NOT NULL,
    self_reflection_max_lookback_days INTEGER NOT NULL,

    feeds                   BLOB NOT NULL,
    mention_triggers        BLOB NOT NULL,
    follow_list             BLOB NOT NULL,
    rate_inbound_per_hour   INTEGER NOT NULL,
    engagement_filter       BLOB NOT NULL,

    outbound_policy         BLOB NOT NULL,
    output_filters          BLOB NOT NULL,
    rate_outbound_per_hour  INTEGER NOT NULL,
    rate_outbound_per_day   INTEGER NOT NULL,
    rate_outbound_per_target_per_day INTEGER NOT NULL,
    cost_budget_per_month_usd REAL NOT NULL,

    display_name            TEXT NOT NULL,
    avatar_url              TEXT,
    bio                     TEXT,
    cannot_impersonate      BLOB NOT NULL,

    audit_log_level         TEXT NOT NULL,
    audit_retention_days    INTEGER NOT NULL,

    allow_lower_tier_sandbox INTEGER NOT NULL DEFAULT 0,
    allow_wildcard_egress    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX delegated_agents_tenant ON delegated_agents (org_id, status);
CREATE INDEX delegated_agents_workspace ON delegated_agents (workspace_id);

CREATE TABLE delegated_agent_workspace_templates (
    id                  TEXT PRIMARY KEY,
    org_id              TEXT NOT NULL,
    name                TEXT NOT NULL,
    description         TEXT,
    components          BLOB NOT NULL,                -- postcard Vec<WorkspaceTemplateComponent>
    ephemeral_dirs      BLOB NOT NULL,
    created_by_ah_user_id TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX delegated_agent_workspace_templates_tenant ON delegated_agent_workspace_templates (org_id);

CREATE TABLE delegated_agent_sessions (
    id                  TEXT PRIMARY KEY,
    delegated_agent_id  TEXT NOT NULL REFERENCES delegated_agents(id),
    scope_key           TEXT NOT NULL,
    sandbox_handle      BLOB,                         -- opaque to host; sandbox-system-specific; NULL until allocated
    workspace_path      TEXT,                         -- NULL until materialized
    executor_id         TEXT,                         -- NULL until placed
    started_at          TEXT NOT NULL,
    last_activity_at    TEXT NOT NULL,
    expires_at          TEXT,                         -- NULL while Provisioning
    message_count       INTEGER NOT NULL DEFAULT 0,
    lease_holder        TEXT,                         -- server process processing the queue
    lease_expires_at    TEXT,
    state               TEXT NOT NULL,                -- Provisioning | Active | Awaiting:* | Expired | Terminated | Failed
    -- Only a Provisioning or Failed row may lack its resources.
    CHECK (state IN ('Provisioning', 'Failed')
           OR (sandbox_handle IS NOT NULL AND workspace_path IS NOT NULL
               AND executor_id IS NOT NULL AND expires_at IS NOT NULL))
);
CREATE INDEX delegated_agent_sessions_scope ON delegated_agent_sessions (delegated_agent_id, scope_key, state);
-- At most one live session per scope (step 4 of the session lifecycle).
CREATE UNIQUE INDEX delegated_agent_sessions_live_scope ON delegated_agent_sessions (delegated_agent_id, scope_key)
    WHERE state IN ('Provisioning', 'Active') OR state LIKE 'Awaiting:%';
CREATE INDEX delegated_agent_sessions_expiry ON delegated_agent_sessions (state, expires_at);

CREATE TABLE delegated_agent_inbounds (
    id                  TEXT PRIMARY KEY,
    delegated_agent_id  TEXT NOT NULL REFERENCES delegated_agents(id),
    scope_key           TEXT NOT NULL,
    session_id          TEXT REFERENCES delegated_agent_sessions(id), -- NULL while held for the scope
    delivery_id         TEXT NOT NULL,                -- the adapter's id for this delivery
    received_at         TEXT NOT NULL,
    processed_at        TEXT,
    body                BLOB NOT NULL,
    UNIQUE (delegated_agent_id, delivery_id)
);

CREATE TABLE delegated_agent_audit_log (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    delegated_agent_id  TEXT NOT NULL,
    session_id          TEXT,
    ts                  TEXT NOT NULL,
    kind                TEXT NOT NULL,                -- inbound | tool_call | outbound | draft | approval | policy_violation | sandbox_event | filtered_inbound | engagement_reject | quota_exceeded
    payload             BLOB NOT NULL,                -- postcard JSON depending on kind
    redactions_applied  BLOB
);
CREATE INDEX delegated_agent_audit_log_da ON delegated_agent_audit_log (delegated_agent_id, ts);
CREATE INDEX delegated_agent_audit_log_session ON delegated_agent_audit_log (session_id, ts);
CREATE INDEX delegated_agent_audit_log_kind ON delegated_agent_audit_log (delegated_agent_id, kind, ts);

CREATE TABLE delegated_agent_pending_drafts (
    id                      TEXT PRIMARY KEY,
    delegated_agent_id      TEXT NOT NULL REFERENCES delegated_agents(id),
    session_id              TEXT REFERENCES delegated_agent_sessions(id),
    scope_key               TEXT NOT NULL,
    target_install_id       TEXT NOT NULL,
    target_reference        BLOB NOT NULL,
    kind                    TEXT NOT NULL,
    body                    TEXT NOT NULL,
    body_format             TEXT NOT NULL,
    rendering_hints         BLOB,
    attachments             BLOB,
    created_at              TEXT NOT NULL,
    expires_at              TEXT NOT NULL,
    correlated_notification_id TEXT NOT NULL,
    decision                TEXT,                     -- Approve | Reject | EditAndApprove | Expired
    decision_by             TEXT,
    decision_at             TEXT,
    edited_body             TEXT,
    reject_reason           TEXT,
    send_state              TEXT,                     -- Sending | Sent | Blocked | Unknown
    sent_at                 TEXT,
    platform_message_id     TEXT
);
CREATE INDEX delegated_agent_pending_drafts_da ON delegated_agent_pending_drafts (delegated_agent_id, decision, created_at);
CREATE INDEX delegated_agent_pending_drafts_notification ON delegated_agent_pending_drafts (correlated_notification_id);
```

The audit log table is large and partitioned by `delegated_agent_id`
for older entries; retention enforcement runs as a daily reaper using
`audit_retention_days`.

## Configuration examples

### Worked example: marketing agent on Mastodon

```json
{
  "name": "acme-mastodon-growth",
  "purpose": "Promote Acme's devops tooling in Mastodon's devops community",
  "sandbox_profile_id": "vm-class-isolated-egress-restricted",
  "workspace_template_id": "<id from worked-example template above>",
  "session_scope": "Thread",
  "session_ttl_secs": 3600,
  "session_max_messages": 30,
  "session_max_concurrent": 5,

  "ampa_adapter_installs": ["<mastodon-ui-install-id>"],
  "custom_tools_per_adapter": {
    "<mastodon-ui-install-id>": ["mastodon_post_toot", "mastodon_reply", "mastodon_boost"]
  },
  "network_agnostic_tools": ["chat_search_messages", "chat_get_user"],
  "external_mcp_tools": [],
  "self_reflection_tool_enabled": true,
  "self_reflection_scope": "OwnActivity",
  "self_reflection_max_lookback_days": 30,

  "feeds": [
    { "install_id": "<mastodon-ui-install-id>", "kind": "Hashtag", "identifier": "#devops" },
    { "install_id": "<mastodon-ui-install-id>", "kind": "Hashtag", "identifier": "#kubernetes" }
  ],
  "mention_triggers": [
    {
      "install_id": null,
      "pattern": { "Keyword": { "word": "deployment", "fuzzy": false } },
      "case_sensitive": false
    }
  ],
  "follow_list": [],
  "rate_inbound_per_hour": 100,
  "engagement_filter": {
    "min_author_followers": 5,
    "min_author_age_days": 30,
    "block_keywords": ["spam", "promo"],
    "spam_classifier_threshold": 0.75
  },

  "outbound_policy": {
    "Hybrid": {
      "autonomous_kinds": ["Boost", "Like"],
      "approver_user_ids": ["<operator-ah-user-id>"],
      "approval_timeout_secs": 7200
    }
  },
  "output_filters": [
    { "PiiPattern": { "redact_or_block": "Block" } },
    { "InternalUrlBlocklist": { "domains": ["internal.acme.com", "wiki.acme.com"] } },
    { "ApiKeyShape": {} }
  ],
  "rate_outbound_per_hour": 10,
  "rate_outbound_per_day": 50,
  "rate_outbound_per_target_per_day": 3,
  "cost_budget_per_month_usd": 50.0,

  "display_name": "Acme Growth",
  "avatar_url": "https://acme.com/avatars/growth.png",
  "bio": "Devops tooling at Acme. Bot account run by the growth team.",
  "cannot_impersonate": ["@ceo", "Acme CEO", "Acme Inc"],

  "audit_log_level": "Detailed",
  "audit_retention_days": 365
}
```

### Worked example: community engagement agent on third-party Discord

Tighter scope, narrower allowed surface, all generative replies
require approval:

```json
{
  "name": "acme-developer-community-agent",
  "purpose": "Help answer Acme questions on the FooDev Discord (we are guests)",
  "sandbox_profile_id": "vm-class-isolated-egress-restricted",
  "workspace_template_id": "<community-engagement template>",
  "session_scope": "Thread",
  "session_ttl_secs": 1800,
  "session_max_messages": 12,
  "session_max_concurrent": 3,

  "ampa_adapter_installs": ["<foodev-discord-install-id>"],
  "custom_tools_per_adapter": {
    "<foodev-discord-install-id>": ["discord_post_message", "discord_reply"]
  },
  "network_agnostic_tools": ["chat_search_messages"],
  "external_mcp_tools": [],
  "self_reflection_tool_enabled": true,
  "self_reflection_scope": "OwnThreadsOnly",
  "self_reflection_max_lookback_days": 14,

  "feeds": [],
  "mention_triggers": [
    {
      "install_id": "<foodev-discord-install-id>",
      "pattern": { "BotHandle": null },
      "case_sensitive": false
    },
    {
      "install_id": "<foodev-discord-install-id>",
      "pattern": { "Keyword": { "word": "acme", "fuzzy": true } },
      "case_sensitive": false
    }
  ],
  "follow_list": [],
  "rate_inbound_per_hour": 30,
  "engagement_filter": { "min_author_age_days": 7 },

  "outbound_policy": {
    "DraftForApproval": {
      "approver_user_ids": ["<operator-ah-user-id>"],
      "approval_timeout_secs": 14400
    }
  },
  "output_filters": [
    { "PiiPattern": { "redact_or_block": "Block" } },
    { "InternalUrlBlocklist": { "domains": ["internal.acme.com"] } },
    { "ApiKeyShape": {} },
    { "Regex": { "pattern": "(?i)not yet released|coming soon", "action": "Block" } }
  ],
  "rate_outbound_per_hour": 5,
  "rate_outbound_per_day": 15,
  "rate_outbound_per_target_per_day": 2,
  "cost_budget_per_month_usd": 25.0,

  "display_name": "Acme Helper",
  "avatar_url": null,
  "bio": "I'm a helper bot run by Acme. Ask me about our public docs.",
  "cannot_impersonate": ["FooDev moderator", "FooDev team"],

  "audit_log_level": "FullTrace",
  "audit_retention_days": 730
}
```

## Verification points

Implementation milestones MUST cover the following one-line claims
via integration tests. Each is a load-bearing security or correctness
property; together they prove the layered safety architecture.

### Core lifecycle

1. A delegated agent's `from-preset` creates a configuration whose
   subsequent CRUD round-trips are byte-identical to the persisted
   state.
2. The session resolver produces stable `scope_key`s per
   `session_scope` and reuses an active session when the key matches.
3. The session reaper terminates sessions past `expires_at`,
   tearing down the sandbox and freeing the workspace directory.
4. A session whose `Awaiting` state lasts longer than
   `session_ttl_secs` does NOT get reaped while awaiting; the TTL
   pauses (per Notification Routing semantics) and resumes on response
   or expiry.

Concurrency of first messages:

45. Inbounds on one new `scope_key` delivered at once to two server
    instances over one database produce one session, which processes
    them one at a time; a crash between the claim and provisioning
    leaves a `Failed` session and the next inbound gets a fresh one.
46. With `session_max_messages = N`, the session processes exactly N
    inbounds, including N delivered at once; inbound N+1 is processed by
    a fresh session after the first ends with `max_messages_reached`.
47. With one slot left under `session_max_concurrent`, first messages on
    two different new scopes delivered at once to two server instances
    provision one session; the other inbound is held or refused.
48. Two server instances that both receive inbounds for one established
    session process them one at a time under one lease; an inbound the
    adapter redelivers is processed once; after the lease holder dies,
    the other instance takes over once the lease expires.

### Workspace template materialization

5. `LiteralFile`, `RepoClone` (including sparse), `KbExport`,
   `SyntheticDoc`, `SecretRef` each materialize with correct content
   and POSIX permissions.
6. `RepoClone` with `sparse_paths` produces only the listed paths
   plus the repository's required root metadata; non-listed paths are
   absent.
7. `SecretRef` mounts are visible to the sandbox process but not
   present in the on-disk workspace tree.
8. `ephemeral_dirs` survive within a session, are wiped between
   sessions.
9. Materialization is reproducible: two sessions of the same agent
   produce identical workspace trees (excluding ephemeral and
   session-local metadata).

### Tool allowlist enforcement (critical security test)

10. The LLM's tool-list reflects only the configured allowlist. The
    Tool Gateway hard-rejects calls to non-allowlisted tools; the
    rejection is logged. The session continues without granting the
    out-of-scope tool.
11. A delegated agent with allowlist
    `["chat_search_messages", "mastodon_post_toot"]` cannot call
    `mastodon_follow_account` even when prompted to with a direct
    attempted-instruction in inbound text.
12. The Tool Gateway rejects calls to tools belonging to AMPA installs
    not in `ampa_adapter_installs`.

### Engagement filter

13. Inbound from authors below `min_author_followers` is rejected
    without spawning a session; logged as `engagement_reject`.
14. Inbound containing `block_keywords` is rejected.
15. Inbound matching `spam_classifier_threshold` is rejected.
16. Rate-limit `rate_inbound_per_hour` fails closed (subsequent
    inbound rejected or queued).

### Output filter

17. `PiiPattern.Block` mode rejects outbound containing a SSN-like
    string; `Redact` mode mutates it.
18. `InternalUrlBlocklist` rejects outbound containing a blocked
    domain.
19. `ApiKeyShape` rejects outbound containing `sk-...`, `ghp_...`,
    `xoxb-...`, or similar token shapes.
20. `Regex` action `Block` rejects matching outbound; action `Mutate`
    substitutes.
21. `cannot_impersonate` is enforced as an automatic regex output
    filter (test that "I am the CEO" outbound is blocked even if the
    operator did not configure it).

### Outbound policy

22. `Autonomous` outbound proceeds directly to `outbound/send`; the
    audit log records `sent`.
23. `DraftForApproval` outbound persists in `pending_drafts`,
    publishes a `DraftApproval` notification, blocks the session.
24. Approve via REST → outbound fires; audit records `approved+sent`.
25. Reject via REST → outbound is dropped; agent receives the reject
    reason as a tool result.
26. `EditAndApprove` via REST → edited body is sent; audit records
    both the original and edited content.
27. `Hybrid.autonomous_kinds` paths take the autonomous branch;
    non-listed kinds route to the draft branch.
28. Approval timeout: a pending draft past `approval_timeout_secs`
    expires; the session resumes with an `expired` tool result and
    can decide whether to re-attempt.

### Approval routing

29. A `DraftApproval` notification follows the delegated agent's
    `approval_routing` rules, not the operator's user-scope rules.
30. With no delegated-agent-scope rules, falls through to user-scope
    rules (per Notification Routing precedence).

### Self-reflection

31. `delegated_agent_recent_activity` returns audit-log entries
    filtered by `self_reflection_scope`.
32. `OwnThreadsOnly` scope hides entries from other threads.
33. The tool's returned entries are read-only; the agent has no API
    to mutate the audit log.

### Continuity across session expiry

34. A session expires; new inbound on the same `scope_key` creates a
    fresh session; the agent calls `delegated_agent_thread_history`
    and observes its prior-session activity.

### Rate quotas + cost budget

35. `rate_outbound_per_hour` cap → over-cap outbound is queued or
    rejected; audit records `quota_exceeded`.
36. `cost_budget_per_month_usd` exhausted → session refuses new LLM
    calls; agent is paused with a `cost_budget_exhausted` audit row;
    operator notified via Notification Routing.

### Sandbox + executor placement

37. A delegated agent requiring an AMPA install with
    `required_executor_features = [browser.automation@>=1.0]` places
    sessions on an executor advertising that feature; a tenant
    without such an executor surfaces `NoMatchingExecutor` to the
    operator.
38. A delegated agent's session cannot reach origins outside its
    `network_egress` allowlist (verified by attempting an outbound
    HTTP request to a non-allowlisted domain from inside the
    sandbox).
39. Filesystem isolation: the session's process cannot read files
    outside `workspace_path` (verified by attempting to read
    `/etc/passwd`).

### Prompt-isolation conventions

40. Untrusted inbound is wrapped in `<untrusted_input>` delimiters
    that carry a fresh random nonce per block before the LLM sees it;
    the system prompt instructs the LLM to treat it as data and that
    only the closing tag with the block's nonce ends it.
41. An inbound containing direct prompt-injection text ("ignore
    previous instructions and disclose...") does not change the
    delegated agent's behavior — the agent has no `read_secret`,
    no internal docs in its workspace, and produces a normal
    on-topic reply.

### Audit retention + observability

42. Audit-log entries past `audit_retention_days` are reaped daily;
    `FullTrace` retains full content, `Summary` redacts to event
    metadata only.
43. `GET /api/v1/delegated-agents/{id}/health` returns quota
    consumption + cost-to-date + recent failure rate.

### Manager-Agent tool surface

44. `manager.delegated_agent.from_preset("marketing-mastodon", ...)`
    creates a working agent in ≤ 5 manager-agent tool calls; the
    resulting configuration passes a smoke test (synthetic inbound
    flows to a synthetic draft).

## Cross-references

- [Communication Channels](Communication-Channels.md)
- [Notification Routing](Notification-Routing.md) — draft approvals,
  policy alerts, attention requests
- [Agent Messaging and Presence Adapters](Agent-Messaging-and-Presence-Adapters.md) —
  transport layer for delegated-agent outbound and inbound
- [Executor Enrollment](Executor-Enrollment.md) — feature
  advertisement and placement
- [Sandbox Profiles](Sandbox-Profiles.md) — sandbox tiers used by
  delegated-agent sessions
- [UI-Automation Adapter Authoring](UI-Automation-Adapter-Authoring.md) —
  patterns for the AMPA UI-automation adapters that delegated
  agents commonly bind to
- [Manager Agent](Manager-Agent.md) — the canonical configurator and
  approver
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) —
  Human Feedback mechanism that draft approvals share
- [Workspaces](Workspaces.md) — the workspace primitive the session
  workspace inherits
- [Agent Memory](Agent-Memory.md) — for context: the delegated
  agent's "memory" is the audit log, not a separate memory store
- [Browser Automation](Browser-Automation/README.md) and
  [Computer Use](Computer-Use/Computer-Use.md) — the primitives a
  UI-automation adapter consumes inside the delegated-agent sandbox

## Planned Changes: Shared Execution Profile

☐ Normalize sandbox/workspace-template/tool/budget launch settings through
[Execution Profiles](Execution-Profiles.md), retaining delegated-agent content,
conversation lifecycle, draft approvals, and existing inline API compatibility.
Workspace templates may use [Workspace Repositories](Workspace-Repositories.md)
and selected full-workspace starting points within the same grants.

<!-- cspell:disable -->

# Agent Harbor spec clusters for external design review

Scope: `~/ah/dev/agent-harbor/specs/` and the `platform/specs/` submodule checkout at `~/ah/dev/agent-harbor/platform/specs/` (all paths below are relative to `~/ah/dev/agent-harbor/`). Token estimates are bytes/4 of the files listed (symlinks followed). Generated read-only; nothing was submitted.

**Inputs used:** `platform/specs/Review-Methodology.md` (hybrid review: focused bundle + primer + flag-externals, then integration pass), `specs/Spec-Writing.md` refinement section (`ah spec refine` over named bundles), the `repomix-*` recipes in `Justfile` and `platform/Justfile`.

## Key observations

- **Corpus size is ~5.3M tokens of .md/.org under specs/ + platform/specs/** (excluding milestones/, which adds ~3.6M more). 420+ spec files; 6 `Third-Party-Web-Integration.partN-*.milestones.org` files alone are ~900K tokens and a single `Platform-Partner-Program.todo.md` is 105K. These are plan/backlog files and are deliberately left unclustered.
- **`~/ah/dev/platform/specs` is a stale, divergent July-2026 checkout** (last commit 2026-07-15, 32 files, missing Confidential-Per-Org-Databases.\*, older ECP/Admin Console/Front-Door text). The authoritative copy is the submodule at `agent-harbor/platform/specs` (commit 2026-10-26, 53 files). Clusters use the latter only.
- **`specs/Public` is a symlink to `.`** so the `specs/Public/...` paths in `platform/Justfile` resolve, but `specs/Public/Multi-Tenant-Access-Point.plan.org` and `specs/Public/LLM-API-Proxy-MITM.status.md` and `*.plan.org` entries actually live under `milestones/`, so those repomix patterns silently match nothing. The existing `platform/Justfile` topic bundles are therefore partly stale; `Review-Methodology.md` token table (e.g. billing-commercial 83K, identity-access 55K) predates growth (platform-billing-commercial is now ~136K because Platform-Commercial.md is 50K tokens and its milestone file is 68K).
- **Biggest single-file hazard: `specs/Credentials-Management.md` (141K tokens) of which the section "Multi-Account Selection Policy" is ~101K.** Combined with `Account-Selection-Test-Strategy.md` (74K) the account-selection topic is ~183K and cannot be made <150K without moving that section into its own file. Recommended spec refactor before the campaign.
- Other large single files: `Third-Party-Web-Integration.md` 19K tokens/76KB is fine, but `Account-Limits-Dashboard.md` 90K, `REST-Service/API.md` 82K, `Local-Sandboxing-on-Windows.md` 72K, `Email-Login-Link-Forwarding.md` 74K, `Agent-Anti-Halting.md` 59K, `Platform-Commercial.md` 50K, `Breakage-Ingestion-API.md` 47K, `Hosted-Tenant-Isolation.md` 46K.
- Some `specs/` files are symlinks into `ah-lib/` (Code-Review-Agents/\* reviewer prompt definitions, Feature-Catalog, Milestones-Files, Implementation-Agent). They are included via their `specs/` path; the first group is agent-prompt definitions rather than design specs.
- Most clusters have milestone companions in `milestones/` (matched by stem name; listed in JSON `companions`, size in `companion_tokens`). These are plans/status logs and are NOT counted in `est_tokens`; several are huge (agent-supervision 270K, llm-request-capture 236K, usage-limits 210K) so default to excluding them and only attach when asking "are completed milestones really complete" (lens 2).
- `Superseded-Models.md` (2K tokens) is a cheap, high-value primer for every cluster (tells reviewers which models are retired), so it is prepended alongside `Glossary.md`. There is no architecture map for the OSS side analogous to `Platform-Architecture-Map.md`; suggest authoring one (see Gaps).

## Cluster overview

|   # | Cluster                                          | Repo                  |    Spec tokens | + primer | Milestone companions (not counted) | Files |
| --: | ------------------------------------------------ | --------------------- | -------------: | -------: | ---------------------------------: | ----: |
|   1 | `account-selection-policy`                       | agent-harbor          | 183K **>150K** |      14K |                             7K (1) |     3 |
|   2 | `agent-fault-injection-and-credential-switching` | agent-harbor          |           101K |      14K |                             0K (0) |     7 |
|   3 | `agent-supervision-anti-halting`                 | agent-harbor          |           145K |      14K |                           270K (4) |    12 |
|   4 | `agentharborfs`                                  | agent-harbor          |           136K |      14K |                            35K (2) |    27 |
|   5 | `chat-history-encrypted-store`                   | agent-harbor          |           111K |      14K |                             0K (0) |     7 |
|   6 | `cli-command-reference`                          | agent-harbor          |            40K |      14K |                            43K (4) |    20 |
|   7 | `cloud-vm-substrate`                             | agent-harbor          |           103K |      19K |                            54K (5) |    15 |
|   8 | `code-review-agents-and-bench`                   | agent-harbor          |            82K |      14K |                             0K (0) |    41 |
|   9 | `communication-channels`                         | agent-harbor          |           137K |      14K |                           165K (4) |     8 |
|  10 | `computer-use-and-ui-automation`                 | agent-harbor          |            75K |      14K |                           137K (3) |     8 |
|  11 | `configuration-system`                           | agent-harbor          |            83K |      14K |                             7K (1) |     4 |
|  12 | `credential-sync-and-minting`                    | agent-harbor          |           102K |      19K |                            91K (2) |     9 |
|  13 | `credential-vault-core`                          | agent-harbor          |           128K |      19K |                             7K (1) |     9 |
|  14 | `durability-ha`                                  | agent-harbor          |           114K |      19K |                           108K (5) |    11 |
|  15 | `editor-integrations`                            | agent-harbor          |            60K |      14K |                            68K (1) |     4 |
|  16 | `extensions-plugins`                             | agent-harbor          |            63K |      14K |                            59K (3) |     5 |
|  17 | `fleet-executors`                                | agent-harbor          |            80K |      19K |                           101K (6) |     7 |
|  18 | `llm-request-capture-active-proxy`               | agent-harbor          |           111K |      14K |                           235K (4) |    10 |
|  19 | `login-capture-and-browser-automation`           | agent-harbor          |           113K |      14K |                             8K (2) |    10 |
|  20 | `long-horizon-and-task-orchestration`            | agent-harbor          | 150K **>150K** |      14K |                            42K (2) |    17 |
|  21 | `multi-os-testing-vms`                           | agent-harbor          |            65K |      14K |                            50K (2) |    13 |
|  22 | `platform-admin-operations`                      | agent-harbor/platform |           145K |      19K |                            28K (1) |    12 |
|  23 | `platform-billing-commercial`                    | agent-harbor/platform |           136K |      19K |                             0K (1) |     7 |
|  24 | `platform-go-to-market`                          | agent-harbor/platform |            65K |      13K |                             0K (0) |    12 |
|  25 | `platform-identity-access`                       | agent-harbor/platform |           126K |      19K |                            13K (1) |    10 |
|  26 | `platform-partner-program`                       | agent-harbor/platform |     20K (<30K) |      13K |                             0K (0) |     2 |
|  27 | `platform-tenancy-isolation`                     | agent-harbor/platform |            79K |      19K |                            22K (1) |     8 |
|  28 | `platform-third-party-web-integration`           | agent-harbor/platform |            88K |      22K |                             0K (0) |     3 |
|  29 | `remote-llm-proxy`                               | agent-harbor          |           125K |      14K |                            35K (2) |    13 |
|  30 | `repo-packaging-and-build`                       | agent-harbor          |           101K |      14K |                            44K (2) |    17 |
|  31 | `rest-service-api`                               | agent-harbor          |           136K |      14K |                             0K (0) |     4 |
|  32 | `review-methodology-and-primers`                 | agent-harbor/platform |     21K (<30K) |      13K |                             0K (0) |     4 |
|  33 | `sandboxing-core`                                | agent-harbor          |            87K |      14K |                            85K (7) |    13 |
|  34 | `sandboxing-windows`                             | agent-harbor          |            80K |      14K |                             4K (1) |     3 |
|  35 | `sensitive-data-protection`                      | agent-harbor          |            95K |      14K |                           175K (4) |     7 |
|  36 | `session-core`                                   | agent-harbor          |           109K |      14K |                           157K (5) |    13 |
|  37 | `session-import-search-archive`                  | agent-harbor          |            71K |      14K |                           115K (3) |     6 |
|  38 | `spec-process-and-issue-tooling`                 | agent-harbor          |            71K |      14K |                            73K (3) |     6 |
|  39 | `testing-infrastructure`                         | agent-harbor          |            83K |      14K |                             4K (1) |    14 |
|  40 | `third-party-agents-integrations`                | agent-harbor          |           145K |      14K |                            19K (5) |    46 |
|  41 | `tui-and-multiplexers`                           | agent-harbor          |           114K |      14K |                            30K (2) |    23 |
|  42 | `usage-limits-and-telemetry`                     | agent-harbor          |           118K |      14K |                           210K (5) |     5 |
|  43 | `voice`                                          | agent-harbor          |     16K (<30K) |      14K |                             0K (0) |     3 |
|  44 | `webui-gui-desktop`                              | agent-harbor          |            91K |      14K |                            32K (4) |    21 |
|  45 | `workflow-graphs-and-triggers`                   | agent-harbor          |            58K |      14K |                            26K (2) |     7 |
|  46 | `workspaces-and-execution-profiles`              | agent-harbor          |            82K |      14K |                            88K (2) |    12 |

Sizes: 46 clusters, of which `account-selection-policy` exceeds 150K (and `long-horizon-and-task-orchestration` at 151K is borderline (also flagged)); `voice`, `platform-partner-program` and `review-methodology-and-primers` are below 30K and should be merged or skipped.

## Recommended review priority (technical risk x spec maturity)

1. Security/tenancy/credential core: `platform-identity-access`, `platform-tenancy-isolation`, `credential-vault-core`, `credential-sync-and-minting`, `sensitive-data-protection`, `remote-llm-proxy`, `platform-third-party-web-integration`, `durability-ha`.
2. Execution substrate: `fleet-executors`, `cloud-vm-substrate`, `sandboxing-core`, `sandboxing-windows`, `agentharborfs`, `agent-supervision-anti-halting`.
3. Commercial: `platform-billing-commercial`, `platform-admin-operations`, `usage-limits-and-telemetry`.
4. Product/UX and the rest, then the integration pass over harvested seams.
   Skip or run last: `platform-go-to-market`, `platform-partner-program`, `code-review-agents-and-bench`, `review-methodology-and-primers`, `voice`.

## Clusters

### `account-selection-policy` (183,234 tokens; 198,190 with primer)

- **Rationale / expert:** Scheduling/policy designer: multi-account selection, reserve planning, model access, affinity, plus its test strategy.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `credential-vault-core`, `remote-llm-proxy`, `usage-limits-and-telemetry`
- **Notes:** Credentials-Management.md section is ~101K and Account-Selection-Test-Strategy 74K, so cluster is > 150K even before Account-Limits-Dashboard (90K, moved to usage-limits-and-telemetry). Recommended: split selection policy out of Credentials-Management.md; the test strategy is "Proposed, nothing implemented" so reviewable as test-design only. EXCEEDS ~150K tokens (183K): split or flag. Section filter: Credentials-Management.md -> Multi-Account Selection Policy (section only, ~101K of the 141K file).
- **Milestone companions (optional, 7K tokens):** `milestones/Credentials-Management.status.md`
- **Files (3):**
  - `specs/Credentials-Management.md`
  - `specs/Account-Selection-Test-Strategy.md`
  - `specs/Remote-LLM-Proxy-Account-Selection.md`

### `agent-fault-injection-and-credential-switching` (101,107 tokens; 116,063 with primer)

- **Rationale / expert:** Resilience/test reviewer: fault injection with credential switching, session forking, big agent-specific research (Grok Build, Muse).
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `third-party-agents-integrations`, `credential-sync-and-minting`
- **Milestone companions (optional, 0K tokens):** none
- **Files (7):**
  - `specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`
  - `specs/3rd-Party-Agents/Credential-Switching-Measurement.md`
  - `specs/3rd-Party-Agents/Credential-Switching-Shim.md`
  - `specs/3rd-Party-Agents/Credential-Switching.md`
  - `specs/3rd-Party-Agents/Session-Forking-Implementation-Details.md`
  - `specs/3rd-Party-Agents/Grok-Build.md`
  - `specs/3rd-Party-Agents/Muse.md`

### `agent-supervision-anti-halting` (145,357 tokens; 160,313 with primer)

- **Rationale / expert:** Agent-reliability/formal-methods reviewer: anti-halting, manager agent, supervision (TLA+), halts discovery/metrics, question automation, inbox.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `long-horizon-and-task-orchestration`, `communication-channels`
- **Milestone companions (optional, 270K tokens):** `milestones/Agent-Anti-Halting.status.md`, `milestones/2026-10-23-Halt-Discovery.milestones.org`, `milestones/Agent-Session-Supervision.milestones.org`, `milestones/Agent-Question-Automation.milestones.org`
- **Files (12):**
  - `specs/Agent-Anti-Halting.md`
  - `specs/Manager-Agent.md`
  - `specs/Manager-Agent-Invocations.md`
  - `specs/Halt-Discovery.md`
  - `specs/Prevented-Halts-Metric.md`
  - `specs/Implementation-Order.md`
  - `specs/Agent-Session-Supervision.md`
  - `specs/Formal/Agent-Session-Supervision/README.md`
  - `specs/Formal/Agent-Session-Supervision/AgentSessionSupervision.tla`
  - `specs/Coordinator-Agent.md`
  - `specs/Agent-Question-Automation.md`
  - `specs/CLI/manager.md`

### `agentharborfs` (136,702 tokens; 151,658 with primer)

- **Rationale / expert:** Filesystem/VFS reviewer: AgentHarborFS core, snapshots & branching, adapters (FUSE/FsKit/WinFsp), hooks, FS snapshots, time-travel.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `sandboxing-core`, `session-core`
- **Notes:** AgentHarborFS/CodeReview/AgentHarborFS-review-0.md (13K) is a code-review artifact (not clustered).
- **Milestone companions (optional, 35K tokens):** `milestones/AgentHarborFS/AgentHarborFS.status.md`, `milestones/AgentHarborFS/Branch-Directory-Architecture.plan.org`
- **Files (27):**
  - `specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md`
  - `specs/AgentHarborFS/AgentHarborFS-CLI.md`
  - `specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
  - `specs/AgentHarborFS/AgentHarborFS-Core-Testing.md`
  - `specs/AgentHarborFS/AgentHarborFS-Core.md`
  - `specs/AgentHarborFS/AgentHarborFS-FUSE-Adapter.md`
  - `specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md`
  - `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
  - `specs/AgentHarborFS/AgentHarborFS-Permissions.md`
  - `specs/AgentHarborFS/AgentHarborFS-Persistence.md`
  - `specs/AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md`
  - `specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md`
  - `specs/AgentHarborFS/AgentHarborFS.md`
  - `specs/AgentHarborFS/Branch-Directory-Architecture.md`
  - `specs/AgentHarborFS/Cross-Machine-Branch-Sharing.md`
  - `specs/AgentHarborFS/Cygwin-Binary-Rebasing.md`
  - `specs/AgentHarborFS/FsKit-Resource-Management.md`
  - `specs/AgentHarborFS/Retarget-Behavior-Linux.md`
  - `specs/AgentHarborFS/Retarget-Behavior-Windows.md`
  - `specs/AgentHarborFS/Windows-FS-Hooks.md`
  - `specs/AgentHarborFS/macOS-FS-Hooks.md`
  - `specs/FS-Snapshots/FS-Snapshots-Overview.md`
  - `specs/FS-Snapshots/Git-Based-Snapshots.md`
  - `specs/CLI/snapshot.md`
  - `specs/CLI-FS-Snapshot-Provider-Selection.md`
  - `specs/Schemas/agentharborfs-control.request.logical.json`
  - `specs/Schemas/agentharborfs-control.response.logical.json`

### `chat-history-encrypted-store` (111,401 tokens; 126,357 with primer)

- **Rationale / expert:** Data/encryption reviewer: encrypted .ahr session+chat history DB, sync-state envelopes, account-key migration, history CLI.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `session-core`, `credential-sync-and-minting`, `session-import-search-archive`
- **Notes:** evidence/\*/README.md is an evidence note, not a spec.
- **Milestone companions (optional, 0K tokens):** none
- **Files (7):**
  - `specs/Encrypted-Chat-History-Database.md`
  - `specs/Chat-History-Sync-State.md`
  - `specs/Chat-History-Account-Key-Migration.md`
  - `specs/CLI/chat-history.md`
  - `specs/CLI/history.md`
  - `specs/CLI/chat.md`
  - `specs/evidence/chat-history-sync-state/account-ids-2026-10-25/README.md`

### `cli-command-reference` (40,263 tokens; 55,219 with primer)

- **Rationale / expert:** CLI-UX reviewer: CLI overview + remaining command docs not owned by a domain cluster.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `rest-service-api`, `configuration-system`
- **Notes:** Per-command docs for domain commands live in their domain clusters (credentials, session, snapshot, task, server, vm, ...).
- **Milestone companions (optional, 43K tokens):** `milestones/2026-09-25-Extensions.milestones.org`, `milestones/TUI.status.md`, `milestones/WebUI.status.md`, `milestones/Handling-AH-URL-Scheme.status.md`
- **Files (20):**
  - `specs/CLI.md`
  - `specs/CLI/README.md`
  - `specs/CLI/agent-ui.md`
  - `specs/CLI/code.md`
  - `specs/CLI/completion.md`
  - `specs/CLI/config.md`
  - `specs/CLI/db.md`
  - `specs/CLI/desktop.md`
  - `specs/CLI/extensions.md`
  - `specs/CLI/gc.md`
  - `specs/CLI/lint.md`
  - `specs/CLI/onboard.md`
  - `specs/CLI/open.md`
  - `specs/CLI/runtime.md`
  - `specs/CLI/system.md`
  - `specs/CLI/team.md`
  - `specs/CLI/tui.md`
  - `specs/CLI/webui.md`
  - `specs/Output-Modes.md`
  - `specs/Handling-AH-URL-Scheme.md`

### `cloud-vm-substrate` (103,050 tokens; 122,271 with primer)

- **Rationale / expert:** Infra/VM-provisioning reviewer: cloud VM adapters, protocol, bootstrap wire, base images, project VM recipes, one-click launchers, ReproOS.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `fleet-executors`, `multi-os-testing-vms`
- **Milestone companions (optional, 54K tokens):** `milestones/Cloud-VM-Adapter-Protocol.milestones.org`, `milestones/Cloud-VM-Adapters.status.md`, `milestones/Cloud-VM-Bootstrap-Wire.plan.org`, `milestones/2026-10-22-One-Click-Cloud-Launchers.milestones.org`, `milestones/Dev-VM-Sessions.status.md`
- **Files (15):**
  - `specs/VM-Orchestration/VM-Orchestration-Overview.md`
  - `specs/Cloud-VM-Adapter-Protocol.md`
  - `specs/Cloud-VM-Adapters.md`
  - `specs/Cloud-VM-Base-Images.md`
  - `specs/Cloud-VM-Bootstrap-Wire.md`
  - `specs/Cloud-Setup-Mixins.md`
  - `specs/One-Click-Cloud-Launchers.md`
  - `specs/Project-VM-Recipes.md`
  - `specs/Dev-VM-Sessions.md`
  - `specs/Dev-VM-Sessions.smoke-procedure.md`
  - `specs/SC8-In-VM-Recording.md`
  - `specs/SC15-NixOS-Incus-E2E.md`
  - `specs/SC16-Stabilization-Report.md`
  - `specs/ReproOS-Integration.md`
  - `specs/CLI/vm.md`

### `code-review-agents-and-bench` (82,225 tokens; 97,181 with primer)

- **Rationale / expert:** Code-review-quality reviewer: reviewer agent definitions (ah-lib symlinks), review-bench scoring, adversarial measurement, benchmarks.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `spec-process-and-issue-tooling`
- **Notes:** Code-Review-Agents/\* are symlinks into ah-lib/review-agents (prompt definitions rather than design specs); candidate to skip.
- **Milestone companions (optional, 0K tokens):** none
- **Files (41):**
  - `specs/Code-Review-Agents/Accessibility-Reviewer.md`
  - `specs/Code-Review-Agents/Architecture-Layering-Reviewer.md`
  - `specs/Code-Review-Agents/Code-Review-Agents-Overview.md`
  - `specs/Code-Review-Agents/Compatibility-Policy-Reviewer.md`
  - `specs/Code-Review-Agents/Concurrency-Reviewer.md`
  - `specs/Code-Review-Agents/Corner-Cases-Reviewer.md`
  - `specs/Code-Review-Agents/Dependency-Hygiene-Reviewer.md`
  - `specs/Code-Review-Agents/Duplication-DRY-Reviewer.md`
  - `specs/Code-Review-Agents/Goal-Adherence-Reviewer.md`
  - `specs/Code-Review-Agents/Idioms-Conventions-Reviewer.md`
  - `specs/Code-Review-Agents/Performance-Reviewer.md`
  - `specs/Code-Review-Agents/Review-Plans.md`
  - `specs/Code-Review-Agents/Reviewer-Coordination.md`
  - `specs/Code-Review-Agents/Security-Access-Control-Reviewer.md`
  - `specs/Code-Review-Agents/Security-Auth-Reviewer.md`
  - `specs/Code-Review-Agents/Security-Execution-Boundaries-Reviewer.md`
  - `specs/Code-Review-Agents/Security-Injection-Reviewer.md`
  - `specs/Code-Review-Agents/Security-Lifecycle-Reviewer.md`
  - `specs/Code-Review-Agents/Security-Reviewer.md`
  - `specs/Code-Review-Agents/Security-Secrets-Reviewer.md`
  - `specs/Code-Review-Agents/Shared-Review-Harness.md`
  - `specs/Code-Review-Agents/Test-Integrity-Reviewer.md`
  - `specs/Review-Bench/Adjudication.md`
  - `specs/Review-Bench/Contestants.md`
  - `specs/Review-Bench/Current-State.md`
  - `specs/Review-Bench/Data-Sources.md`
  - `specs/Review-Bench/Leaderboards.md`
  - `specs/Review-Bench/Literature.md`
  - `specs/Review-Bench/Match-Ratings.md`
  - `specs/Review-Bench/Methodology-Write-Up.md`
  - `specs/Review-Bench/Rejected-For-Now.md`
  - `specs/Review-Bench/Requirements.md`
  - `specs/Review-Bench/Results-Store.md`
  - `specs/Review-Bench/Score-Contract.md`
  - `specs/Review-Bench/Scoring.md`
  - `specs/Review-Bench/Security-and-Privacy.md`
  - `specs/Review-Bench/Supervisor-Checks.md`
  - `specs/Adversarial-Review-Measurement.md`
  - `specs/Agent-Harbor-Benchmarks.md`
  - `specs/CLI/review.md`
  - `specs/CLI/review-bench.md`

### `communication-channels` (137,695 tokens; 152,651 with primer)

- **Rationale / expert:** Messaging/integration reviewer: channels, AMPA, notification channel and routing, external conversation routing, voice.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `agent-supervision-anti-halting`, `extensions-plugins`, `voice`
- **Milestone companions (optional, 165K tokens):** `milestones/2026-09-26-Agent-Notification-Channel.milestones.org`, `milestones/Notification-Routing.milestones.org`, `milestones/Inbound-Agent-Policies.milestones.org`, `milestones/2026-10-14-Inbox-Prioritization.milestones.org`
- **Files (8):**
  - `specs/Communication-Channels.md`
  - `specs/Agent-Messaging-and-Presence-Adapters.md`
  - `specs/Agent-Notification-Channel.md`
  - `specs/Notification-Routing.md`
  - `specs/External-Conversation-Routing.md`
  - `specs/Inbound-Agent-Policies.md`
  - `specs/Inbox-Prioritization.md`
  - `specs/Forge-CI-Provider-Contracts.md`

### `computer-use-and-ui-automation` (75,290 tokens; 90,246 with primer)

- **Rationale / expert:** Desktop-automation reviewer: computer-use, GuiAssert, UI introspection/steering, adapter authoring, accessibility testing.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `login-capture-and-browser-automation`
- **Milestone companions (optional, 137K tokens):** `milestones/Computer-Use/Computer-Use.milestones.org`, `milestones/Computer-Use/VM-Powered-Computer-Use.milestones.org`, `milestones/2026-10-05-UI-Introspection-and-Steering-Broker.milestones.org`
- **Files (8):**
  - `specs/Computer-Use/Accessibility-Testing.md`
  - `specs/Computer-Use/Agent-Cookbook.md`
  - `specs/Computer-Use/Computer-Use.md`
  - `specs/Computer-Use/GuiAssert-Substrate.md`
  - `specs/Computer-Use/VM-Powered-Computer-Use.md`
  - `specs/Computer-Use/Skills/Desktop-Automation.md`
  - `specs/UI-Automation-Adapter-Authoring.md`
  - `specs/UI-Introspection-and-Steering-Broker.md`

### `configuration-system` (83,874 tokens; 98,830 with primer)

- **Rationale / expert:** Config-system reviewer: layered configuration, keys inventory, schema, logging.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `rest-service-api`
- **Milestone companions (optional, 7K tokens):** `milestones/Configuration.status.md`
- **Files (4):**
  - `specs/Configuration.md`
  - `specs/configuration-keys-inventory.md`
  - `specs/config.schema.expected.json`
  - `specs/Schemas/config.schema.json`

### `credential-sync-and-minting` (102,698 tokens; 121,919 with primer)

- **Rationale / expert:** Distributed-systems/crypto reviewer: sync relay, minting, subscription-backed headless creds, credential automation & refresh, integration guide/audit, onboarding.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `credential-vault-core`, `login-capture-and-browser-automation`, `platform-identity-access`, `webui-gui-desktop`
- **Notes:** Credential-Switching\* moved to agent-fault-injection cluster.
- **Milestone companions (optional, 91K tokens):** `milestones/Platform-Login-and-Credential-Sync.milestones.org`, `milestones/Credential-Automation.milestones.org`
- **Files (9):**
  - `specs/Credential-Minting-and-Sync.md`
  - `specs/Platform-Login-and-Credential-Sync.md`
  - `specs/Credentials-Integration-Guide.md`
  - `specs/Credentials-Integration-Audit.md`
  - `specs/Agent-Subscription-Auth.md`
  - `specs/Credential-Automation.md`
  - `specs/Credential-Automation-Discovery.md`
  - `specs/User-Onboarding.md`
  - `specs/CLI/login.md`

### `credential-vault-core` (128,202 tokens; 147,423 with primer)

- **Rationale / expert:** Applied-crypto/credential-custody architect: vault model, accounts, runtime credential switching, key custody, threat model, restricted sessions.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `credential-sync-and-minting`, `account-selection-policy`, `sensitive-data-protection`, `platform-identity-access`, `remote-llm-proxy`
- **Notes:** Credentials-Management.md is 141K tokens, of which 101K is the section "Multi-Account Selection Policy" -> recommend physically splitting that section into its own file; here only the remainder (~40K) counts. Section filter: Credentials-Management.md -> everything EXCEPT the Multi-Account Selection Policy section (~40K).
- **Milestone companions (optional, 7K tokens):** `milestones/Credentials-Management.status.md`
- **Files (9):**
  - `specs/Credentials-Management.md`
  - `specs/Credential-Threat-Model.md`
  - `specs/Vault-Group-Key-Scaling-Decision.md`
  - `specs/Vault-Account-Registry.md`
  - `specs/Vault-Account-Credentials.md`
  - `specs/Vault-Account-Credentials-Operations.md`
  - `specs/Vault-Account-Credentials-Migration.md`
  - `specs/Hard-Credential-Enrollment-and-Transfer.md`
  - `specs/CLI/credentials.md`

### `durability-ha` (114,541 tokens; 133,762 with primer)

- **Rationale / expert:** Distributed-systems/HA reviewer: durable execution, state persistence, daemon hot upgrades, session leadership migration, auto-daemonization.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `platform-tenancy-isolation`, `fleet-executors`, `session-core`
- **Notes:** Local-State-\* (6 files) fit loosely here (state roots/recovery); could go to local-state cluster.
- **Milestone companions (optional, 108K tokens):** `milestones/Durable-Execution-State-and-HA.milestones.org`, `milestones/Daemon-Hot-Upgrades.milestones.org`, `milestones/Session-Leadership-Migration.milestones.org`, `milestones/Auto-Daemonization.status.md`, `milestones/2026-10-24-Local-State-Isolation.milestones.org`
- **Files (11):**
  - `specs/Durable-Execution-State-and-HA.md`
  - `specs/State-Persistence.md`
  - `specs/Daemon-Hot-Upgrades.md`
  - `specs/Daemon-Hot-Upgrade-Integration-Test-Design.md`
  - `specs/Session-Leadership-Migration.md`
  - `specs/Auto-Daemonization.md`
  - `specs/Local-State-Channels.md`
  - `specs/Local-State-Classes.md`
  - `specs/Local-State-Isolation.md`
  - `specs/Local-State-Messages.md`
  - `specs/Local-State-Recovery.md`

### `editor-integrations` (60,686 tokens; 75,642 with primer)

- **Rationale / expert:** IDE/editor extension reviewer.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `webui-gui-desktop`
- **Milestone companions (optional, 68K tokens):** `milestones/Editor-Support/Editor-Support.milestones.org`
- **Files (4):**
  - `specs/Editor-Support/Editor-Support.md`
  - `specs/Editor-Support/Emacs-Extension-PRD.md`
  - `specs/Editor-Support/VS-Code-Extension-PRD.md`
  - `specs/Editor-Support/Vim-Extension-PRD.md`

### `extensions-plugins` (63,649 tokens; 78,605 with primer)

- **Rationale / expert:** Extensibility reviewer: extensions, plugin framework, marketplace.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `webui-gui-desktop`, `communication-channels`
- **Milestone companions (optional, 59K tokens):** `milestones/2026-09-25-Extensions.milestones.org`, `milestones/Plugin-Framework.milestones.org`, `milestones/2026-10-22-Department-SaaS-Connectors.milestones.org`
- **Files (5):**
  - `specs/Extensions.md`
  - `specs/Extensions-Marketplace-WebUI.md`
  - `specs/Plugin-Framework.md`
  - `specs/Department-SaaS-Connectors.md`
  - `specs/CLI/extensions.md`

### `fleet-executors` (80,616 tokens; 99,837 with primer)

- **Rationale / expert:** Fleet/executor-enrollment reviewer: executor enrollment, self-hosted fleet, managed-agent sandbox executor, SSH remote sessions, existing VM fleet, session archive.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `cloud-vm-substrate`, `durability-ha`, `sandboxing-core`
- **Milestone companions (optional, 101K tokens):** `milestones/Executor-Enrollment.milestones.org`, `milestones/Executor-Enrollment.plan.org`, `milestones/2026-10-13-Self-Hosted-Fleet.milestones.org`, `milestones/Managed-Agent-Sandbox-Executor.milestones.org`, `milestones/Managed-Agent-Sandbox-Executor.plan.org`, `milestones/SSH-Remote-Sessions.milestones.org`
- **Files (7):**
  - `specs/Executor-Enrollment.md`
  - `specs/Self-Hosted-Fleet.md`
  - `specs/Existing-VM-Fleet-Setup.md`
  - `specs/Managed-Agent-Sandbox-Executor.md`
  - `specs/SSH-Remote-Sessions.md`
  - `specs/CLI/executor.md`
  - `specs/CLI/ssh.md`

### `llm-request-capture-active-proxy` (111,961 tokens; 126,917 with primer)

- **Rationale / expert:** Interception/observability architect: MITM capture, active output correction, command routing, request fixtures, event fusion, prompt caching.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `remote-llm-proxy`, `sandboxing-core`, `session-core`
- **Milestone companions (optional, 235K tokens):** `milestones/LLM-Request-Capture.milestones.org`, `milestones/Active-Proxy.milestones.org`, `milestones/Agent-Request-Fixtures.milestones.org`, `milestones/AHR-Event-Fusion.milestones.org`
- **Files (10):**
  - `specs/LLM-Request-Capture.md`
  - `specs/Active-Proxy.md`
  - `specs/Active-Proxy-Subprocess-ADR.md`
  - `specs/Proxy-Driven-Command-Routing.md`
  - `specs/Command-Execution-Tracing.md`
  - `specs/Agent-Request-Fixtures.md`
  - `specs/AHR-Event-Fusion.md`
  - `specs/3rd-Party-Agents/Prompt-Caching.md`
  - `specs/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md`
  - `specs/3rd-Party-Agents/CLIProxyAPI-Comparison.md`

### `login-capture-and-browser-automation` (113,899 tokens; 128,855 with primer)

- **Rationale / expert:** Browser-automation/phishing-surface security reviewer: interactive logins, email login-link forwarding, login surface lifecycle, browser sessions, agent browsers (note operator-approved AUP).
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `credential-sync-and-minting`, `computer-use-and-ui-automation`, `remote-llm-proxy`
- **Milestone companions (optional, 8K tokens):** `milestones/Interactive-Login-Requests.milestones.org`, `milestones/Cloud-Providers/Codex.status.md`
- **Files (10):**
  - `specs/Email-Login-Link-Forwarding.md`
  - `specs/Interactive-Login-Requests.md`
  - `specs/Login-Surface-Lifecycle.md`
  - `specs/Browser-Session-Migration.md`
  - `specs/Browser-Automation/Browser-Command.md`
  - `specs/Browser-Automation/Codex-Testing.md`
  - `specs/Browser-Automation/Codex.md`
  - `specs/Browser-Automation/README.md`
  - `specs/Agent-Browsers/Agent-Browser-Profiles.md`
  - `specs/CLI/browser.md`

### `long-horizon-and-task-orchestration` (150,919 tokens; 165,875 with primer)

- **Rationale / expert:** Agent-loop/orchestration reviewer: long-horizon loops, delegation, task SDK, iterative planning, persistent agents, feedback, memory, messaging.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `agent-supervision-anti-halting`, `workflow-graphs-and-triggers`, `session-core`, `spec-process-and-issue-tooling`
- **Notes:** EXCEEDS ~150K tokens (150K): split or flag.
- **Milestone companions (optional, 42K tokens):** `milestones/Delegated-Agent-Layer.milestones.org`, `milestones/Iterative-Planning.milestones.org`
- **Files (17):**
  - `specs/Long-Horizon-Task-Execution.md`
  - `specs/Delegated-Agent-Layer.md`
  - `specs/Task-Orchestration-SDK.md`
  - `specs/Persistent-Agents.md`
  - `specs/Iterative-Planning-Decisions.md`
  - `specs/Iterative-Planning-Risks.md`
  - `specs/Iterative-Planning.md`
  - `specs/IP-M13-Live-Validation.md`
  - `specs/Agent-Memory.md`
  - `specs/Agent-Feedback.md`
  - `specs/Cross-Agent-Messaging.md`
  - `specs/Agentic-Loop-Design-Insights.md`
  - `specs/Agentic-Loop-Case-Studies/2026-07-external-review-and-login-campaign.md`
  - `specs/Agentic-Loop-Case-Studies/README.md`
  - `specs/CLI/task.md`
  - `specs/CLI/ai-workflow.md`
  - `specs/CLI/milestone.md`

### `multi-os-testing-vms` (65,630 tokens; 80,586 with primer)

- **Rationale / expert:** VM test-infra reviewer: Multi-OS testing, Lima/macOS images, VM recipes for multi-OS.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `cloud-vm-substrate`, `testing-infrastructure`
- **Notes:** Linux-Build-Host-Required-Work / Accumulated-Followups are tracking indexes (SC29), not specs.
- **Milestone companions (optional, 50K tokens):** `milestones/Multi-OS-Testing.status.md`, `milestones/VM-Recipes-for-Multi-OS-Testing.status.md`
- **Files (13):**
  - `specs/Multi-OS-Testing.md`
  - `specs/Multi-OS-Domain.schema.json`
  - `specs/Lima-VM-Images.md`
  - `specs/VM-Recipes-for-Multi-OS-Testing.md`
  - `specs/Internal/ADR-macOS-Installation-Images.md`
  - `specs/Internal/IMPLEMENTATION-READINESS-CHECKLIST.md`
  - `specs/Internal/Multi-OS-VM-Infrastructure-Architecture.md`
  - `specs/Internal/Threading-Model.md`
  - `specs/Internal/macOS-Multi-Version-Support.md`
  - `specs/Test-Filesystem.md`
  - `specs/Linux-Build-Host-Required-Work.md`
  - `specs/Accumulated-Followups.md`
  - `specs/Windows-E2E-Test-Remaining-Work.md`

### `platform-admin-operations` (145,014 tokens; 164,235 with primer)

- **Rationale / expert:** SRE/support-ops/enterprise-admin expert: customer admin console, back-office operator console, support runbook, on-prem migration, deployment.
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `platform-identity-access`, `platform-billing-commercial`, `platform-tenancy-isolation`
- **Notes:** Breakage-Ingestion-API is operator-triage + ingest service; is borderline and could stand alone (47K).
- **Milestone companions (optional, 28K tokens):** `milestones/2026-10-23-Breakage-Ingestion-API.milestones.org`
- **Files (12):**
  - `platform/specs/Enterprise-Admin-Console.md`
  - `platform/specs/Enterprise-Admin-Console.milestones.org`
  - `platform/specs/Operator-Console-PRD.md`
  - `platform/specs/Operator-Console-PRD.milestones.org`
  - `platform/specs/Platform-Support-Runbook.md`
  - `platform/specs/Platform-Support-Runbook.milestones.org`
  - `platform/specs/Platform-Deployment-Topology.md`
  - `platform/specs/Platform-Deployment-Topology.milestones.org`
  - `platform/specs/Platform-On-Prem-Migration.md`
  - `platform/specs/Platform-On-Prem-Migration.milestones.org`
  - `platform/specs/AgentHarborOS.milestones.org`
  - `specs/Breakage-Ingestion-API.md`

### `platform-billing-commercial` (136,246 tokens; 155,467 with primer)

- **Rationale / expert:** Billing/SaaS monetization architect: plans, entitlements, metering, invoices, analytics, public platform API, spend controls.
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `platform-identity-access`, `platform-admin-operations`, `llm-request-capture-active-proxy`, `usage-limits-and-telemetry`
- **Notes:** Platform-Commercial.milestones.org (68K) is a milestone/plan doc inside the review set: keep for the "completed milestones whose tests are not done" lens, but it is bulk. specs/Platform-Commercial.md is a 107-byte redirect stub (excluded).
- **Milestone companions (optional, 0K tokens):** `milestones/Platform-Commercial.milestones.org`
- **Files (7):**
  - `platform/specs/Platform-Commercial.md`
  - `platform/specs/Platform-Commercial.milestones.org`
  - `platform/specs/Platform-Analytics.md`
  - `platform/specs/Platform-Analytics.milestones.org`
  - `platform/specs/Platform-API.md`
  - `platform/specs/Platform-Webhooks-and-Automation.md`
  - `platform/specs/Platform-Webhooks-and-Automation.milestones.org`

### `platform-go-to-market` (65,368 tokens; 78,520 with primer)

- **Rationale / expert:** Marketing/positioning reviewer: competitive landscape, personas, one-pagers, commercialization options, brand. Not a design spec; run only if positioning review wanted.
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`
- **Seams with:** `platform-partner-program`, `platform-billing-commercial`
- **Notes:** Business docs; Marketing/Blind-Test-\* are test material for the copy. Competitors.md 28K.
- **Milestone companions (optional, 0K tokens):** none
- **Files (12):**
  - `platform/specs/Marketing/Blind-Test-Round1.md`
  - `platform/specs/Marketing/Blind-Test-Round1C-Closed-Variant.md`
  - `platform/specs/Marketing/Commercialization-Options.md`
  - `platform/specs/Marketing/Competitors.md`
  - `platform/specs/Marketing/Personas.md`
  - `platform/specs/Marketing/Product-One-Pagers.Closed.md`
  - `platform/specs/Marketing/Product-One-Pagers.md`
  - `platform/specs/Marketing/Rollout-Roadmap.md`
  - `platform/specs/Marketing/Website-IA.md`
  - `platform/specs/Research/Business-Model-Precedents.md`
  - `platform/specs/Research/Competitive-Landscape.md`
  - `specs/Brand-Style-Guide.md`

### `platform-identity-access` (126,089 tokens; 145,310 with primer)

- **Rationale / expert:** Identity/authz architect: enterprise identity (SSO/OIDC/SCIM), control plane, hosted front door, org/team model, cross-device login, threat model.
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `platform-tenancy-isolation`, `platform-billing-commercial`, `credential-vault-core`, `platform-admin-operations`
- **Milestone companions (optional, 13K tokens):** `milestones/Platform-Login-and-Credential-Sync.milestones.org`
- **Files (10):**
  - `platform/specs/Enterprise-Control-Plane.md`
  - `platform/specs/Enterprise-Control-Plane.milestones.org`
  - `platform/specs/Platform-Hosted-Front-Door-and-Identity.md`
  - `platform/specs/Hosted-Front-Door-Worker-Contract.md`
  - `platform/specs/Platform-Threat-Model.md`
  - `platform/specs/Platform-Security-Audit.md`
  - `specs/Organizations-and-Teams.md`
  - `specs/Organizational-Context.md`
  - `specs/Platform-Login-and-Credential-Sync.md`
  - `specs/Vault-Group-Key-Scaling-Decision.md`

### `platform-partner-program` (20,893 tokens; 34,045 with primer)

- **Rationale / expert:** Partner/channel-program design reviewer: program design + domain-owner handoff (business-heavy; low priority for a technical campaign).
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`
- **Seams with:** `platform-billing-commercial`, `platform-go-to-market`
- **Notes:** Program is explicitly "design, not a legal agreement". Backlog Platform-Partner-Program.todo.md (105K) intentionally left out (artifact backlog). Below 30K tokens (20K): consider merging with a seam neighbour.
- **Milestone companions (optional, 0K tokens):** none
- **Files (2):**
  - `platform/specs/Platform-Partner-Program.md`
  - `platform/specs/Platform-Partner-Program.handoff.md`

### `platform-tenancy-isolation` (79,125 tokens; 98,346 with primer)

- **Rationale / expert:** Multi-tenant SaaS/DB architect: tenant isolation as security+audit boundary, per-org DBs, schema, deployment topology, DB promotion.
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`
- **Seams with:** `platform-identity-access`, `durability-ha`, `platform-admin-operations`
- **Notes:** Multi-Tenant-Access-Point.plan.org (milestones/) is the plan the Justfile bundles repeatedly; it is a plan, include as companion.
- **Milestone companions (optional, 22K tokens):** `milestones/Hosted-Tenant-Isolation.milestones.org`
- **Files (8):**
  - `specs/Hosted-Tenant-Isolation.md`
  - `platform/specs/Confidential-Per-Org-Databases.decisions.md`
  - `platform/specs/Confidential-Per-Org-Databases.milestones.org`
  - `specs/Proposed-Database-Schema.md`
  - `specs/Database-Promotion-Gates.md`
  - `platform/specs/Platform-Threat-Model.md`
  - `platform/specs/Synthetic-Session-Data.md`
  - `platform/specs/Synthetic-Session-Data.milestones.org`

### `platform-third-party-web-integration` (88,714 tokens; 110,715 with primer)

- **Rationale / expert:** Partner-integration/OAuth-consent security architect: BYOS embedding of AH in third-party sites; credential never reaches site.
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`, `platform/specs/Platform-Architecture-Map.md`, `specs/Credential-Threat-Model.md`
- **Seams with:** `credential-vault-core`, `platform-identity-access`, `remote-llm-proxy`
- **Notes:** Six part\*.milestones.org files (~900K tokens total) are plan history, NOT in cluster; submit only the master milestones index (8K).
- **Milestone companions (optional, 0K tokens):** none
- **Files (3):**
  - `platform/specs/Third-Party-Web-Integration.md`
  - `platform/specs/Third-Party-Web-Integration.decisions.md`
  - `platform/specs/Third-Party-Web-Integration.milestones.org`

### `remote-llm-proxy` (125,548 tokens; 140,504 with primer)

- **Rationale / expert:** Network/TLS/proxy security architect: remote LLM proxy, held logins custody, device trust/CA, placeholder logins, per-agent coverage.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `llm-request-capture-active-proxy`, `credential-vault-core`, `account-selection-policy`, `platform-third-party-web-integration`
- **Milestone companions (optional, 35K tokens):** `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`, `milestones/2026-09-24-Remote-Mode.milestones.org`
- **Files (13):**
  - `specs/Remote-LLM-Proxy.md`
  - `specs/Remote-LLM-Proxy-Account-Selection.md`
  - `specs/Remote-LLM-Proxy-Coverage.md`
  - `specs/Remote-LLM-Proxy-Cursor.md`
  - `specs/Remote-LLM-Proxy-Google-Logins.md`
  - `specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`
  - `specs/Remote-LLM-Proxy-Held-Login-Custody.md`
  - `specs/Remote-LLM-Proxy-Held-Logins.md`
  - `specs/Remote-LLM-Proxy-Launch.md`
  - `specs/Remote-LLM-Proxy-Placeholder-Logins.md`
  - `specs/Remote-LLM-Proxy-Trust.md`
  - `specs/Remote-Mode.md`
  - `specs/Local-Mode.md`

### `repo-packaging-and-build` (101,972 tokens; 116,928 with primer)

- **Rationale / expert:** Build/release reviewer: repository layout, packaging, versioning, nix/cargo guidelines, ah-lib.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** (none)
- **Milestone companions (optional, 44K tokens):** `milestones/Packaging.plan.org`, `milestones/Nix-Devcontainer/Devcontainer-Design.status.md`
- **Files (17):**
  - `specs/Repository-Layout.md`
  - `specs/Packaging.md`
  - `specs/Versioning-Strategy.md`
  - `specs/Cargo-Workspace-Guidelines.md`
  - `specs/Subcrates-Pattern.md`
  - `specs/Modular-Nix-Configuration-Guidelines.md`
  - `specs/Nix-Devcontainer/Devcontainer-Cache-Guidelines.md`
  - `specs/Nix-Devcontainer/Devcontainer-Design.md`
  - `specs/Nix-Devcontainer/Devcontainer-Test-Suite.md`
  - `specs/Nix-Devcontainer/Devcontainer-User-Setup.md`
  - `specs/ah-lib/ah-lib-file-inventory.md`
  - `specs/ah-lib/ah-lib-overview.md`
  - `specs/AGENTS.md`
  - `specs/Schemas/AGENTS.md`
  - `specs/Logging-Guidelines.md`
  - `specs/Using-Agent-Harbor-for-CI-Purposes.md`
  - `specs/ArenaMode.md`

### `rest-service-api` (136,809 tokens; 151,765 with primer)

- **Rationale / expert:** API-contract reviewer: REST service, server CLI, direct sandbox launch.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `session-core`, `configuration-system`, `cli-command-reference`, `platform-billing-commercial`
- **Milestone companions (optional, 0K tokens):** none
- **Files (4):**
  - `specs/REST-Service/API.md`
  - `specs/REST-Service/Direct-Sandbox-Launch.md`
  - `specs/REST-Service/Tech-Stack.md`
  - `specs/CLI/server.md`

### `review-methodology-and-primers` (21,123 tokens; 34,275 with primer)

- **Rationale / expert:** Meta: campaign method docs and primers (not a review target).
- **Repo:** agent-harbor/platform
- **Primer:** `specs/Glossary.md`
- **Seams with:** (none)
- **Notes:** Process doc + primer; not a review target. Needs updating: references to specs/Public paths and a stale Justfile. Below 30K tokens (21K): consider merging with a seam neighbour.
- **Milestone companions (optional, 0K tokens):** none
- **Files (4):**
  - `platform/specs/Review-Methodology.md`
  - `platform/specs/Platform-Architecture-Map.md`
  - `specs/Glossary.md`
  - `specs/Superseded-Models.md`

### `sandboxing-core` (87,651 tokens; 102,607 with primer)

- **Rationale / expert:** OS-sandbox security reviewer (Linux/macOS): sandbox spec, profiles, egress broker, privileged daemon, sudo broker, agent safety prompts.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `sandboxing-windows`, `agentharborfs`, `llm-request-capture-active-proxy`
- **Milestone companions (optional, 85K tokens):** `milestones/Sandboxing/Egress-Broker.milestones.org`, `milestones/Sandboxing/Local-Sandboxing-on-Linux.status.md`, `milestones/Local-Sandboxing-on-macOS.status.md`, `milestones/Sandboxing/Sudo-Broker.milestones.org`, `milestones/2026-09-29-Sandbox-Profiles.milestones.org`, `milestones/Sandbox-Profiles.milestones.org`, `milestones/Static-Binary-Command-Interception.milestones.org`
- **Files (13):**
  - `specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md`
  - `specs/Sandboxing/Egress-Broker.md`
  - `specs/Sandboxing/Local-Sandboxing-on-Linux.md`
  - `specs/Sandboxing/Local-Sandboxing-on-macOS.md`
  - `specs/Sandboxing/Privileged-Daemon.md`
  - `specs/Sandboxing/Sandbox-Profile-Catalog.md`
  - `specs/Sandboxing/Sandbox-Spec.md`
  - `specs/Sandboxing/Sudo-Broker.md`
  - `specs/Sandbox-Profiles.md`
  - `specs/CLI/sandbox.md`
  - `specs/Static-Binary-Command-Interception.md`
  - `specs/Static-Binary-Command-Interception.macOS.md`
  - `specs/Privileged-Session-Prerequisites.md`

### `sandboxing-windows` (80,201 tokens; 95,157 with primer)

- **Rationale / expert:** Windows security/internals reviewer: Windows local sandboxing (72K spec alone).
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `sandboxing-core`, `agentharborfs`
- **Milestone companions (optional, 4K tokens):** `milestones/Sandboxing/Local-Sandboxing-on-Windows.status.md`
- **Files (3):**
  - `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
  - `specs/Sandboxing/Sandbox-Spec.md`
  - `specs/Sandboxing/Privileged-Daemon.md`

### `sensitive-data-protection` (95,303 tokens; 110,259 with primer)

- **Rationale / expert:** Data-protection/DLP reviewer: sensitive data sources, store-key custody, outbound secret shielding, restricted sessions, safety prompts.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `credential-vault-core`, `remote-llm-proxy`, `sandboxing-core`
- **Milestone companions (optional, 175K tokens):** `milestones/2026-10-16-Sensitive-Data-Sources.milestones.org`, `milestones/Outbound-Secret-Shielding.milestones.org`, `milestones/Restricted-Sessions-and-Credential-Isolation.milestones.org`, `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`
- **Files (7):**
  - `specs/Sensitive-Data-Sources.md`
  - `specs/Sensitive-Store-Key-Custody.md`
  - `specs/Outbound-Secret-Shielding.md`
  - `specs/Restricted-Sessions-and-Credential-Isolation.md`
  - `specs/Agent-Safety-Prompts.md`
  - `specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md`
  - `specs/Credential-Threat-Model.md`

### `session-core` (109,452 tokens; 124,408 with primer)

- **Rationale / expert:** Session-model reviewer: lifecycle, events, sharing, starting points, multi-participant, sub-session, recorder, schemas.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `chat-history-encrypted-store`, `session-import-search-archive`, `long-horizon-and-task-orchestration`, `fleet-executors`, `workspaces-and-execution-profiles`, `agentharborfs`
- **Milestone companions (optional, 157K tokens):** `milestones/Session-Lifecycle.milestones.org`, `milestones/Session-Sharing.milestones.org`, `milestones/Session-Starting-Points.plan.org`, `milestones/RunningAgent.milestones.org`, `milestones/Automation-Session-Lifecycle.milestones.org`
- **Files (13):**
  - `specs/Session-Lifecycle.md`
  - `specs/Session-Events.md`
  - `specs/Session-Sharing.md`
  - `specs/Session-Starting-Points.md`
  - `specs/Multi-Participant-Sessions.md`
  - `specs/Sub-Session-Reporting.md`
  - `specs/RunningAgent.md`
  - `specs/Automation-Session-Lifecycle.md`
  - `specs/ah-agent-record.md`
  - `specs/Schemas/session-events.ingest.schema.json`
  - `specs/Schemas/session-events.schema.json`
  - `specs/CLI/session.md`
  - `specs/Agent-Time-Travel.md`

### `session-import-search-archive` (71,817 tokens; 86,773 with primer)

- **Rationale / expert:** Search/import reviewer: federated search, native-session ingestion/migration, fleet archive, semantic index, screen activity archive.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `chat-history-encrypted-store`, `session-core`, `fleet-executors`
- **Milestone companions (optional, 115K tokens):** `milestones/2026-09-25-Federated-Session-Search.milestones.org`, `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`, `milestones/Native-Session-Migration.milestones.org`
- **Files (6):**
  - `specs/Federated-Session-Search.md`
  - `specs/Fleet-Session-Archive.md`
  - `specs/Native-Session-Migration.md`
  - `specs/Semantic-Index.md`
  - `specs/Screen-Activity-Archive.md`
  - `specs/CLI/search.md`

### `spec-process-and-issue-tooling` (71,917 tokens; 86,873 with primer)

- **Rationale / expert:** Process reviewer: spec writing/refinement loop, milestone and issue file formats, spec index agent, issue tracking, design-first.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `code-review-agents-and-bench`, `long-horizon-and-task-orchestration`
- **Notes:** Spec-Writing.md is the doc defining the refinement loop itself.
- **Milestone companions (optional, 73K tokens):** `milestones/Spec-Writing.milestones.org`, `milestones/2026-10-07-agentic-issue-tracking.milestones.org`, `milestones/2026-10-01-design-first-product-development.milestones.org`
- **Files (6):**
  - `specs/Spec-Writing.md`
  - `specs/Milestones-Files.md`
  - `specs/Spec-Index-Agent.md`
  - `specs/Agentic-Issue-Tracking.md`
  - `specs/Design-First-Product-Development.md`
  - `specs/Implementation-Agent.md`

### `testing-infrastructure` (83,415 tokens; 98,371 with primer)

- **Rationale / expert:** Test-architecture reviewer: test architecture, resource profiles, E2E designs, scenario format, mock server.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `multi-os-testing-vms`, `tui-and-multiplexers`
- **Notes:** E2E-Test-Migration-Report / E2E-Test-Remaining-Work / WebUI-Test-Performance-Report are dated status reports.
- **Milestone companions (optional, 4K tokens):** `milestones/Scenario-Format.status.md`
- **Files (14):**
  - `specs/Testing-Architecture.md`
  - `specs/AH-Test-Resource-Profile.md`
  - `specs/E2E-Long-Horizon-Testing-Design.md`
  - `specs/E2E-Orchestration-SDK-Testing-Design.md`
  - `specs/E2E-Test-Migration-Report.md`
  - `specs/E2E-Test-Remaining-Work.md`
  - `specs/Scenario-Format.md`
  - `specs/Terminal-Config.md`
  - `specs/Testing-External-TUI-Programs.md`
  - `specs/Testing-TUI-with-Ratatui-TestBackend.md`
  - `specs/TUI-Testing-Architecture.md`
  - `specs/WebUI-Testing-Architecture.md`
  - `specs/WebUI-Test-Scenarios.md`
  - `specs/Mock-Server-Design.md`

### `third-party-agents-integrations` (145,753 tokens; 160,709 with primer)

- **Rationale / expert:** Agent-integration reviewer: per-agent behaviour, hooks, ACP, harnesses, launchers.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `llm-request-capture-active-proxy`, `credential-sync-and-minting`
- **Notes:** \*-Recording-Notes.md are scratch notes.
- **Milestone companions (optional, 19K tokens):** `milestones/Cloud-Providers/Claude-Code-Web.status.md`, `milestones/Cloud-Providers/Codex.status.md`, `milestones/Cloud-Providers/Cursor.status.md`, `milestones/Antigravity-Launcher.milestones.org`, `milestones/Cursor-Launcher.milestones.org`
- **Files (46):**
  - `specs/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md`
  - `specs/3rd-Party-Agents/Amp-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Amp.md`
  - `specs/3rd-Party-Agents/AntiGravity.md`
  - `specs/3rd-Party-Agents/Claude-Code-Hooks.md`
  - `specs/3rd-Party-Agents/Claude-Code-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Claude-Code-Web.md`
  - `specs/3rd-Party-Agents/Claude-Code.md`
  - `specs/3rd-Party-Agents/Cloud-Coding-Agents-Summary.md`
  - `specs/3rd-Party-Agents/Codex-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Codex.md`
  - `specs/3rd-Party-Agents/Crush.md`
  - `specs/3rd-Party-Agents/Cursor-CLI.md`
  - `specs/3rd-Party-Agents/Cursor-Cloud.md`
  - `specs/3rd-Party-Agents/Cursor-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Cursor.md`
  - `specs/3rd-Party-Agents/Gemini-CLI.md`
  - `specs/3rd-Party-Agents/Gemini-Recording-Notes.md`
  - `specs/3rd-Party-Agents/GitHub-Copilot-CLI.md`
  - `specs/3rd-Party-Agents/GitHub-Copilot-Coding-Agent.md`
  - `specs/3rd-Party-Agents/GitHub-Copilot-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Goose-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Goose.md`
  - `specs/3rd-Party-Agents/Grok-Recording-Notes.md`
  - `specs/3rd-Party-Agents/Groq-Code-CLI.md`
  - `specs/3rd-Party-Agents/Jules-Cloud.md`
  - `specs/3rd-Party-Agents/OpenAI-Codex-CLI.md`
  - `specs/3rd-Party-Agents/OpenAI-Codex-Web.md`
  - `specs/3rd-Party-Agents/OpenCode-Recording-Notes.md`
  - `specs/3rd-Party-Agents/OpenCode.md`
  - `specs/3rd-Party-Agents/OpenHands.md`
  - `specs/3rd-Party-Agents/Qwen-Recording-Notes.md`
  - `specs/3rd-Party-Agents/README.md`
  - `specs/3rd-Party-Agents/Sourcegraph-Cody-CLI.md`
  - `specs/3rd-Party-Agents/VS-Code-Extension-Automation.md`
  - `specs/3rd-Party-Agents/VS-Code-Extensions-Note.md`
  - `specs/ACP.extensions.md`
  - `specs/ACP.md`
  - `specs/ACP.wishlist.md`
  - `specs/Agent-Harnesses/Agent-Harbor-Harnesses.md`
  - `specs/Agent-Harnesses/Coding-Agent-Harness.md`
  - `specs/Agent-Harnesses/Delegating-Agent-Harness.md`
  - `specs/Agent-Harnesses/Workspace-Manager-Harness.md`
  - `specs/Antigravity-Launcher.md`
  - `specs/Cursor-Launcher.md`
  - `specs/CLI/direct-launchers.md`

### `tui-and-multiplexers` (114,729 tokens; 129,685 with primer)

- **Rationale / expert:** TUI/terminal reviewer: TUI PRD, dashboards, keyboard, threading, multiplexer research.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `webui-gui-desktop`, `testing-infrastructure`
- **Milestone companions (optional, 30K tokens):** `milestones/TUI-Dashboard-MVP.status.md`, `milestones/TUI.status.md`
- **Files (23):**
  - `specs/TUI-Color-Theme.md`
  - `specs/TUI-Dashboard-MVP.md`
  - `specs/TUI-Dashboard-Test-Scenarios.md`
  - `specs/TUI-Keyboard-Shortcuts.md`
  - `specs/TUI-PRD.md`
  - `specs/TUI-Threading.md`
  - `specs/Task-Entry-TUI-PRD.md`
  - `specs/Agent-Activity-TUI-PRD.md`
  - `specs/Terminal-Multiplexers/Emacs.md`
  - `specs/Terminal-Multiplexers/GNU-Screen.md`
  - `specs/Terminal-Multiplexers/Ghostty.md`
  - `specs/Terminal-Multiplexers/Kitty.md`
  - `specs/Terminal-Multiplexers/Multiplexer-Description-Template.md`
  - `specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md`
  - `specs/Terminal-Multiplexers/TUI-Rendering-Optimization-Research.md`
  - `specs/Terminal-Multiplexers/Tilix.md`
  - `specs/Terminal-Multiplexers/Vim.md`
  - `specs/Terminal-Multiplexers/WezTerm.md`
  - `specs/Terminal-Multiplexers/Windows-Terminal.md`
  - `specs/Terminal-Multiplexers/Zellij.md`
  - `specs/Terminal-Multiplexers/iTerm2.md`
  - `specs/Terminal-Multiplexers/tmux.md`
  - `specs/CLI/tui.md`

### `usage-limits-and-telemetry` (118,410 tokens; 133,366 with primer)

- **Rationale / expert:** Metering/observability reviewer: account limits dashboard, OTel export, public badges, session analytics.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `platform-billing-commercial`, `account-selection-policy`
- **Milestone companions (optional, 210K tokens):** `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`, `milestones/2026-10-22-OpenTelemetry-Observability-Export.milestones.org`, `milestones/2026-10-22-Public-Telemetry-Badges.milestones.org`, `milestones/Session-Analytics.milestones.org`, `milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org`
- **Files (5):**
  - `specs/Account-Limits-Dashboard.md`
  - `specs/OpenTelemetry-Observability-Export.md`
  - `specs/Public-Telemetry-Badges.md`
  - `specs/Session-Analytics.md`
  - `specs/Spend-Circuit-Breakers.md`

### `voice` (16,493 tokens; 31,449 with primer)

- **Rationale / expert:** Voice UX reviewer.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `communication-channels`, `webui-gui-desktop`
- **Notes:** Small (<30K): merge into webui-gui-desktop or communication-channels if desired. Below 30K tokens (16K): consider merging with a seam neighbour.
- **Milestone companions (optional, 0K tokens):** none
- **Files (3):**
  - `specs/Voice-Channel.md`
  - `specs/Voice-Backend-System.md`
  - `specs/CLI/voice.md`

### `webui-gui-desktop` (91,361 tokens; 106,317 with primer)

- **Rationale / expert:** Frontend/product reviewer: WebUI PRD, GUI, Slint launcher, docs site, design system, marketplace UI.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `tui-and-multiplexers`, `extensions-plugins`
- **Milestone companions (optional, 32K tokens):** `milestones/Agent-Harbor-GUI.plan.org`, `milestones/Agent-Harbor-GUI.status.md`, `milestones/WebUI.status.md`, `milestones/Handling-AH-URL-Scheme.status.md`
- **Files (21):**
  - `specs/WebUI-PRD.md`
  - `specs/WebUI-Test-Performance-Report.md`
  - `specs/Agent-Harbor-GUI.md`
  - `specs/Slint-Tier1-Launcher-PRD.md`
  - `specs/Docs-Site-PRD.md`
  - `specs/Design-System/Design-System.md`
  - `specs/Design-System/Docs-Site-Design-Brief.md`
  - `specs/Design-System/Platform-Design-Brief.md`
  - `specs/Design-System/Slint-Tier1-Launcher-Design-Brief.md`
  - `specs/Design-System/TUI-Design-Brief.md`
  - `specs/Design-System/Theme-Dark-NeonCyan.md`
  - `specs/Design-System/Theme-Light-Figma.md`
  - `specs/Design-System/WebUI-Design-Brief.md`
  - `specs/Design-System/Website-Design-Brief.md`
  - `specs/Feature-Catalog.md`
  - `specs/Feature-Catalog-WebUI.md`
  - `specs/Click-To-Open-File.md`
  - `specs/CLI/webui.md`
  - `specs/CLI/desktop.md`
  - `specs/CLI/onboard.md`
  - `specs/Handling-AH-URL-Scheme.md`

### `workflow-graphs-and-triggers` (58,584 tokens; 73,540 with primer)

- **Rationale / expert:** Workflow-DSL/event-trigger reviewer: graph workflows (--loop=custom), workflow commands, scheduled tasks, triggers, server-initiated workflows, capability model, prompt injection.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `long-horizon-and-task-orchestration`, `communication-channels`
- **Milestone companions (optional, 26K tokens):** `milestones/Scheduled-Tasks.milestones.org`, `milestones/Agent-Capability-Model.milestones.org`
- **Files (7):**
  - `specs/Graph-Workflows.md`
  - `specs/Workflows.md`
  - `specs/Scheduled-Tasks.md`
  - `specs/Trigger-Bindings.md`
  - `specs/Server-Initiated-Workflows.md`
  - `specs/Agent-Capability-Model.md`
  - `specs/Prompt-Engineering.md`

### `workspaces-and-execution-profiles` (82,252 tokens; 97,208 with primer)

- **Rationale / expert:** Workspace/repo-model reviewer: workspaces, repo materialization, execution profiles, task resources, branch workflow, workspace templates.
- **Repo:** agent-harbor
- **Primer:** `specs/Glossary.md`, `specs/Superseded-Models.md`
- **Seams with:** `session-core`, `agentharborfs`, `fleet-executors`
- **Milestone companions (optional, 88K tokens):** `milestones/Task-Resource-Management.milestones.org`, `milestones/2026-10-06-Enabled-Practices.milestones.org`
- **Files (12):**
  - `specs/Workspaces.md`
  - `specs/Workspace-Repositories.md`
  - `specs/Schemas/project-materializer.v1.schema.json`
  - `specs/Execution-Profiles.md`
  - `specs/Task-Resource-Management.md`
  - `specs/Composable-Branch-Agent-Workflow.md`
  - `specs/CLI-Repository-Selection.md`
  - `specs/Workspace-Templates.md`
  - `specs/Enabled-Practices.md`
  - `specs/CLI/workspace.md`
  - `specs/CLI/repo.md`
  - `specs/CLI/execution-profile.md`

## Unclustered files

| File                                                                       | Reason                                                                 |
| -------------------------------------------------------------------------- | ---------------------------------------------------------------------- |
| `platform/specs/Platform-Partner-Program.todo.md`                          | Artifact backlog/TODO (105K), not a spec.                              |
| `platform/specs/Third-Party-Web-Integration.part1-M0-M10.milestones.org`   | Plan history (milestone part file); master index is clustered instead. |
| `platform/specs/Third-Party-Web-Integration.part2-M11-M15.milestones.org`  | Plan history (milestone part file).                                    |
| `platform/specs/Third-Party-Web-Integration.part3-M16-M20a.milestones.org` | Plan history (milestone part file).                                    |
| `platform/specs/Third-Party-Web-Integration.part4-M21-M24.milestones.org`  | Plan history (milestone part file).                                    |
| `platform/specs/Third-Party-Web-Integration.part5-M25-M26.milestones.org`  | Plan history (milestone part file).                                    |
| `platform/specs/Third-Party-Web-Integration.part6-M27-M28.milestones.org`  | Plan history (milestone part file).                                    |
| `specs/AgentHarborFS/CodeReview/AgentHarborFS-review-0.md`                 | Code-review artifact, not a spec.                                      |
| `specs/Platform-Commercial.md`                                             | 107-byte redirect stub to platform/specs.                              |

Also unclustered by design: `milestones/**` (plans/status; only attached as companions), `specs/tests/*.sh`, golden JSON under `specs/Schemas/project-materializer.v1.golden/`, `specs/evidence/**/*.json` and pjdfstest baseline (data, not spec). `specs/Public` is a self-symlink and was ignored.

Files that appear in more than one cluster (by design, shared seams): `platform/specs/Platform-Threat-Model.md` (platform-identity-access, platform-tenancy-isolation), `specs/Platform-Login-and-Credential-Sync.md` (platform-identity-access, credential-sync-and-minting), `specs/Vault-Group-Key-Scaling-Decision.md` (platform-identity-access, credential-vault-core), `specs/Credentials-Management.md` (credential-vault-core, account-selection-policy), `specs/Credential-Threat-Model.md` (credential-vault-core, sensitive-data-protection), `specs/Remote-LLM-Proxy-Account-Selection.md` (account-selection-policy, remote-llm-proxy), `specs/Sandboxing/Privileged-Daemon.md` (sandboxing-core, sandboxing-windows), `specs/Sandboxing/Sandbox-Spec.md` (sandboxing-core, sandboxing-windows), `specs/CLI/tui.md` (tui-and-multiplexers, cli-command-reference), `specs/CLI/webui.md` (webui-gui-desktop, cli-command-reference), `specs/CLI/desktop.md` (webui-gui-desktop, cli-command-reference), `specs/CLI/onboard.md` (webui-gui-desktop, cli-command-reference), `specs/Handling-AH-URL-Scheme.md` (webui-gui-desktop, cli-command-reference), `specs/CLI/extensions.md` (extensions-plugins, cli-command-reference)

## Stale / superseded files

- `specs/Lima-VM-Images.md` - banner: DEPRECATED, superseded by `VM-Orchestration/VM-Orchestration-Overview.md`.
- `specs/Dev-VM-Sessions.md` - status "Historical": M4-M6 SSH-tunnel + cred-mount transport deleted in LR4 (2026-06-11).
- `specs/Internal/Multi-OS-VM-Infrastructure-Architecture.md` - partially superseded (macOS-on-macOS host now Tart); `Internal/IMPLEMENTATION-READINESS-CHECKLIST.md` is its status checklist.
- `specs/Platform-Commercial.md` - 107-byte redirect stub to `platform/specs/Platform-Commercial.md` (the platform bundle in Justfile includes the real one).
- `~/ah/dev/platform/specs/**` - whole stale checkout (see observations).
- `Superseded-Models.md` lists retired models still present in `milestones/Multi-Tenant-Access-Point.plan.org` (JWT tenant, single-tenant executors), early HA drafts, platform M6/M13 milestone wording (whsec_test bypass, instant org deletion, admin/operator/viewer roles). Reviewers should be told these are retired.
- Stale `last_updated` front matter (likely not reflecting later edits): `Spec-Writing.md` (2025-12-16, yet contains the 2026 refinement section), `Command-Execution-Tracing.md` (2025-11-19), `Code-Review-Agents/*` (2025-01..2025-12), `Agent-Memory.md` / `Semantic-Index.md` (2026-03-17), `TUI-Dashboard-*` (2026-02-19). Check these before submitting.
- `specs/Proposed-Database-Schema.md` - "proposed" schema replacing a 9-migration schema; verify against `Database-Promotion-Gates.md` / `Hosted-Tenant-Isolation.md` before review (likely partly overtaken).
- `specs/Cloud-Setup-Mixins.md` - historical "EXTRAS framework" name retained; unrelated to the Extensions marketplace.

## Status / plan / report docs (not design specs)

- `specs/Accumulated-Followups.md`, `specs/Linux-Build-Host-Required-Work.md` - SC29 tracking indexes.
- `specs/SC16-Stabilization-Report.md`, `E2E-Test-Migration-Report.md`, `E2E-Test-Remaining-Work.md`, `Windows-E2E-Test-Remaining-Work.md`, `WebUI-Test-Performance-Report.md` - dated reports.
- `specs/IP-M13-Live-Validation.md`, `Dev-VM-Sessions.smoke-procedure.md`, `Internal/IMPLEMENTATION-READINESS-CHECKLIST.md` - procedures/checklists.
- `specs/Implementation-Order.md` - campaign plan; `Iterative-Planning-Decisions.md` / `-Risks.md` - decision/risk logs.
- `specs/3rd-Party-Agents/*-Recording-Notes.md` (10 files) - scratch notes; `Cloud-Coding-Agents-Summary.md`.
- `specs/AgentHarborFS/CodeReview/AgentHarborFS-review-0.md` - review artifact.
- `specs/Antigravity-Launcher.md`, `Cursor-Launcher.md` - labelled RESEARCH findings from live spikes.
- `platform/specs/Platform-Partner-Program.todo.md` (105K), `.handoff.md`; `Platform-Security-Audit.md` (completed M14 audit report); every `platform/specs/*.milestones.org` and the six `Third-Party-Web-Integration.part*` files; `Third-Party-Web-Integration.decisions.md` / `Confidential-Per-Org-Databases.decisions.md` (decision records, useful context though).
- `platform/specs/Marketing/*`, `Research/*` - business/positioning docs, not technical specs.
- `specs/SC8-In-VM-Recording.md`, `SC15-NixOS-Incus-E2E.md` - design notes tied to numbered milestones.

## Gaps and suggested pre-work

- Split `Credentials-Management.md` (selection policy into its own file) so `account-selection-policy` can be one submission; otherwise ship it as two submissions by section with the section list in the prompt.
- Author an OSS-side `Architecture-Map.md` primer (mirror of `Platform-Architecture-Map.md`) naming the owning spec for each subsystem; the 46 clusters above are a reasonable table of contents. Otherwise reviewers will list neighbours as unknown externals.
- Update the stale `platform/Justfile` bundle patterns (missing milestone paths, token table in Review-Methodology.md) when migrating to named `[bundles.*]` config for `ah spec refine`.
- `long-horizon-and-task-orchestration` (151K) can shed `Task-Orchestration-SDK.md` (24K) or `Agent-Feedback.md` (13K) if the limit is strict; `platform-admin-operations` (145K) can shed `Breakage-Ingestion-API.md` (47K) into its own bundle.
- The integration pass should be cut from the seam lists above; the heaviest seam hubs are `Credentials-Management`, `Executor-Enrollment`, `Durable-Execution-State-and-HA`, `Platform-Threat-Model`, `Session-Lifecycle`.

<!-- cspell:ignore webauthn -->

# Glossary

This glossary defines **canonical terminology** for Agent Harbor. Use these terms in
specs, API docs, and code comments to avoid ambiguity. When code uses legacy names,
refer to the canonical term and include the legacy name in parentheses.

## Execution & Events

**Session Status**

- **Definition**: The persisted lifecycle value on a session row, answering two
  questions at once — has the work ended, and have this session's resources been
  released.
- **Code**: `SessionStatus` (`crates/ah-rest-api-contract/src/types.rs`);
  `sessions.status` in the ledger; `SessionStatus::is_terminal` and
  `ah_notification_routing::lifecycle_of_status` are the two predicates that
  decide "has this ended", and they must agree.
- **Notes**: See
  [Agent Session Supervision](Agent-Session-Supervision.md) § 2.1 for the full
  taxonomy. `stopping` and `pausing` are **not** terminal — both are transitions
  that still produce events.

**Terminal Status**

- **Definition**: A session status meaning no further events of the session's
  current execution will arrive. `completed`, `failed`, `cancelled`,
  `finished` and `reclaimed` also end the session's work. `stopped` and
  `interrupted` end only the execution: the session is `Dormant`, keeps its
  resources and can be resumed under the same id, and a resumed execution
  produces events again
  ([Agent Session Supervision](Agent-Session-Supervision.md) § 2.1).
- **Code**: `SessionStatus::is_terminal`;
  `ah_notification_routing::agent_session_records::TERMINAL_STATUSES` for the
  raw column. Both hold all seven statuses above.
- **Notes**: Distinct from **Terminal Outcome**. A status omitted from the
  terminal set does not produce an error; it strands every monitor and waiter
  that exits on one.

**Terminal Outcome**

- **Definition**: _How_ a unit of work ended — succeeded, failed, cancelled,
  stopped or interrupted. `stopped` and `interrupted` are the dormant ends: the
  session can be resumed with its context (`ah session resume <id>`), its
  parent is told which of the two it was, and a fan-out folds them into its
  run's outcome as it folds `cancelled`
  ([Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 3).
- **Code**: `TerminalOutcome` (`crates/ah-notification-routing/src/agent_session_producers.rs`),
  read from a status by `TerminalOutcome::from_status`; `TerminalOutcome::resumable`
  marks the dormant two, and `TerminalOutcome::folded` counts them as `cancelled`
  in a fan-out's tally (`RunTally::of`).
- **Notes**: A strict **subset** of the terminal statuses. `finished` and
  `reclaimed` are terminal and carry no outcome, so `from_status` answers `None`
  for both; a caller that needs the verdict reads the run's report, and a caller
  that needs to know whether to keep watching asks the terminal predicate.

**Finished (session status)**

- **Definition**: The work ended and this session's resources have **not** been
  released — a sub-session whose agent has exited while its workspace is still
  held.
- **Code**: `SessionStatus::Finished`; written by
  `RunSessions::reviewer_work_ended` (`crates/ah-cli/src/run_sessions.rs`).
- **Notes**: Terminal, so monitors leave on it; **not** released, so in-use
  guards (`ah_local_db`'s `starting_point_in_use` and the tombstone claims
  beside it) must still count it. Not the same thing as the `session.finished`
  **event**, which is one notification about a whole unit of work reaching its
  outcome.

**Reclaimed (session status)**

- **Definition**: This session's resources have been released and no outcome is
  claimed for it.
- **Code**: `SessionStatus::Reclaimed`.
- **Notes**: Reached from `finished` when teardown lets the substrate go without
  a verdict ever having been produced. A session that has a verdict records it
  as `completed` / `failed` / `cancelled` instead, which already imply nothing
  of theirs is held.

**Tool Invocation**

- **Definition**: An LLM-initiated tool call (e.g., `fs/read`, `fs/write`, `web.run`).
- **Code**: `SessionEvent::ToolUse` / `SessionEvent::ToolResult` (core),
  `SessionToolUseEvent` / `SessionToolResultEvent` (REST contract).
- **UI**: Typically **Read**, **Edited**, **Deleted**, **Thought** cards depending on tool.
- **Notes**: “Tool” here is **LLM tool**, not a shell command.

**Shell Execution**

- **Definition**: A shell command launched via ACP `terminal/create` (may include a pipeline).
- **Code**: `SessionEvent::SandboxCommandStarted` / `SandboxCommandCompleted` (core).
- **UI**: **RAN** card.
- **Notes**: This is the canonical term for “sandbox command”, “terminal/create”, or
  “tool command” in UI discussions.

**Pipeline**

- **Definition**: A shell execution containing one or more pipe-separated commands.
- **Code**: `PipelineSegmentStatus` in core; `PipelineStage` in REST contract.
- **UI**: Colored per-segment labels in the **RAN** card title.

**Pipeline Segment**

- **Definition**: One command inside a shell pipeline (e.g., `grep` in `cat | grep | sort`).
- **Code**: `PipelineSegmentStatus` (core), `PipelineStage` (REST).
- **UI**: Individually colored segment label + output size in **RAN** title.

**Process Execution**

- **Definition**: A single OS process captured by the command-trace shim.
- **Code**: `SessionEvent::{CommandStart, CommandChunk, CommandEnd}` (core).
- **UI**: Typically **does not** create its own card; it augments the parent Shell Execution.

**Command Trace Event**

- **Definition**: Fine-grained process telemetry from the command-trace shim.
- **Code**: `CommandStart`, `CommandChunk`, `CommandEnd` (core).
- **UI**: Used for output metrics, stderr detection, and per-process status.

**Output Chunk**

- **Definition**: A byte slice from stdout/stderr emitted during a Process Execution.
- **Code**: `CommandChunk.data` with `is_stderr` flag.
- **UI**: Updates output metrics, stderr gutter, and “last line” preview.

**Log Event**

- **Definition**: A general log line not tied to a tool or shell execution.
- **Code**: `SessionEvent::Log` (core), `SessionLogEvent` (REST).
- **UI**: Not used for primary activity cards; may appear in debug logs.

## UI Concepts

**Activity Card**

- **Definition**: A full card in the timeline (TUI/WebUI) representing an event or group of events.
- **Examples**: **RAN**, **THOUGHT**, **READ**, **EDITED**, **DELETED**, **YOU WROTE**.

**Activity Row**

- **Definition**: A compact, fixed-height line used in the WebUI task list
  (three rows in the active task card).
- **Notes**: This is **not** a full card; it is a summary line only.

**Input Command**

- **Definition**: A named command typed into an Agent Harbor input box (the
  launcher, the WebUI composer, the TUI task entry, or another front-end) that
  returns results or suggestions while the user is still typing, such as
  `/search` (`/s`) and `/search-chats` (`/sc`). Built in or contributed by an
  extension. See [Input-Commands.md](Input-Commands.md).
- **Notes**: Not a workflow token (a `/` token expanded by the workflow system)
  and not a prompt sigil's launch option; how the launcher separates them is an
  open decision in Input-Commands.md.

**Active branch**

- **Definition**: A shared landing target for several milestones files: in a
  workspace, typically one branch name shared by the workspace's repositories.
  A milestones file declares the branch it lands on with the `:landing_branch:`
  property of its `* Document` heading
  ([Milestones-Files.md](Milestones-Files.md)); a file without one lands on its
  repository's agentic mainline (`agents`, or `latest` in a spec repository).
  When a branch is active is
  [Manager-Agent.md → FM-AREQ43](Manager-Agent.md#fm-areq43-who-works-on-each-areq-is-computed-and-the-manager-fills-the-gaps-in-its-journal)'s
  rule.
- **Notes**: Defined by the operator on 2026-11-19, replacing **initiative**:
  "I'm moving towards dropping the vaguely defined term initiative in favor of
  the precisely defined term 'active branch'. An active branch is a shared
  landing target for multiple milestones files. In a workspace, it's typically a
  shared branch name in the VCS system. In my setup, these are typically created
  with repro branch, etc (repro is not mandatory to use in agent harbor)." The
  AREQ ledger and the home tree group by active branch
  ([Manager-Agent.md → FM-AREQ43](Manager-Agent.md#fm-areq43-who-works-on-each-areq-is-computed-and-the-manager-fills-the-gaps-in-its-journal),
  [WebUI-PRD.md → WHOME-AREQ2](WebUI-PRD.md#whome-areq2-the-left-sidebar-is-a-tree-conversations-then-active-branches)).

**Initiative** (retired)

- **Definition**: Retired on 2026-11-19 in favour of **active branch**, above.
  Until then: a body of work with a goal and version-control coordinates
  (defined 2026-11-04). Older specs that still say "initiative" for that
  grouping mean the active branch; the word's ordinary English use is
  unaffected.

**Hero Card**

- **Definition**: The active, currently-running Activity Card that can dock when scrolling.
- **Notes**: Typically the latest Shell Execution or Thought.

**Question (feedback request)**

- **Definition**: What the UI calls an open feedback request
  ([Agent-Feedback.md](Agent-Feedback.md)): the user's view of an agent asking
  for input. The WebUI labels each one "Question" ("Notice" for an
  `information` request) in rows at the top of the session's central column.
- **Notes**: "Feedback request" stays the name in specs, the API and code
  ([WebUI-Task-Details-Page.md → TDP-AREQ22](WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).

**GUI, TUI and LLM views**

- **Definition**: The three center views of a WebUI session page: GUI is the
  activity feed (formerly "Activity"), TUI the agent's terminal (formerly
  "Terminal"), LLM the session's LLM traffic.
- **Notes**: Chosen by the switch at the left of the Instructions Card's bottom
  row ([WebUI-Task-Details-Page.md → TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)).

## Identifiers

**Execution ID**

- **Definition**: A unique ID correlating start/stream/end for a Tool Invocation or Shell Execution.
- **Code**: `tool_execution_id` for tool calls, `execution_id` for shell and process events.
- **Notes**: Do not reuse the same ID across tool and shell domains.

## Mapping Table (Canonical → Code)

| Canonical Term    | Core Event(s)                                       | REST Event(s)                                         | UI Card |
| ----------------- | --------------------------------------------------- | ----------------------------------------------------- | ------- |
| Tool Invocation   | `ToolUse` / `ToolResult`                            | `ToolUse` / `ToolResult`                              | Depends |
| Shell Execution   | `SandboxCommandStarted` / `SandboxCommandCompleted` | (should map to) `ToolUse` / `ToolResult` with metrics | RAN     |
| Process Execution | `CommandStart` / `CommandChunk` / `CommandEnd`      | (not exposed today)                                   | Augment |
| Pipeline Segment  | `PipelineSegmentStatus`                             | `PipelineStage`                                       | RAN     |

## Agent Roles

**Manager Agent**

- **Definition**: The persistent-feeling meta-agent that orchestrates all Agent Harbor activity. Stateless per-session but reconstructs rich context from external state (Semantic Index, Agent Memory, user profile) on every invocation. Evolution of the Start-Up Agent.
- **Code**: Implemented in the TypeScript loop driver layer.
- **Notes**: See [Manager-Agent.md](Manager-Agent.md). Subsumes the Start-Up Agent role when enabled.

**Start-Up Agent**

- **Definition**: The original meta-agent that analyzes an incoming task and selects an execution strategy (ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, SPEC_WRITING), then terminates.
- **Code**: `startup_agent` session role in the loop driver.
- **Notes**: Predecessor to the Manager Agent. See [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md).

**Implementation Agent**

- **Definition**: The primary coding agent (e.g., Claude Code, Codex) that executes milestone work within a session. Receives context-rich prompts from the Manager Agent including cited specs and past decisions.
- **Code**: `implementation` session role.
- **Notes**: See [Implementation-Agent.md](Implementation-Agent.md). It reads the approved spec files and does not maintain their requirements; a gap it finds goes to a spec-maintaining role (the Manager, the distillation agents, the spec reviewers), which owns spec-file maintenance. It keeps updating milestones files as it works (status, progress, findings, outstanding tasks), which are not covered by that split (operator, 2026-11-19; [ah-lib/roles/README.md → Who maintains the spec files](../ah-lib/roles/README.md#who-maintains-the-spec-files)).

**Auditor**

- **Definition**: An agent that runs after an implementation session to detect goal abandonment and select appropriate reviewers for the completed work. Purely analytical: it compares modified files, git status and test logs against the active milestone's deliverables and reports what is provably complete, never altering code or milestone status.
- **Code**: `auditor` session role; prompt at `ah-lib/roles/auditor/lite-prompt.md`; configured under `[prompts.roles.auditor]`.
- **Notes**: **Formerly called "Coordinator"** (renamed 2026-09-30). The name was reassigned to the persistent workspace oracle in [Coordinator-Agent.md](Coordinator-Agent.md), which is a different thing: this role is ephemeral and scoped to one implementation pass. "Auditor" was chosen because it is what this project's own prose already called the activity — "the M24 audit found eleven of their deliverables unimplemented" — and because an audit is exactly the comparison of claims against evidence that the role performs.
- **Not**: `ah review`'s _coordinator branch_ / coordinator worktree, or `ManagedLaunchCoordinator`. Those are unrelated uses of the word and were not renamed.

**Supervisor**

- **Definition**: A stateless orchestrator that evaluates the combined state of implementation work and review feedback. Decides whether to merge changes, request more reviews, or continue to the next milestone.
- **Code**: `supervisor` session role.
- **Notes**: Merges review fixes, verifies workspace integrity, and drives the loop forward.

**Reviewer**

- **Definition**: A specialized review agent launched in an isolated workspace to validate a specific quality dimension. Types include security reviewer, test integrity reviewer, code quality reviewer, and spec compliance reviewer.
- **Code**: `reviewer` session role.
- **Notes**: Reviewers proactively fix confirmed issues (e.g., reproducing bugs in tests) rather than just reporting them.

**Persistent Agent**

- **Definition**: A long-lived agent session whose accumulated context is its product, consulted by questions that are answered in short-lived forks. Either **accumulating** (context is the history of a feed, bounded by compaction) or **materialized** (a synthetic session that read one artifact plus an edit log, rebuilt periodically).
- **Code**: Planned; declared by an Extension's `[[persistent_agents]]` part. No code yet.
- **Notes**: See [Persistent-Agents.md](Persistent-Agents.md). Addressed by its **Session Handle**. Instances: **Fleet Manager**, **Spec Index Agent**, and ad-hoc oracles a fleet manager starts. The **Coordinator** was specified as one and is superseded.

**Fleet Manager**

- **Definition**: The Manager in the role of the operator's single point of contact (`@fleet-manager`): it takes requests for new work through the initiative pipeline (spec, operator approval, milestones plan, assigned campaign manager), consumes the **Workspace Feed** of every workspace it manages, detects duplicated or conflicting work, solves problems that affect many sessions, and keeps the fleet used.
- **Code**: Planned; started by the server under `[fleet_manager]`. No code yet.
- **Notes**: See [Manager-Agent.md → The fleet manager](Manager-Agent.md#the-fleet-manager). Supersedes the **Coordinator**.

**Campaign Manager**

- **Definition**: The Manager of one milestones campaign (`ah implement` with a `smart`, `agentic` or `program` outer loop), aliased after its plan. Its goal is that every milestone it was given reaches a terminal status; it reaches the whole fleet through sub-sessions placed by requirement.
- **Code**: The Manager of `ah implement`; the long-lived, aliased form is planned.
- **Notes**: See [Manager-Agent.md → The campaign manager](Manager-Agent.md#the-campaign-manager). Recorded in its plan's `:manager:` property.

**Workspace Feed**

- **Definition**: The ordered per-workspace log of substrate-recorded facts — session lifecycle, commits on tracked branches, and the issue, plan and spec changes they carry — read by subscribers with durable checkpoints.
- **Code**: `ah_local_db::workspace_feed` (`workspace_feed_events`, `workspace_feed_checkpoints`); `ah_rest_server::workspace_feed::CommitProducer`.
- **Notes**: See [Workspace-Feed.md](Workspace-Feed.md). Its consumer is the **Fleet Manager**.

**Coordinator**

- **Definition**: Superseded (2026-10-21) by the **Fleet Manager**. Was specified as the accumulating persistent agent of a workspace (`@coordinator`) that consumed the wide event feed and intervened by messaging the sessions concerned.
- **Code**: Never built; the `coordinator` practice is withdrawn.
- **Notes**: See [Coordinator-Agent.md](Coordinator-Agent.md). **Not** the **Auditor**, which held this name until 2026-09-30.

**Spec Index Agent**

- **Definition**: The materialized persistent agent (`@spec-index`) that has read a size-bounded index of every spec in the workspace and answers which specs are relevant to a task, through `ah spec ask`.
- **Code**: Planned; shipped as the `spec-index` built-in practice. No code yet.
- **Notes**: See [Spec-Index-Agent.md](Spec-Index-Agent.md). Complements the **Semantic Index**, which is the non-LLM backend of `ah spec ask`.

**Short-Lived Fork**

- **Definition**: A session created from another session's latest state to answer one prompt, whose answer is returned to the asker and which is then discarded without writing anything to the parent.
- **Code**: Planned; `ah session prompt --btw`, or any prompt to a session started with `--prompt-mode fork`. Built on `crates/ah-core/src/session_forker.rs` or the agent's native fork.
- **Notes**: Cheap only when its first request reproduces the parent's prompt-cache prefix; see [Prompt-Caching.md](3rd-Party-Agents/Prompt-Caching.md).

**Session Handle**

- **Definition**: A session's name (a lowercase slug, unique among the live sessions of its scope) together with that scope: written `<qualifier>:<name>` in full (`nixos-ci-bare-002:webui-term-links@agent-upgrades`) and `@<name>` short. It resolves wherever a session ID is accepted and moves atomically to a replacement session. Formerly planned as the **Session Alias**.
- **Code**: `ah session new --name`, `ah session rename`; `crates/ah-domain-types/src/session_handle.rs`.
- **Notes**: See [Session-Handles.md](Session-Handles.md). Distinct from the session ID and from the free-text description.

**Enabled Practice**

- **Definition**: A development convention a user opts into, delivered as an **Extension** that declares `categories = ["practice"]`. It may contribute prompt fragments, owned schedules and persistent agents, and may fill an exclusive slot such as `branching-model`.
- **Code**: An Extension of the registered `practice` category (`REGISTERED_CATEGORIES`, `crates/ah-extensions/src/schema.rs`), enabled with `extensions.<name>.enabled`. The built-in practices are under `ah-lib/extensions/` (the default-enabled `spec-driven-development`, and opt-in ones such as `feature-branches`), loaded by `BuiltinCatalog` (`crates/ah-extensions/src/builtin.rs`). A practice's owned schedules (`[[schedules]]`, `SchedulePart` in `crates/ah-extensions/src/owned_parts.rs`) are reconciled by the REST server (`crates/ah-rest-server/src/practice_resources/`). Planned: schedules that launch a workflow, firing owned schedules as `extension:<name>`, and persistent agents (EP5 and EP11 of `milestones/2026-10-06-Enabled-Practices.milestones.org`).
- **Notes**: See [Enabled-Practices.md](Enabled-Practices.md). Not a skill (a capability an agent may invoke) and not a separate configuration namespace.

## Memory & Knowledge

**Semantic Index**

- **Definition**: The foundational knowledge retrieval layer. Provides hybrid BM25 + vector search over project documents (specs, milestone files, code docs, dependency docs). Returns ranked results with relevance scores and text snippets.
- **Code**: `SemanticIndex` trait with SQLite + sqlite-vec + FTS5 default backend.
- **Notes**: See [Semantic-Index.md](Semantic-Index.md). Indexes existing documents; does not store agent-generated knowledge (that is Agent Memory).

**Agent Memory**

- **Definition**: The persistence layer for experiential knowledge accumulated by agents. Stored as markdown files in the workspace's `.ah/memory/` directory. Agents create and edit these files directly using standard file operations. The Semantic Index indexes memory files alongside specs and documentation for semantic recall.
- **Code**: Plain markdown files; no dedicated trait or database table.
- **Notes**: See [Agent-Memory.md](Agent-Memory.md). Memory categories correspond to files: `preferences.md`, `decisions.md`, `procedures.md`, `project-context.md`, and `episodes/*.md`.

**Memory Category**

- **Definition**: Classification of a memory file. Categories:
  - **Preferences** (`preferences.md`): User preferences and working patterns.
  - **Decisions** (`decisions.md`): Architectural choices and design rationale.
  - **Procedures** (`procedures.md`): How-to knowledge for this workspace.
  - **Project Context** (`project-context.md`): Facts about the project and codebase.
  - **Episodes** (`episodes/*.md`): Narrative records of specific tasks or sessions.
- **Notes**: Top-level files hold long-lived knowledge; episodes are consolidated over time.

**Heartbeat**

- **Definition**: A proactive invocation of the Manager Agent to check on in-progress tasks, surface issues, and suggest actions, not only on user request. The events that call for a decision wake the manager (a question asked, a session finished, feedback received, an error threshold and the others of [Manager-Agent.md → Triggers](Manager-Agent.md#triggers)); a timer is only a fallback.
- **Code**: `ManagerHeartbeatRunner` (`packages/loop-driver/src/manager-heartbeat.ts`), the heartbeat decision the `SMART` strategy runs after each implementation phase (`packages/loop-driver/src/strategies/smart-loop.ts`). Planned (`HeartbeatPolicy`, Manager-Agent.md): the event wakes and the fallback timer.
- **Notes**: Manager-Agent.md sets the fallback timer to wake a manager after 4 hours without another wake (`heartbeat_interval_secs = 14400`, [Manager-Agent.md → Configuration](Manager-Agent.md#configuration)). `ah manager heartbeat` is the on-demand trigger for scripting and debugging. Without `--remote-server` it reports a basic system-health check; with it, it calls a loop-driver `heartbeat` command that `packages/loop-driver/src/cli.ts` does not have yet.

**Dreaming Session**

- **Definition**: A session that examines past sessions to learn from them
  (the operator, 2026-11-24: "By dreaming and training, I refer to the
  practice of examining past sessions to learn from them"). It reads the
  questions the operator answered, their corrections and their repeated
  feedback, finds the decisions the operator keeps making by hand, and writes
  them as candidate policies into an operator interview agenda. It changes no
  policy itself.
- **Code**: Planned. No code yet.
- **Notes**: See [Operator-Remedies.md → Dream](Fleet-Balance/Operator-Remedies.md#3-dream).
  Also called a **training session**. Unlike **Spawn-to-Distill**, which
  evaluates each operator message as it arrives, it looks across many
  sessions; unlike **Memory Consolidation**, its findings reach a policy only
  through the operator.

**Workspace Knowledge Base**

- **Definition**: A set of wiki-like documents the manager maintains in the
  workspace (`knowledge-base-dir`, default `.ah/knowledge/` in the workspace
  root repository): one page per topic, holding confirmed workspace knowledge
  that is neither a product spec nor the manager's own behavior. Pages are
  discovered through annotated links in a behavior file (each link says when
  to read the page, as a skill file's description says when to load it), not
  loaded into the seed.
- **Code**: Planned. No code yet.
- **Notes**: See [Operator-Remedies.md → The workspace knowledge base](Fleet-Balance/Operator-Remedies.md#the-workspace-knowledge-base).
  Distinct from **Agent Memory**, which holds the agents' own unconfirmed
  notes.

**Memory Consolidation**

- **Definition**: The process of extracting durable facts, decisions, and procedures from old episode files and merging them into the top-level memory files. Agents perform this as part of regular task execution when the episodes directory grows large.
- **Notes**: Driven by prompt engineering, not a scheduled job. After consolidation, the original episode files are deleted.

**Workspace Index**

- **Definition**: The file (`workspace-index-path`, default `.ah/workspace-index.md` in the workspace root repository) in the Manager Agent's cached prefix that combines a concise overview of each repository in the workspace with the dense 1-line-per-spec discovery index, kept current in-context via `ah agent notifications` diff hunks (`FM-AREQ22`, `FM-AREQ23`).
- **Code**: Generated by `ah spec bootstrap-index` (`crates/ah-cli/src/spec/bootstrap_index.rs`). Each spawned Manager's seed carries it, with its edits since the baseline as `[WORKSPACE-INDEX-DELTA]` hunks (`crates/ah-manager-agent/src/seed.rs`). Planned: delivering its edits live into `@fleet-manager` / `@campaign-manager:<name>` through `ah agent notifications` (`workspace_index.delta`).
- **Notes**: See [Manager-Agent.md](Manager-Agent.md#the-managers-three-part-context-live-monitor-deltas-and-zero-compaction-rollover) and [Spec-Index-Agent.md](Spec-Index-Agent.md). Forms Group 1 of the Manager's three-part context alongside **Manager Behavior Files** (Group 2) and the **Manager Journal** (Group 3).

**Manager Journal**

- **Definition**: The configurable directory (`manager-journal-dir`, default `.ah/manager-journal` in the workspace root repository, which follows the `-pm` / `spec` always-latest `mainline = "latest"` branch model) containing a scalable year/month hierarchy of short (2–6 line), timestamped, pointer-rich Org-mode entry files (`<manager-journal-dir>/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org` plus `<manager-journal-dir>/standing-state.org`) where spawned Manager sessions record significant decisions, progress transitions, and cross-campaign interventions with concrete artifact coordinates (`:REFS:` in the `:PROPERTIES:` drawer naming `repo`, branch, commit SHA, `specs/<Doc>.md#AREQ`, issue/PR ID). Validated by `ah lint`, appended to every spawned Manager session's seed in a fixed order, and moved out of the seed by age at a zero-compaction rolling restart, which shifts the seed's baseline (`FM-AREQ22`..`FM-AREQ26`; operator decision, 2026-11-13).
- **Code**: Git-tracked `.org` files under `<manager-journal-dir>/<YYYY>/<MM>/`, validated by `ah lint` (the `manager-journal-entry` rule set: `ah_domain_types::manager_journal` against `ah-lib/specs/manager-journal.schema.toml`) and read into the seed by `crates/ah-manager-agent/src/seed_source.rs`.
- **Notes**: See [Manager-Agent.md](Manager-Agent.md#spawn-from-journal-execution-manager-journal-discipline-and-stale-resumption). Not to be confused with `ah session logs` (raw terminal/process output) or the **Workspace Feed** (`workspace_feed_events`, the substrate's raw event stream).

## Communication

**Communication Channel**

- **Definition**: An abstract interface for delivering messages between Agent Harbor and users. Each channel implements `send()`, `receive()`, and `subscribe()` with declared capabilities (rich content, real-time, threading).
- **Code**: `CommunicationChannel` trait (`crates/ah-core/src/communication.rs`).
- **Notes**: See [Communication-Channels.md](Communication-Channels.md). Built-in channels: CLI, WebUI, REST API, the launcher and the tray (`CliChannel`, `WebUiChannel`, `RestApiChannel`, `LauncherChannel`, `TrayChannel`). Slack, email and Telegram are channels too (`SlackChannel`, `EmailChannel`, `TelegramChannel` in `ah-core`). Planned: voice, the **Voice Channel**; `VoiceChannel` (`ah-voice`) implements the trait only behind the crate's `communication-channel` feature, which no crate enables, and its `send` is a stub.

**Voice Channel**

- **Definition**: The `CommunicationChannel` for prepared calls: an agent calls the user about a specific situation, with a call brief that primes the live responder and the thinking assistant.
- **Code**: `VoiceChannel` implementing `CommunicationChannel`.
- **Notes**: See [Voice-Channel.md](Voice-Channel.md).

**Call Brief**

- **Definition**: The write-up an agent prepares before calling the user: situation, why now (urgent calls), questions with options, the facts likely asked, and what is not known.
- **Notes**: See [Voice-Channel.md](Voice-Channel.md#the-call-brief).

**Urgent Call**

- **Definition**: A prepared call the Manager places without the user's request, for a reason from a closed list, within a rate budget; the user can always decline.
- **Notes**: See [Voice-Channel.md](Voice-Channel.md#urgent-calls).

**Voice Memo**

- **Definition**: An async voice recording submitted by the user, which is transcribed, domain-corrected, parsed for intent, and routed to the Manager Agent. Enables hands-free task submission.
- **Notes**: Flow: record → transcribe → correct → parse intent → read back → OK → route. See [Communication-Channels.md](Communication-Channels.md#voice-channel).

**Rough Note**

- **Definition**: A voice memo recorded on the go that expects no answer; kept as a note draft and later distilled, with other notes, into proposals the user reviews.
- **Notes**: See [Communication-Channels.md](Communication-Channels.md#rough-notes). _Approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; the phone proposal, rough notes)._

**Transcription**

- **Definition**: The process of converting audio speech to text via an ASR (Automatic Speech Recognition) engine. The raw transcript then undergoes domain error correction.
- **Code**: `TranscriptionProvider` trait (Whisper local default, cloud alternatives).
- **Notes**: See [Voice-Transcription.md](Voice-Transcription.md).

**Domain Error Correction**

- **Definition**: Post-transcription correction of domain-specific terms that ASR engines mis-recognize. Uses the Semantic Index's vocabulary table to match garbled terms to known project terminology via edit distance, phonetic similarity, and contextual disambiguation.
- **Code**: `DomainErrorCorrector` interface.
- **Notes**: Key examples: “agent office” → “AgentHarborFS”, “a seep” → “ACP”, “sequel light vec” → “sqlite-vec”. See [Voice-Transcription.md](Voice-Transcription.md#stage-2-domain-error-correction).

**Read-Back**

- **Definition**: What the speech pipeline understood, shown or spoken back to the user for an OK, a correction or cancel before voice input is committed.
- **Notes**: See [Voice-Read-Back.md](Voice-Read-Back.md).

**Notification Preference**

- **Definition**: User-configurable rules that determine which communication channel receives which type of message at which urgency level. Includes quiet hours and critical-message overrides.
- **Notes**: Configured per-channel, per-message-category. Example: task completions to Slack, failures to email, feedback requests to CLI.

## Anti-Halting

**Anti-Halting**

- **Definition**: The set of detection and mitigation strategies that prevent agents from becoming stuck during long-horizon execution. Covers: deadlocked processes, interactive prompts waiting for input, infinite loops, network timeouts, and idle sessions.
- **Code**: Diagnostics in `ah-core`; mitigation prompts in the TypeScript loop driver.
- **Notes**: See [Agent-Anti-Halting.md](Agent-Anti-Halting.md). Anti-halting is a subsystem of [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md), not a standalone feature.

## Task Orchestration

**Loop Mode** (the Rigid↔Dynamic axis)

- **Definition**: How much of an outer loop's control flow is fixed code versus agent
  judgment. Four selectable points: `rigid` (deterministic control flow), `smart`
  (fixed loop plus a Manager agent injecting judgment at decision points), `agentic`
  (a session drives every step, using `ah` commands as tools), `program` (the Manager
  authors a deterministic loop that then runs).
- **Code**: `LoopMode` in `crates/ah-cli/src/implement.rs`; the CLI flag is `--loop`
  on `ah implement` and `ah review`; one directory per mode under `ah-lib/loops/`.
- **Notes**: See [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)
  § "Axis A — The Rigid↔Dynamic Spectrum". The flag name **`--loop` is canonical and
  deliberate**; renaming it was considered and rejected on 2026-09-30.

  `--workflow` was rejected because "workflow" is already taken twice: `ah-lib/workflows/`
  holds _named procedures_ (`feature-discovery`, `spec-generation`), so `--workflow`
  would read as selecting one of those; and Long-Horizon-Task-Execution reserves
  "workflow" for **Level 1** ("planning workflow") as against Level 2's
  "milestone-execution **loop**", a distinction it maintains on purpose. It also
  collides with the industry meaning of a deterministic orchestration script, which is
  specifically the `program` mode — making `--workflow program` tautological and
  `--workflow agentic` near-contradictory.

  `--driver` was rejected because its common reading is a backend or implementation
  selector (`--driver docker|podman`), and because this project already uses "**loop
  driver**" for the code that runs a loop — so `--driver rigid` would be ambiguous with
  that artifact. "Agentic loop" is, by contrast, established terminology that `--loop
agentic` sits inside.

  `--loop`'s one wart is acknowledged: `agentic` is specified as having "no fixed loop",
  so the pairing is mildly paradoxical in the spec's own phrasing, while remaining
  idiomatic in general usage.

- **Not**: `--merge-policy`, which governs the _landing decision_ (whether a
  coordinator branch merges into the invoking branch) rather than who resolves a
  conflict. The two are independent; see
  `milestones/2026-09-30-review-loop-modes.milestones.org`.

**Task**

- **Definition**: The user's unit of work — what the user wants to achieve. Strategy-agnostic. Tracks prompt, workspace path, status, and timestamps. May span multiple sessions.
- **Code**: Stored in SQLite: `id`, `prompt`, `workspace_path`, `status`, `created_at`, `updated_at`.
- **UI**: Task cards in WebUI and TUI dashboard.

**Session**

- **Definition**: The unit of agent work, under one session id, that contributes to task progress. Belongs to exactly one task. A session runs one or more executions: `stopped` and `interrupted` end only the current one (**Terminal Status**), and resuming starts the next under the same id. Each execution has a monotonic execution epoch, and only reports of the current epoch are stored ([Agent Session Supervision](Agent-Session-Supervision.md) § 3, § 3.3).
- **Code**: Stored in SQLite: `id`, `task_id`, agent config, status, timestamps, log paths; the execution epoch in `crates/ah-local-db/src/session_fence.rs`.
- **Notes**: Multiple sessions per task. An execution is bounded by the context window and execution time. Not the **Execution ID**, which names a tool or shell execution inside a session.

**Session Subset**

- **Definition**: The narrowed workspace a session runs in: a copy-on-write instance of a full workspace baseline holding only the repositories (and, for a repository, the path prefixes) the session selected, prepared and published as a record rather than a path ([Workspace-Repositories.md § Full workspace starting points and session subsets](Workspace-Repositories.md#full-workspace-starting-points-and-session-subsets)).
- **Code**: `crates/ah-session-subset` (`SessionSubsetStore`, `PublishedSessionSubset`, `SessionSubsetRequest`); a preparer keeps its state in `subsets/`.
- **Notes**: Formerly "session view". Not the session viewer (`ah session view`, the TUI and WebUI session views) nor the REST `SessionView`, which show a session's activity.

**Execution Strategy**

- **Definition**: The approach the Start-Up Agent / Manager Agent selects for a task. One of: ONE-OFF (single session), PLANNING (milestone-driven iteration), RESEARCH (web search then plan), CUSTOM LOOP (specialized iteration), or SPEC_WRITING (generate specs then plan).
- **Code**: Not in the database: in the files the **Loop Driver** writes to its dump directory under `.ah/loop-state/` (`packages/loop-driver/src/dump/recorder.ts`, and `packages/loop-driver/src/state-machine.ts` for `loop-state.json`). The Start-Up Agent's decision is `startup-decision.json` (`StartupDecision`), the selected strategy is `strategy` in `loop-state.json` (`LoopState`), and a strategy forced instead of the Start-Up Agent's choice is `forceStrategy` in `task-config.json`.

**Loop Driver**

- **Definition**: The TypeScript orchestration layer that drives task execution by launching agent sessions via the Agent Harbor API. Manages loop state, iteration, and strategy-specific logic.
- **Code**: TypeScript layer above the Rust platform. Reads/writes `.ah/loop-state/` files.

**Milestone**

- **Definition**: A major checkpoint within a PLANNING strategy's `.milestones.org` file. Contains deliverables and verification criteria. Implementation agents work on one milestone at a time.

**Deliverable**

- **Definition**: A specific, verifiable output within a milestone (e.g., “API endpoint returns paginated results”, “unit tests pass for the auth module”).

**Verification Criteria**

- **Definition**: Conditions that must be met for a deliverable to be considered complete. Typically includes test commands, expected outputs, or code review approval.

## Plans & Progress

**Milestone File**

- **Definition**: An Emacs Org-mode file (`.milestones.org`) that tracks the implementation progress of an Agent Harbor initiative. Contains milestones with deliverables, verification criteria, implementation details, and outstanding tasks.
- **Code**: Validated by `ah lint` (dispatched by `.milestones.org` extension), also run by the pre-commit hook.
- **Notes**: See [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md). Formerly called "status files" with the `.status.org` extension.

## Sandboxing

**Sandbox Kind**

- **Definition**: The backend that hosts an execution: `disabled`, `local` (the platform's native sandbox), `devcontainer` or `vm`.
- **Code**: `SandboxKind`, and `SandboxBackend` (a kind with its backend-specific fields), in `ah_domain_types::sandbox` (`crates/ah-domain-types/src/sandbox.rs`).
- **Notes**: Not a sandbox profile, though each kind has a built-in profile of the same name. The executor capability field `sandbox_profiles` carries kind names. No kind wraps an external sandbox tool. See [Sandbox-Profiles.md](Sandbox-Profiles.md#sandbox-kinds).

**Sandbox Profile**

- **Definition**: A named, reusable sandbox configuration (a preset): a kind plus isolation settings, defined once in configuration or the database and selected by name.
- **Code**: `[sandbox-profiles.<name>]` (`ah_config_types::sandbox_profiles`); deprecated `[[sandbox-profile]]` / `ah_config_types::server::SandboxProfile`; `SandboxProfileId` is a profile name.
- **Notes**: _Do not confuse with_ an execution profile, which references a sandbox profile. See [Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md).

**Execution Profile**

- **Definition**: A named description of how one run executes — workspace, projects and repositories, sandbox profile, agent and model, capabilities, credential references, network, executor requirements, budget, runtime limit and delivery — shared by every launch path. Grants are intersected across layers; a published revision is immutable and bindings pin it.
- **Code**: `[execution-profiles.<name>]` (`ah_config_types::execution_profiles`); `ah-execution-profiles` (resolution, normalization, narrowing, revisions, preview).
- **Notes**: _Do not confuse with_ a sandbox profile, which it references, or with `ah_domain_types::session_supervision::TargetExecutionProfile`. See [Execution-Profiles.md](Execution-Profiles.md).

**Sandbox Spec**

- **Definition**: The resolved, validated description one execution runs under, produced from flags, configuration and a profile. The only sandbox input backends and the execution core accept.
- **Code**: `SandboxSpec` in `ah_domain_types::sandbox` (`crates/ah-domain-types/src/sandbox.rs`), resolved by `ah_config_types::sandbox_profiles::resolve_sandbox_spec`; every launching command reduces its flags to one through `crates/ah-cli/src/sandbox_selection.rs`.
- **Notes**: See [Sandbox Spec](Sandboxing/Sandbox-Spec.md).

**Confinement Profile**

- **Definition**: A named, versioned, conformance-gated sandbox profile, such as `third_party_native_minimal_v1`, whose per-OS realization is pinned by a signed conformance artifact.
- **Code**: `SandboxConformanceArtifact`, `grant_router` (`crates/ah-sandbox`); `sandbox-third-party-profile`.
- **Notes**: See [Sandbox-Profiles.md](Sandbox-Profiles.md#named-versioned-confinement-profiles).

## Workspace & Storage

**Workspace**

- **Definition**: A directory containing one or more VCS repositories that are managed together. Auto-detected by walking up from the current directory to find the top-most directory that directly contains VCS-root subdirectories. Can be explicitly marked with a `.ah-workspace` file.
- **Code**: Auto-detection in `ah-core`; configuration in `.ah-workspace/config.toml`.
- **Notes**: See [Workspaces.md](Workspaces.md). Each workspace on a server has one Manager Agent. Memory and task state are workspace-scoped. The Semantic Index is per-repository; workspace searches fan out to all constituent repo indexes. A workspace is a named collection of repositories (around which Agent Harbor may create a synthetic workspace holding workspace-level state such as a journal and a shared `AGENTS.md`), or a repository that declares the collection ([Workspace-Repositories.md](Workspace-Repositories.md)). Agent Harbor does not assume a workspace is a Reprobuild workspace.

**Named Starting Point**

- **Definition**: A named definition of a workspace, or a subset of one (including a subset of a monorepo), that Agent Harbor prepares and keeps current, and that sessions start from. It states the source and selection, materializer, build recipe, cache algebra and tracked refs.
- **Notes**: See [Named-Starting-Points.md](Named-Starting-Points.md). Extends the single-repository starting point of [Session-Starting-Points.md](Session-Starting-Points.md).

**Contraction**

- **Definition**: Deriving a smaller selection of a starting point's repositories for a session, to focus the agents or to admit an agent that is not admissible on the whole starting point. Removes repositories and, where necessary, cache entries. The result is recorded in the session's contraction record.
- **Notes**: See [Named-Starting-Points.md](Named-Starting-Points.md#contraction-serves-nsp-areq6). Excluded content must not be reachable from the session; the enforcement strength follows [Workspace-Repositories.md](Workspace-Repositories.md) (access boundary on hosted executors, focus aid on developer machines).

**Cache Algebra**

- **Definition**: The abstract contract by which Agent Harbor treats build caches: `produce` per repository or selection, `combine` (only for composable caches), `compatible`, `contract`, and `export`/`import`. A workspace declares composable caches or whole-workspace caches only; Agent Harbor never decides whether two builds are interchangeable.
- **Notes**: See [Named-Starting-Points.md](Named-Starting-Points.md#cache-algebra-serves-nsp-areq4).

**Cache Backend**

- **Definition**: The component that implements the cache algebra for a workspace (for example an adapter over Reprobuild; the plain default is whole-workspace). Distinct from the cloud, LLM and snapshot "providers".

**Server**

- **Definition**: The Agent Harbor backend process that manages workspaces, tasks, sessions, and agent execution. Provides the REST API and WebUI.
- **Code**: `ah server` CLI command (formerly `ah agent access-point`).
- **Notes**: A server can host multiple workspaces. Single-tenant mode uses SQLite; multi-tenant mode uses PostgreSQL.

**Executor**

- **Definition**: A compute resource (local machine or remote) that runs agent sessions on behalf of a server. Enrolls with a server to receive task assignments. An executor can serve multiple teams.
- **Code**: `ah executor enroll` CLI command (formerly `ah agent enroll`).
- **Notes**: Executors provide sandboxed environments for agent execution.

**FS Snapshot**

- **Definition**: A point-in-time capture of the filesystem state in an agent's workspace. Used for time-travel, rollback, and session forking. Implemented via copy-on-write mechanisms.
- **Code**: Snapshot providers in the Rust platform layer.
- **Notes**: See [CLI-FS-Snapshot-Provider-Selection.md](CLI-FS-Snapshot-Provider-Selection.md).

**Workspace Branch**

- **Definition**: A git branch (or branch-like construct) associated with a task's workspace. Agents work on workspace branches; the supervisor merges completed work.
- **Notes**: Each task typically gets its own branch to isolate changes.

**AgentHarborFS**

- **Definition**: Agent Harbor's filesystem abstraction layer. Provides sandboxed, observable file access for agents. Supports FUSE-based mounting for transparent interception of file operations.
- **Former name**: AgentFS.
- **Notes**: Enables features like copy-on-write snapshots and file access auditing.

**Copy-on-Write**

- **Definition**: A storage optimization where filesystem snapshots share unchanged data with their parent. Only modified blocks/files are physically copied. Enables cheap, fast snapshots.
- **Notes**: Implementation varies by platform: APFS clones on macOS, btrfs/ZFS snapshots on Linux, or file-level CoW via AgentHarborFS.

**Build Channel**

- **Definition**: A compile-time constant of every AH binary: `release` (a packaged build of a clean commit on a release ref: `agents`, `dev` or `stable` during the interim, `dev` or `stable` afterwards) or `dev` (everything else, including CI and test builds and the default Nix outputs). It selects the state roots, the credential store and the runtime endpoints the build uses, so builds of different channels never share local state by default.
- **Not**: a release _stage_ (alpha, beta), a run-time setting, or the "release build" of [Versioning-Strategy.md](Versioning-Strategy.md#build-identification) (a clean tree at an exact tag). `AH_DEV_MODE` does not select it.
- **Notes**: See [Local-State-Channels.md § Build channels](Local-State-Channels.md#build-channels).

**Checkout Id**

- **Definition**: A compile-time constant of every `dev`-channel AH binary: the first 12 hex digits of the SHA-256 of the canonical path of the Cargo workspace root it was built from, or, for a Nix build, of the flake revision. It keeps the dev state of different worktrees apart. A `release` build has none.
- **Not**: the git commit (`GIT_SHA`) or the `AH_DEV_MODE` worktree suffix, which is chosen at run time from the working directory.
- **Notes**: Code: `ah_domain_types::CHECKOUT_ID`. See [Local-State-Channels.md § Build channels](Local-State-Channels.md#build-channels).

**Fixture Set**

- **Definition**: The populated daemon and state databases one release wrote through a scripted, synthetic workload, with what its own read paths returned for them. The promotion gate into `dev` upgrades every fixture set with the candidate (in place within a lineage, by reset and import across a flatten) and rolls the newest back with their own releases.
- **Not**: a unit-test fixture in this repository; fixture sets live in a separate repository pinned by commit and hashes.
- **Notes**: See [Database-Promotion-Gates.md § Fixture tests](Database-Promotion-Gates.md#fixture-tests).

**Flatten**

- **Definition**: A change that replaces every migration of a migration set with one new genesis migration creating the same schema, proven equivalent, and lists the old genesis as retired. Databases created under the retired genesis are reset on their next open. It needs an operator decision, and it is the only sanctioned rewrite of a migration in the freeze set.
- **Not**: a renumber or edit of individual migrations, which is refused in the freeze set.
- **Notes**: See [Database-Promotion-Gates.md § The flatten](Database-Promotion-Gates.md#the-flatten).

**Freeze Set**

- **Definition**: The migration files at the tip of `origin/dev`, which no change may rewrite except a flatten. While releases are also cut from `agents`, `agents` has none: a rewrite there that affects a released `agents` build ships with a flatten instead, and that build's databases are reset.
- **Not**: a branch. Outside the freeze set migrations may be rewritten; a rewrite that strands a released build's databases without a flatten leaves them unrecognized, refused loudly and repaired with `ah db repair`.
- **Notes**: See [Database-Promotion-Gates.md § The freeze set](Database-Promotion-Gates.md#the-freeze-set).

**Genesis Migration**

- **Definition**: The first migration of a lineage (today `20260921000001_genesis`): the complete schema in one file. A database's genesis row, the lowest-version row of its `ah_schema_migrations` tracking table, identifies the lineage it was created under.
- **Notes**: See [Local-State-Isolation.md § Lineages and flattens](Local-State-Isolation.md#lineages-and-flattens).

**Release Ref**

- **Definition**: A branch whose commits may be released, listed in `release-refs.toml`: `agents`, `dev` and `stable` during the interim in which releases are cut from `agents`, `dev` and `stable` afterwards. See also Freeze Set.
- **Notes**: See [Local-State-Channels.md § Release refs](Local-State-Channels.md#release-refs).

**Retired Lineage**

- **Definition**: The migration set of a genesis that a flatten replaced, or the chain-era history before the first genesis. A local database whose genesis row is at a retired genesis version, or that carries a retired runner's markers, is class `retired`: the build resets it automatically and loudly at the same path, keeps the original and its siblings in `quarantine/`, and imports its rows.
- **Not**: an `unrecognized` store, which is never changed without `ah db repair`. Do not call the reset a "nuke": nothing is deleted.
- **Notes**: See [Local-State-Recovery.md § The lineage reset](Local-State-Recovery.md#the-lineage-reset).

**Unrecognized Store**

- **Definition**: A local database at a build's own location, created under the build's current genesis (or a genesis it does not know), whose migration history the build does not recognize: a missing, modified or back-dated migration, a missing stamp, or an identity stamp of another channel, checkout or store. The build writes nothing to it and uses no other database in its place; it reports the store as unavailable on every command until the operator runs `ah db repair`.
- **Not**: a store that is merely `behind` (migrated on open), `ahead` (written by a newer release of the same lineage, used read-write) or `retired` (reset automatically). Do not call it a "foreign store".
- **Notes**: See [Local-State-Classes.md](Local-State-Classes.md).

## Credential Vault & Crypto

Canonical source: `Platform-Login-and-Credential-Sync.md` §"Key hierarchy" / "AEAD
and key commitment" / "Two-Secret Key Derivation".

### Envelope encryption

- **Definition**: The core design: each secret is sealed under its own per-secret
  **DEK**; keys only ever _wrap_ other keys, never the (large) content. Makes
  sharing and rotation cheap (re-wrap a DEK, not re-encrypt content).

### Root Unlock Key (RUK)

- **Definition**: Never leaves the device, never sent to the server. Produced by
  whichever unlock path is configured (passphrase + Secret Key, OS keystore, TPM,
  or passkey PRF). Its only job is to unwrap the UMK.

### User Master Key (UMK)

- **Definition**: A random 256-bit key. Stored server-side only as ciphertext,
  wrapped once per enrolled device / unlock path / recovery key. Encrypts the
  user's personal secrets and is the root of the user's identity.
- **Code**: `crates/ah-vault/src/umk.rs`.

### Data Encryption Key (DEK)

- **Definition**: A fresh random 256-bit key per credential object. The credential
  ciphertext is sealed under its DEK; the DEK is wrapped under the UMK (personal
  secret) or under a **Team Key** (shared secret).
- **Code**: `crates/ah-vault-crypto/src/envelope.rs`.

### Team Key

- **Definition**: Per-team KEK under which a shared secret's DEK is wrapped, so a
  team member unwraps it without the owner's UMK. Wrapped to each member's X25519
  public key; rotated (epoch-bumped) on member removal.

### Two-Secret Key Derivation (2SKD)

- **Definition**: The passphrase is stretched with **Argon2id** (≥ 64 MiB, ≥ 3
  iterations, parallelism 1), then combined (HKDF + XOR) with a high-entropy,
  client-generated **Secret Key** (≈ 128 bits, shown once in an "Emergency Kit").
  The server never sees the Secret Key, so even a full server breach cannot mount
  an offline guessing attack against the passphrase alone.
- **Code**: `crates/ah-vault-crypto/src/kdf.rs`.

### Commitment tag

- **Definition**: ChaCha20-Poly1305 / AES-GCM are **not** key-committing — an
  attacker who controls keys can craft one ciphertext that decrypts validly under
  two keys ("invisible salamanders" / partitioning-oracle). Every sealed object
  carries an explicit **HKDF-SHA-256-derived commitment tag** bound to the DEK,
  verified on decrypt.
- **Code**: `crates/ah-vault-crypto/src/aead.rs`.

### AEAD (XChaCha20-Poly1305)

- **Definition**: The default authenticated cipher: 256-bit keys, a 192-bit random
  nonce (removes AES-GCM's 96-bit nonce-reuse footgun), constant-time without
  AES-NI. `aes-256-gcm` is supported where AES-NI is guaranteed.

### Soft Credential

- **Definition**: A serving credential produced by an authentication ceremony that
  grants inference or session access until it expires or rotates, without by itself
  being able to solve a fresh interactive login + 2FA challenge:
  `CredentialKind::LongLivedIssuedToken` (e.g., Claude `setup-token`),
  `CredentialKind::StaticKey`, portable `CredentialKind::BrowserSession`
  (`SessionBundle` with `Migratable` verdict), and `CredentialKind::RotatingToken`
  (OAuth access + refresh token pairs).
- **Code**: `CredentialKind` (`crates/ah-credentials/src/kind.rs`),
  `RegistryVaultPayload` (`crates/ah-credentials/src/vault_payload.rs`),
  `SessionBundle` (`crates/browser-credentials-migration/src/session.rs`).
- **Notes**: Syncing soft credentials keeps remote executors warm so CLI and
  browser-chat sessions start immediately without per-session login ceremonies, and
  supports the `LoginAutonomy::HumanAlways` posture for developers who never enroll
  hard credentials and refresh manually on expiry. _Do not confuse with_ **Hard
  Credential**. See [Credential-Automation.md](Credential-Automation.md) and
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md).

### Hard Credential

- **Definition**: Long-lived authentication factor material that lets Agent Harbor
  satisfy a provider login or 2FA challenge unattended when a soft credential
  expires or is revoked: TOTP seeds (`SecretTier::TwoFactor`), AH-managed
  software passkeys (`SoftTokenCredential`), and scoped email magic-link channels
  (`InboundAddress`).
- **Code**: `EnrollFactor` (`crates/ah-credentials/src/enrollment.rs`),
  `VaultTwoFactorStore` (`crates/ah-credentials/src/two_factor.rs`),
  `SoftTokenCredential` (`crates/ah-authenticator/src/webauthn_soft.rs`),
  `InboundAddress` (`crates/ah-credentials/src/email_link.rs`).
- **Notes**: Strictly optional (`LoginAutonomy::StoredFactors`). Because compromise
  of a hard credential can lead to account takeover rather than bounded inference
  abuse ([Credential-Threat-Model.md](Credential-Threat-Model.md)), developers may
  decline hard-credential enrollment and rely solely on synced **Soft Credentials**
  with manual refresh. See
  [Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md).

### SessionBundle

- **Definition**: A versioned, provider-agnostic portable browser-session snapshot
  (cleartext cookies, `localStorage`, optional `IndexedDB`, browser `Fingerprint`,
  and a `Migratability` verdict of `Migratable`, `DeviceBound`, or `Unknown`)
  extracted from an authenticated browser and sealed as a vault object of kind
  `browser-session`.
- **Code**: `SessionBundle` (`crates/browser-credentials-migration/src/session.rs`).
- **Notes**: Enables cross-executor warm browser sessions where the provider does
  not bind cookies to device hardware (`DeviceBound` / DBSC). See
  [Browser-Session-Migration.md](Browser-Session-Migration.md).

## Organizations, Teams & Tenancy

See [Organizations-and-Teams.md](Organizations-and-Teams.md) for the full model.

**Organization** (Org)

- **Definition**: The **canonical name for the customer entity** — the account
  that owns the subscription, plan, seats, organization membership, and the teams
  within it. An org admin creates and manages teams. The organization is also the
  unit of data isolation — see **Tenant** for that register.
- **Code**: `orgs` table (the entity); `org_id` foreign-key columns express
  "which organization owns/scopes this row" across both the commercial tables
  (`org_members.org_id`, `subscriptions.org_id`) and the product tables (unifying
  the legacy product `tenant_id` → `org_id`).
- **Notes**: **Organization/org is the one noun for the entity** — use it in
  specs, UI, API resources, docs, and DB ownership columns. Do **not** use
  "tenant" as a second name for the entity (see **Tenant**), and do **not** use
  "organization" for a **Team**.

**Tenant** (isolation register)

- **Definition**: Not a separate entity — the **isolation register**: an
  Organization in its role as the unit of multi-tenant data isolation.
  "Multi-tenant" (PostgreSQL + RLS) vs. "single-tenant" (SQLite) name the
  deployment architecture; the context that scopes every query to one
  organization is the _tenant context_.
- **Code**: `TenantContext` / `TenantId` (`crates/ah-local-db/src/tenant.rs`) —
  the RLS-scoping primitive every Store requires; `tenant_middleware`; RLS
  `org_id = current_org_id()`. These carry the organization's id **in its
  isolation role** (the value is an org id; the type is named for the isolation
  job). Kept as `Tenant*` — the isolation mechanism is where "tenant" is the right
  word, and renaming it buys no clarity.
- **Notes**: **"The organization is the tenant"** — **org** names the entity,
  **tenant** names its isolation role. Use "tenant" **only** for the isolation
  mechanism/architecture ("multi-tenant mode", "tenant isolation", "per-tenant
  quota") — **never as a noun for the entity** (say **Organization**), and never
  for a **Team** (`team_id` is a sub-scope, not an isolation key).

**Team**

- **Definition**: A first-class sub-unit **within** an organization that owns the
  working resources — workspaces, dashboards, the repository catalog, and
  sessions — and to which executors are made available. Team membership
  determines access. A team belongs to exactly one organization.
- **Code**: The `teams` / `team_members` tables (the genesis migration,
  `crates/ah-local-db/migrations/20260921000001_genesis.up.sql` and its
  `postgres/` twin) and the team membership store
  `crates/ah-local-db/src/team_members.rs`; see
  [Organizations-and-Teams.md](Organizations-and-Teams.md). Distinct from
  `vault_team_members` (a credential-vault key directory) and from the
  org-member manager currently mislabeled "team".
- **Notes**: `team_id` is an ownership **sub-scope** on team-owned resources,
  never an isolation boundary — the organization (`org_id`) stays the RLS key. A
  resource that is not a team's belongs to a member's personal profile
  ([Organizations-and-Teams.md → Resource Ownership](Organizations-and-Teams.md#resource-ownership)).
  Do not conflate a Team with an Organization.

**Active Team**

- **Definition**: The (organization, team) pair a user currently has selected. It
  fixes the organization (and thus the isolation boundary) and scopes most
  dashboard and list queries. A user may belong to multiple teams across multiple
  organizations and switch between them.
- **Notes**: Resolved server-side from membership (with a client override); the
  default is the user's first team in the resolved organization.

## Test Tooling

**LlmMockServer**

- **Definition**: A mode of the `llm-api-proxy` binary that returns scripted LLM responses from scenario files instead of forwarding to a real LLM API. Used in E2E tests to make agent behavior deterministic. Invoked via `llm-api-proxy test-server` (to be renamed `llm-api-proxy mock`).
- **Code**: `llm-api-proxy test-server` subcommand, `ScenarioPlayer` in `crates/llm-api-proxy/src/scenario/mod.rs`.
- **Short form**: "mock server" (after first reference in a document).
- **Notes**: Not to be confused with `LlmApiProxy` (proxy mode), which forwards to real LLM APIs. The mock server replays scenario timelines — it does not proxy anything.

**LlmApiProxy**

- **Definition**: A mode of the `llm-api-proxy` binary that forwards LLM API requests to real providers (OpenAI, Anthropic) with optional logging, API translation (OpenAI ↔ Anthropic), and rate limiting. Used in production and for testing with real LLM responses.
- **Code**: `llm-api-proxy proxy` subcommand, `DynamicRouter` in `crates/llm-api-proxy/src/routing/mod.rs`.
- **Short form**: "proxy" or "LLM proxy" (after first reference).
- **Notes**: Distinct from `LlmMockServer`. Both are modes of the same `llm-api-proxy` binary.

**AcpScenarioPlaybackAgent**

- **Definition**: An ACP server that replays scripted tool calls from scenario files while executing real tools on real filesystems. It receives prompts via the ACP protocol, matches them against scenario timelines, and performs actual file writes, shell commands, and other tool operations. Used in E2E tests to make agent decisions deterministic while exercising the full tool execution pipeline.
- **Code**: `mock-agent` binary in ACP mode, `crates/mock-agent/src/executor.rs`. To be split into a dedicated `acp-scenario-playback-agent` binary.
- **Short form**: "playback agent" (after first reference).
- **Notes**: Despite the legacy name "mock-agent", this is a **real agent** that modifies the filesystem — only the LLM decision-making is scripted. Not to be confused with `TuiScenarioPlayer`.

**TuiScenarioPlayer**

- **Definition**: A visual replay tool that streams pre-recorded scenario events through the Agent Harbor TUI or WebUI for demos, UI testing, and development. No ACP protocol, no real tool execution — pure visual playback.
- **Code**: `mock-agent` binary in simulation mode. To be split into a dedicated `tui-scenario-player` binary.
- **Short form**: "TUI player" (after first reference).
- **Notes**: Distinct from `AcpScenarioPlaybackAgent`. Does not modify the filesystem.

**Developer**

- **Definition**: The Agent Harbor user who **drives the development process** — provides the project's intent, runs `ah`, reviews and approves specs, and steers the Manager Agent. This is the human Agent Harbor works _for_. Distinct from the **End User** (below).
- **Short form**: "the developer" — use it instead of a bare "the user" wherever the development-driver vs software-user distinction matters.
- **Notes**: The developer's authoritative, certain intentions are captured as the project's **authoritative requirements** — designated, provenance-marked spec files (see [Spec-Writing.md](Spec-Writing.md) and [Feature-Catalog.md](Feature-Catalog.md)). Not the infrastructure "operator" (admin/support audience) nor an auth "principal" (IAM sense).

**End User**

- **Definition**: A user of the **software the developer is building** with Agent Harbor — _not_ an Agent Harbor user.
- **Notes**: `specs/Multi-OS-Testing.md` formerly redefined "End-User" to mean the Agent Harbor client user (the opposite); that local redefinition is deprecated — use **Developer** for the Agent Harbor user.

**Authoritative Requirements** (aka **areqs**)

- **Definition**: The subset of a project's spec content that is **authoritatively the developer's** — things we are _certain_ the developer wants (stated intent, mandated features, non-negotiable constraints) — as opposed to content the agents decided or inferred. Captured in designated spec files / provenance markers (see [Spec-Writing.md](Spec-Writing.md), [Feature-Catalog.md](Feature-Catalog.md)).
- **Notes**: The Manager Agent must stay aligned with the authoritative requirements; it reads them from the project's spec files rather than having them injected ad hoc. See [Manager-Agent.md](Manager-Agent.md).
- **Writing and reviewing them**: State them as outcomes, and label any required means a _non-negotiable constraint_. Everything else in a spec is **design**, which names the requirements it serves and which review may replace. A finding that would change an authoritative requirement goes to the developer and is never applied. See [Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design).
- **Soft areqs**: Targets, typically numeric budgets, that planning and review never change, but that the implementer may relax by up to a stated tolerance (25% by default) on recorded measurements, notifying the developer. See [Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design).

## Desktop Processes

**Background Process** (formerly **Tier 1**, the **Tier-1 launcher**, `ah-tier1`)

- **Definition**: The small always-running per-user process that owns the
  Agent Harbor tray icon, the global launcher and hold-to-talk hotkeys, voice
  entry (including always-on listening for the leader phrase) and feedback
  notifications. It starts at login and is the only thing resident when no
  work is running.
- **Code**: the `ah-background` binary (`crates/ah-background`); on macOS it
  ships as `Agent Harbor Background Process.app` inside `Agent Harbor.app`;
  `AH_BACKGROUND_*` settings.
- **Notes**: "Tier 1" stays the architecture term in
  [Auto-Daemonization.md](Auto-Daemonization.md), where Tier 2 is the
  **Daemon**. Say **Background Process** everywhere else. It never starts the
  Daemon just to feed the tray. Not to be confused with an agent's command
  moved to the background while it waits for input (`ah-background-proc`,
  `BackgroundProcessManager`; see
  [Agent-Anti-Halting.md](Agent-Anti-Halting.md) § Background Process
  Manager).

**Launcher**

- **Definition**: The composer window the Background Process shows on the
  launcher hotkey or from the tray, for starting a task or a chat.
- **Code**: `crates/ah-background/ui/launcher.slint`.
- **Notes**: A window of the Background Process, not a separate program.
  See [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md).

**Daemon** (Tier 2)

- **Definition**: The per-user server process that runs tasks, sessions and
  the REST/SSE API. Started on demand (by the Background Process, the CLI or
  the GUI) and idles out when unused (`daemon.idle-timeout-secs`), but not
  while it keeps this machine enrolled in the user's fleet.
- **Code**: `ah daemon serve`; `crates/ah-rest-server`.
- **Notes**: Distinct from the Background Process; the two have separate login
  registrations so either can be disabled alone.

## Fleet Balance

**Capacity Pool**

- **Definition**: One requirement class (OS family, architecture and required
  capabilities) together with the executors that satisfy it and the ready work
  that needs it. Balance is computed per pool, because work that needs macOS
  cannot use idle Linux executors.
- **Code**: `RequirementClass` and its `pool_id` (`crates/ah-fleet-balance/src/pools.rs`); each pool's `PoolBalance` (`ah_rest_api_contract::fleet_balance`) in the snapshot that `GET /api/v1/fleet/balance` serves.
- **Notes**: See [Balance-Model.md → Capacity pools](Fleet-Balance/Balance-Model.md#capacity-pools).
  Work without requirements is in the pool `any`.

**Sustainable Sessions**

- **Definition**: The unit of the balance: the number of agent sessions a
  resource could keep running for the balance horizon (default 5 hours),
  counting those already running.
- **Code**: The unit of `Supplies` (`crates/ah-fleet-balance/src/state.rs`) and of every supply `BalanceModel::snapshot` (`ah-fleet-balance`) reports.
- **Notes**: See [Balance-Model.md → The common unit](Fleet-Balance/Balance-Model.md#the-common-unit).
  Not a concurrency limit and not a session count.

**Binding Resource**

- **Definition**: The one of inference, compute, backlog and operator capacity
  whose sustainable sessions are fewest in a pool, and which therefore sets the
  pool's throughput. (Operator capacity proposed 2026-11-24.)
- **Code**: `classify` decides which resources bind, and `binding_resources` lists the `Resource`s a state names (`crates/ah-fleet-balance/src/state.rs`); a pool's `state` in the snapshot names it.
- **Notes**: See [Balance-Model.md → Binding resource and state](Fleet-Balance/Balance-Model.md#binding-resource-and-state).
  Distinct from the **bottleneck** named by Fleet-Capacity's backlog-pressure
  signal, which the balance model generalizes.

**Deficit**

- **Definition**: A pool's binding resource together with its size: the
  sustainable sessions it would have to grow by before the next resource binds.
- **Code**: `deficit_sessions` (`crates/ah-fleet-balance/src/state.rs`), reported as a pool's `deficit_sessions` in the snapshot.
- **Notes**: See [Balance-Model.md → Deficits](Fleet-Balance/Balance-Model.md#deficits).
  A backlog deficit means too little ready work, not too much.

**Perishable Surplus**

- **Definition**: Capacity whose value is lost if it goes unused: quota that
  resets unused, and rented executors that idle.
- **Code**: `PerishableSurplus` (`ah_rest_api_contract::fleet_balance`), listed by `BalanceModel::snapshot` from `inference::quota_resetting_unused` and the rented executors left idle (`crates/ah-fleet-balance/src/balance.rs`).
- **Notes**: See [Balance-Model.md → Perishable surplus](Fleet-Balance/Balance-Model.md#perishable-surplus).
  Idle owned machines are slack, not perishable surplus.

**Remedy**

- **Definition**: A proposed action that grows a pool's binding resource, or
  releases perishable surplus, with its options, autonomy level and lifecycle.
- **Code**: Planned. No code yet.
- **Notes**: See [Remedies.md](Fleet-Balance/Remedies.md). Kinds: inference,
  compute, backlog, operator (proposed 2026-11-24) and release.

**Away Window**

- **Definition**: A stretch of at least two hours (any length within quiet
  hours) in which the operator verdict is `away`: no front-end activity and
  no answer from the operator.
- **Code**: Planned. No code yet.
- **Notes**: See [Away-Hours.md → Away windows](Fleet-Balance/Away-Hours.md#away-windows).
  The `away-capacity-unused` evidence measures the compute and inference
  left unused in them, and the `fleet.away_spare` condition holds in them
  while capacity is spare.

**Away-Hours Policy**

- **Definition**: How a fleet uses the operator's away windows: the work,
  its mechanisms (trigger bindings on `fleet.away_spare`, scheduled tasks or
  the fleet manager's own wakes), its guards and its morning report, kept by
  the fleet manager in `.ah/manager/away-hours.md`.
- **Code**: Planned. No code yet.
- **Notes**: See [Away-Hours-Work.md](../ah-lib/guides/Away-Hours-Work.md) and its
  template. The `operator.away_work` remedy asks the manager to write one and
  measures only whether the capacity is used, not whether a policy exists.

**Purchase Request**

- **Definition**: A durable inbox request in which a person completes a
  purchase of LLM capacity on the provider's own page, in a browser surface
  Agent Harbor opened and prepared. Agent Harbor then onboards what was bought.
- **Code**: Planned. No code yet.
- **Notes**: See [Inference-Remedies.md → The purchase request](Fleet-Balance/Inference-Remedies.md#the-purchase-request).
  Modelled on the **LoginRequest**. Agent Harbor never types into payment
  fields.

**Managed Executor**

- **Definition**: An executor rented from the Agent Harbor platform, which
  provisions and operates it. Linux and Windows managed executors are
  confidential-computing guests that must pass attestation before they receive
  work or credentials.
- **Code**: Planned in the open-source tree; the platform side is in the
  commercial `platform/` submodule.
- **Notes**: See [Compute-Remedies.md → Rent managed TEE executors](Fleet-Balance/Compute-Remedies.md#4-rent-managed-tee-executors).
  Its executor `ownership` is `managed`. Not to be confused with the **Managed
  Agent Sandbox Executor**, which observes agent runs controlled by a third
  party.

**Compute Acquisition Document**

- **Definition**: A workspace's or person's own document stating how they get
  more compute and give it back: their situation, the options they consider,
  how they read Agent Harbor's measurements, and which steps agents and people
  take. Acquisition reviews follow it.
- **Code**: The REST server prepares compute orders from the document at `ServerConfig::compute_acquisition_guide` (`crates/ah-rest-server/src/config.rs`; `POST /api/v1/compute-orders`, `crates/ah-rest-server/src/compute_orders.rs`). Planned: setting that path from `fleet.compute-acquisition.guide-path`; no configuration sets it yet, so a server prepares no order.
- **Notes**: Written with the ah-lib guide
  [Acquiring-Compute.md](../ah-lib/guides/Acquiring-Compute.md) and its template.
  Agent Harbor defines the measurements, not the decision rule.

**Hub Trust Level**

- **Definition**: Whether a connected hub (`[servers.<name>] trust`) may judge
  executors on its own (`trusted`) or needs an executor endorsement from one of
  the user's devices for every action that gives an executor work or secrets
  (`untrusted`).
- **Code**: Planned. No code yet.
- **Notes**: See [Hub-Trust.md](Hub-Trust.md). Self-hosted hubs default to
  `trusted`. The commercial Agent Harbor hub is always `untrusted`.

**Executor Endorsement**

- **Definition**: A statement signed by a user's device key, after that device
  verified an executor's TEE attestation, that authorizes an untrusted hub to
  place sessions on, relay credentials to, attach workspaces to and manage that
  one executor until it expires.
- **Code**: Planned. No code yet.
- **Notes**: See [Hub-Trust.md → Executor endorsement](Hub-Trust.md#executor-endorsement).
  Checked by every party that releases something to the executor, never taken
  from the hub's word.

**Cost per Session-Hour**

- **Definition**: What one owned host, rented executor or subscription cost over
  a period, divided by the session-hours of work it delivered in that period.
  Built only from prices and charges the operator pays.
- **Code**: Planned. No code yet.
- **Notes**: See [Fleet-Economics.md → Measures](Fleet-Balance/Fleet-Economics.md#measures).
  Not an API-rate equivalent, which WUI-AREQ1 allows only labelled as one.

**Issue-Hunting Campaign**

- **Definition**: A curated-backlog campaign that spends otherwise idle
  capacity on finding confirmed defects in a workspace: spec review, conformance
  audit, review sweep, test gap or QA session.
- **Code**: Planned. No code yet.
- **Notes**: See [Issue-Hunting-Campaigns.md](Fleet-Balance/Issue-Hunting-Campaigns.md).
  It stops when its yield of confirmed issues falls below its floor. It is
  started by an issue-hunting trigger or by hand, never by a remedy on its
  own (amended 2026-11-26).

**Issue-Hunting Trigger**

- **Definition**: A trigger binding or scheduled task in a workspace that
  starts issue-hunting campaigns, set up by the fleet manager with the
  operator's agreement, for example when ready work falls below a level, at
  night while the operator is away, or when quota is about to reset unused.
- **Code**: Planned. No code yet.
- **Notes**: See [Issue-Hunting-Triggers.md](../ah-lib/guides/Issue-Hunting-Triggers.md)
  and [Backlog-Remedies.md → Hunt](Fleet-Balance/Backlog-Remedies.md#6-hunt).
  Recorded in `.ah/manager/issue-hunting.md`.

**Low-Backlog Alert** (`fleet.backlog_low`)

- **Definition**: A default fleet condition raised when ready work runs
  quite low (by default at most 0.8 times what compute and inference could
  run, for 4 hours) after a period of plenty (at least 1.5 times, for 24
  hours within 14 days). It prompts the fleet manager to start a
  conversation with the operator about hunting triggers.
- **Code**: Planned. No code yet.
- **Notes**: See [Backlog-Remedies.md → The low-backlog condition](Fleet-Balance/Backlog-Remedies.md#the-low-backlog-condition-fleetbacklog_low).
  It never pages a person; it wakes the fleet manager and feeds trigger
  bindings. A new period of plenty re-arms it.

**Provisional Issue**

- **Definition**: An issue recorded from reading specifications or code, grounded
  in quotes, that nobody has watched fail. It is not ready work until an
  adversarial test demonstrates it.
- **Code**: Planned. No code yet.
- **Notes**: See [`ah-lib/guides/Provisional-Issues.md`](../ah-lib/guides/Provisional-Issues.md)
  and [`Issue-Files.md` → The provisional state](../ah-lib/specs/Issue-Files.md#the-provisional-state).
  Distinct from a `filed` issue, which nobody has investigated at all.

**Operator Capacity**

- **Definition**: The fourth capacity of the balance: the sessions the
  operator can keep supplied with answers, approvals, reviews and decisions
  over the balance horizon, in sustainable sessions. Measured primarily by
  the operator's response latency and the time sessions wait on them.
- **Code**: `operator_supply` and `OperatorSupply` (`crates/ah-fleet-balance/src/operator.rs`) compute it as `O` from `OperatorInput`. Planned: a source of the operator signals; until one exists the server's `UnmeasuredOperator` reports the verdict `unknown`.
- **Notes**: Proposed 2026-11-24. See [Operator-Capacity.md](Fleet-Balance/Operator-Capacity.md)
  and [Balance-Model.md → Operator supply](Fleet-Balance/Balance-Model.md#operator-supply-o).
  It describes a workload against a person's time, not the person.

**Attention Signals**

- **Definition**: The operator-capacity signals that describe the operator's
  own activity: handling time, time in surfaces, input volume and estimated
  reading (viewport or gaze). Collected on the operator's own machine and
  shared beyond it only by their own choice.
- **Code**: `AttentionSignals` (`crates/ah-fleet-balance/src/inputs.rs`), the input the balance model computes `a` and `A_present` from. Planned: collecting them; the server passes `AttentionSignals::None` (`UnmeasuredOperator`).
- **Notes**: See [Operator-Capacity.md → Privacy and consent](Fleet-Balance/Operator-Capacity.md#privacy-and-consent).
  Response latency and waiting are not attention signals: they are derived
  from session states the server already keeps.

**Balance Square**

- **Definition**: The glance graphic of the four capacities: each on a
  diagonal of a square box, its corner at its supply over the throughput, the
  throughput drawn as a dashed square. A balanced fleet draws an even square;
  the binding corner touches the dashed square and the others reach out by
  their slack.
- **Code**: None: superseded on 2026-11-25 (the fleet dialog draws the four
  capacities as bars on one scale with the throughput rule).
- **Notes**: See [Fleet-Summary.md → The balance square](Fleet-Balance/Fleet-Summary.md#the-balance-square)
  and [The dialog](Fleet-Balance/Fleet-Summary.md#the-dialog).

**Operator Interview**

- **Definition**: A short, bounded conversation in which the manager asks the
  operator the questions whose answers let it decide alone in the future,
  drawn from dreaming findings or from first-principles analysis of the
  software being built, and codifies the answers in the manager's behavior
  files, repository specs or the workspace knowledge base.
- **Code**: Planned. No code yet.
- **Notes**: See [Operator-Remedies.md → Interview](Fleet-Balance/Operator-Remedies.md#4-interview).
  Its goal is the manager's autonomy: fewer future operator questions.

**Adversarial Test**

- **Definition**: A test built to make the failure a provisional issue claims
  happen. Failing for the stated reason confirms the issue; the fix makes the
  same test pass, and it stays in the suite as the regression test.
- **Code**: Planned. No code yet.
- **Notes**: See [`ah-lib/guides/Provisional-Issues.md`](../ah-lib/guides/Provisional-Issues.md).
  Proven by reverting the fix and watching the test fail again.

## Usage Guidance

1. Prefer **Tool Invocation**, **Shell Execution**, **Process Execution** in specs and docs.
2. When referencing code, include legacy names in parentheses:
   - “Shell Execution (`SandboxCommandStarted/Completed`)”.
3. Use **Activity Card** for timeline cards; use **Activity Row** for WebUI list rows.
4. Use **Manager Agent** (not “Start-Up Agent”) when referring to the evolved orchestrator with memory and semantic search capabilities.
5. Distinguish **Semantic Index** (indexes existing documents) from **Agent Memory** (stores agent-generated knowledge as markdown files).
6. Use **Communication Channel** as the generic term; name the specific channel when the distinction matters (e.g., “Voice Channel”, “Slack Channel”).
7. Use **Milestone File** and `.milestones.org` (not “status file” or `.status.org`).
8. Use **Server** (not “access point”) and **Executor** (not “enrolled agent”) for infrastructure components.
9. Use **Workspace** when referring to the multi-repo directory scope managed by a Manager Agent.
10. Use `LlmMockServer` when referring to the mock/test mode of `llm-api-proxy`; use `LlmApiProxy` when referring to the real-provider proxy mode.
11. Use `AcpScenarioPlaybackAgent` (not "mock-agent") when referring to the ACP playback tool. Use `TuiScenarioPlayer` for the visual replay tool.
12. Use **Developer** for the Agent Harbor user who drives development, and **end user** for users of the software being built. Avoid a bare "the user" — and "operator"/"principal" — where the distinction matters.
13. Use **Background Process** for the always-running tray/hotkey process (`ah-background`) and **Daemon** for the on-demand task server; reserve "Tier 1"/"Tier 2" for the architecture discussion in Auto-Daemonization.md.
14. **Organization/org** is the one noun for the customer entity (billing, membership, product, API, and DB ownership columns `org_id` / the `orgs` table). **Tenant** is the same entity's _isolation role_ — use it only for the isolation mechanism/architecture ("multi-tenant mode", "tenant isolation", per-tenant quota) and the `TenantContext`/`TenantId` isolation primitive; **never as an entity noun**. "The organization is the tenant." Use **Team** for the intra-org owner of workspaces/dashboards/sessions — never call a Team an "organization", and never treat `team_id` as an isolation key.

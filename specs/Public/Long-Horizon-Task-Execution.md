---
title: Long-Horizon Task Execution
status: Draft
last_updated: 2026-01-15
---

# Long-Horizon Task Execution

## Summary

Long-Horizon Task Execution enables Agent Harbor to autonomously drive multi-milestone development plans over extended periods (hours to days) with minimal human intervention. The system combines process diagnostics for anti-halting, multi-agent code review, external research integration, and supervisor-driven orchestration to ensure agents complete complex tasks successfully.

This specification defines the architecture and behaviors for:

1. **Anti-Halting Detection and Mitigation**: Automatically detect stuck or hanging commands, provide diagnostic feedback, and enable agents to interact with backgrounded processes waiting for input.
2. **Supervisor Agent Orchestration**: Drive milestone completion by coordinating implementation agents, reviewers, and researchers.
3. **Automated Code Review**: Deploy specialized review agents at milestone boundaries to validate quality, security, and correctness.
4. **Research Integration**: Leverage external AI agents and web search to overcome blocking difficulties.
5. **Session Forking for Research Injection**: Use [Agent Time-Travel](Agent-Time-Travel.md) to inject research findings at optimal points.

## Goals

- Enable agents to work autonomously on multi-day development tasks defined in [`.status.org`](Status-Files.md) files.
- Detect and recover from execution halts (deadlocks, interactive prompts, infinite loops, network timeouts).
- Ensure code quality through multi-perspective automated review before milestone completion.
- Integrate external research capabilities when implementation agents face difficulties.
- Maintain full auditability and reproducibility via [Agent Time-Travel](Agent-Time-Travel.md) and [Session Recording](ah-agent-record.md).

## Non-Goals

- Replacing human judgment on architectural decisions or product direction.
- Fully automated deployment to production without human approval.
- Infinite autonomous operation without periodic human checkpoints.

## Architecture Overview

```
                    +------------------+
                    | Development Plan |
                    | (.status.org)    |
                    +--------+---------+
                             |
                    +--------v---------+
                    |  Supervisor Agent |
                    |   (Stateless)    |
                    +--------+---------+
                             |
        +--------------------+--------------------+
        |                    |                    |
+-------v-------+   +--------v-------+   +-------v-------+
| Implementation|   |  Code Review   |   |   Research    |
|    Agent      |   |    Agents      |   |    Agent      |
+-------+-------+   +--------+-------+   +-------+-------+
        |                    |                    |
(Localized Anti-    (Fixes & Reports)    (Forks Session)
 Halting Measures)
```

### Component Relationships

- **Supervisor Agent**: A stateless orchestrator that wakes up to evaluate the state of the workspace (original changes + review improvements). It decides whether to merge changes and trigger the next phase (continue milestone, next milestone, or new reviews), then terminates.
- **Implementation Agent**: The primary coding agent (e.g., Claude Code, Codex) executing milestone tasks.
- **Code Review Agents**: Specialized agents launched in isolated workspaces using `ah agent start`. They validate quality and **proactively fix** confirmed issues (e.g., by reproducing bugs in tests and fixing them) before reporting back.
- **Research Agent**: Activated if the implementation agent is detected to have abandoned goals due to technical difficulties. It uses web search to find solutions and forks the session from the point of divergence.
- **Anti-Halting Measures**: A set of localized measures that ensure agents (implementation, review, etc.) do not get stuck, transparent to the supervisor.

## Execution Loop

The long-horizon execution loop is driven by a simple state machine that launches agents via the `ah acp` command. All agents run as **ACP servers** (not just external programs) because the loop driver may need to send **follow-up messages** to agents when they fail to deliver on their goals—for example, when the agent claims tests pass but verification shows they don't, or when output doesn't conform to the required schema.

### Loop Structure

```
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 1: Launch Implementation Agent (via `ah acp`)                     │
│                                                                         │
│  Prompt: "Read the status file at <path> and implement the next         │
│           milestone. Update deliverable checkboxes as you complete      │
│           them. Signal completion by updating the milestone status."    │
│                                                                         │
│  → Loop driver monitors ACP session for completion signal               │
│  → Anti-halting measures run transparently (stall detection, etc.)      │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 2: Launch Coordinator Review Agent (via `ah acp`)                 │
│                                                                         │
│  The coordinator examines the implementation agent's changes and logs   │
│  to determine:                                                          │
│    a) Whether abandonment occurred (agent deviated due to blockers)     │
│    b) Which review agents should be invoked for this milestone          │
│                                                                         │
│  Output: JSON with either:                                              │
│    - { "outcome": "deliver-expert-help", ... } → triggers research      │
│    - { "outcome": "request-reviews", "reviewers": [...] }               │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 3: Launch Review Agents (via `ah acp`)                            │
│                                                                         │
│  Execution modes:                                                       │
│    • SEQUENTIAL: Each reviewer runs in the main workspace, seeing       │
│      fixes from previous reviewers. Simpler but slower.                 │
│                                                                         │
│    • PARALLEL: Requires AgentFS workspace branching. Each reviewer      │
│      gets an isolated copy-on-write workspace via:                      │
│        FsSnapshotProvider::branch_from_snapshot()                       │
│      Fixes are merged after all reviewers complete.                     │
│                                                                         │
│  Each reviewer outputs JSON per the Shared Review Harness schema.       │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 4: Launch Supervisor Agent (via `ah acp`)                         │
│                                                                         │
│  The supervisor:                                                        │
│    1. Merges fixes from review agents (resolving conflicts)             │
│    2. Runs the project test suite to verify integrity                   │
│    3. Updates the status file to reflect progress                       │
│    4. Decides next action:                                              │
│       - CONTINUE_DEVELOPMENT → loop back to Step 1 (same milestone)     │
│       - NEW_REVIEW_ROUND → loop back to Step 3 (re-review merged code)  │
│       - DEVELOPMENT_COMPLETE → exit loop successfully                   │
│       - NOTIFY_MANAGEMENT → pause for human input                       │
│       - STOP_DEVELOPMENT → exit loop with failure                       │
└─────────────────────────────────────────────────────────────────────────┘
```

### Why ACP Instead of Simple Subprocess Execution?

The loop driver uses the [Agent Control Protocol (ACP)](ACP.md) for all agent interactions because:

1. **Verification and Correction**: The driver can send follow-up prompts when agents fail to deliver on their claims. For example:
   - Agent claims "all tests pass" but the loop driver runs verification and finds failures → send correction request with actual test output
   - Reviewer outputs malformed JSON → request schema-compliant output
   - Agent marks deliverable complete but verification criteria fail → request fixes

2. **Structured Communication**: ACP provides typed messages for tool calls, terminal commands, and completion signals—enabling reliable detection of agent state and verification of claims.

3. **Unified Infrastructure**: The same `ah acp` command and ACP client infrastructure handles all agent types (implementation, review, supervisor), simplifying the loop driver implementation.

### Workspace Isolation for Parallel Reviews

When `[code_review] parallel = true`, reviewers need isolated workspaces so they can make changes without interfering with each other. The loop driver handles this by:

1. **Creating a base snapshot** before launching reviewers (calling internal snapshot functions)
2. **Launching reviewer sessions via ACP** - using `_ah/branch_create` to spawn sessions that branch from the snapshot

Since the loop driver is part of the same binary, it calls internal functions directly rather than spawning external processes.

**v1 (Sequential)**: Uses existing `AcpAgentSession` infrastructure:

```rust
// Launch reviewer sessions sequentially using AcpAgentSession
for reviewer in selected_reviewers {
    let config = AcpSessionConfig {
        agent_command: reviewer.agent_command(),
        workspace_dir: Some(workspace_path.clone()),
        initial_prompt: Some(reviewer.prompt.clone()),
        ..Default::default()
    };
    let mut session = AcpAgentSession::new(session_id, config)?;
    session.start().await?;

    // Wait for reviewer to complete, collect JSON output
    let result = wait_for_completion(&mut session).await?;
    reviewer_results.push(parse_reviewer_output(result)?);
}
```

**Future (Parallel with branching)**: Uses ACP extension methods once implemented:

```rust
// Create base snapshot (internal function call)
let snapshot = ah_snapshot_service::take_snapshot(SnapshotRequest {
    workspace: &workspace_path,
    label: Some("pre-review-m3".into()),
    ..Default::default()
}).await?;

// Launch reviewer sessions via _ah/branch_create (see ACP.extensions.md)
for reviewer in selected_reviewers {
    let response = acp_client.request("_ah/branch_create", json!({
        "sessionId": impl_session_id,
        "from": { "snapshotId": snapshot.id },
        "branch": {
            "name": format!("review-{}", reviewer.name),
            "prompt": reviewer.prompt,
            "agents": [{ "type": reviewer.agent_type }],
            "agentStartOptions": { "workingCopy": "worktree" }
        }
    })).await?;
    // response.newSessions contains the ACP session IDs
}
```

The `_ah/branch_create` method (documented in [ACP.extensions.md](../ACP.extensions.md)) handles workspace branching and session creation. Each reviewer works in their own branch, and their changes are merged after completion.

Without CoW filesystem support (AgentFS, ZFS, Btrfs), reviews fall back to sequential execution in the shared workspace.

## Agent Anti-Halting

Anti-halting is a set of localized measures that allow the task implementation agent (and others) to reach completion without halting. The loop driver (not the supervisor agent) applies these measures transparently to all agent sessions. See [Agent Anti-Halting](Agent-Anti-Halting.md).

## Implementation Agent (Step 1)

The implementation agent is the primary coding agent that executes milestone work. See [Implementation-Agent.md](Implementation-Agent.md) for the full prompt specification.

The implementation agent is launched with a prompt instructing it to:

1. Read the status file and understand the current milestone goals
2. Implement the required deliverables
3. Update deliverable checkboxes as work is completed
4. Run verification criteria to confirm correctness
5. Signal completion by updating the milestone status

### Completion Detection

The loop driver monitors the ACP session for completion signals:

1. **Explicit Signal**: Agent updates milestone status to "completed" in the status file
2. **Session End**: Agent terminates normally (exit code 0)
3. **Implicit Idle**: Agent produces no tool calls for a configured duration (with anti-halting measures having been attempted)

Upon detecting completion, the loop driver proceeds to Step 2 (Coordinator).

## Supervisor Agent (Step 4)

The Supervisor Agent is invoked after all review agents complete. It is **stateless**—each invocation is a fresh session that analyzes the current state and makes a decision.

### Role and Responsibilities

The Supervisor Agent's lifecycle is:

1. **Analyze Context**: It examines:
   - Original changeset from the implementation agent
   - Diffs and JSON reports from Code Review Agents
   - Patches generated by reviewers (files to merge)
   - Current `.status.org` file
2. **Merge Fixes**: Apply reviewer patches, resolving conflicts if multiple reviewers modified the same files
3. **Verify Integrity**: Run the project's full test suite to ensure merged changes don't break the build
4. **Update Status**: Reflect progress in the `.status.org` file
5. **Decide Next Step**:
   - **Continue Current Milestone**: If work is incomplete or needs more iteration
   - **Next Milestone**: If all verification criteria are met
   - **New Review Round**: If merged changes are substantial and need re-verification
   - **Notify Management**: If human input is needed
   - **Stop Development**: If insurmountable blockers are encountered
6. **Terminate**: The supervisor session ends. The loop driver reads its decision and proceeds accordingly.

### Coordinator Review Agent (Step 2)

The coordinator review agent is the first agent launched after the implementation agent completes. Its dual responsibility is to:

1. **Detect abandonment**: Determine if the implementation agent deviated from the plan due to technical blockers (in which case, research intervention is needed)
2. **Select reviewers**: If no abandonment, decide which specialized review agents should examine the changes

This two-in-one design avoids launching expensive review loops when the implementation work needs research intervention first.

### Coordinator Prompt

```text
Your role is Senior Engineering Manager

# CONTEXT

## Initiative Description and Status
${baseline_status_file_content}

## Code Changes for Review (Diff Summary)
${diff_summary}

## Agent Execution Logs
${agent_logs}

# TASK
The above logs and code changes were produced by an AI coding agent (e.g., Claude Code, Codex) working on the cited initiative with the cited status as a starting point.

Analyze the logs and code changes against the initiative description and status. Determine if the implementation agent has DEVIATED from the plan due to a blocking technical challenge.

CRITERIA for ABANDONMENT:
1. The agent is looping on the same error or issue.
2. The agent has explicitly noted a blocker in its logs (e.g., "cannot implement X because...").
3. The agent has explicitly described the milestone goal as too difficult and complicated and has opted for an alternative simpler solution that doesn't meet the milestone goals.
4. The current code drift is unrelated to the milestone goals (tangential refactoring).

If ABANDONMENT is detected, produce a STANDALONE RESEARCH BRIEF for an external expert:
- Describe the specific technical context (files, lines, APIs involved). Be mindful that the external expert won't have access to our codebase, so make sure to provide enough context for understanding the problem.
- Explain *why* the implementation agent failed (the gap between intent and reality).
- Formulate 2-3 precise research questions that, if answered, would unblock development.
- Do NOT include generic instructions like "search the web". Focus on the *problem*.

Pass the research brief as stdin to the `ah agent ask-expert` command. The command will return the expert feedback on stdout.

Branching points in the log represent moments in time where we have taken a complete file system and memory state snapshot of the AI coding agent, allowing us to fork the coding session at that point in time. Pick the best branching point ID from the agent logs to deliver the helpful feedback from the expert, so the coding agent can resume work from the point in time just before deviating from the plan.

If ABANDONMENT is not detected, your task is to decide which of the following code review specialists should perform review of the code changes:

{code_review_agent_names_and_descriptions}

To complete your task, you must create a JSON file `/tmp/task_output.json` with one of the following outcomes:

{
    "outcome": "deliver-expert-help",
    "branch_point_id": "<BRANCH_POINT_ID>",
    "expert_feedback": "<EXPERT_FEEDBACK>"
}

or

{
    "outcome": "request-reviews",
    "reviewers": ["<CODE_REVIEWER_NAME>", ...]
}
```

**Variables:**

- `${baseline_status_file_content}`: Full content of the long-horizon task `.status.org`, as it existed at the beginning of the coding session of the implementation agent (before the code changes).
- `${agent_logs}`: Full session transcript from the implementation agent session, interleaved with branching point IDs.
- `${diff_summary}`: A compressed summary of file changes made in the current session.
- `${code_review_agent_names_and_descriptions}`: A list of code review agents and their descriptions. The list combines the standard code review agents shipped with Agent Harbor with any custom code review agents specified in the repository configuration. This list includes only code review agents that don't use the `always` trigger and the description provides the conditions under which the code review agent should be selected.

If abandonment is detected:

1. **Research Agent** is launched (with web search access).
2. It investigates the technical challenge.
3. It creates a **forked session** (`ah agent start --from-snapshot <SNAPSHOT_ID>`) from the "best moment" (the branch point) where the implementation agent took a wrong turn.
4. It injects targeted, helpful instructions to unstuck the agent.

### Coordinator Decision Flow (Step 2)

The Coordinator examines the implementation agent's work and decides the next action:

```mermaid
flowchart TD
    start[Coordinator Launch] --> analyze[Analyze Changes & Logs]
    analyze --> abandonment{Abandonment Detected?}

    abandonment -->|Yes| research[Output: deliver-expert-help]
    research --> done_coord[Coordinator Done]

    abandonment -->|No| select[Select Reviewers]
    select --> output[Output: request-reviews]
    output --> done_coord
```

### Supervisor Decision Flow (Step 4)

The Supervisor merges reviewer fixes and decides how to proceed:

```mermaid
flowchart TD
    start[Supervisor Launch] --> merge[Merge Reviewer Fixes]
    merge --> test[Run Test Suite]
    test --> pass{Tests Pass?}

    pass -->|No| fix[Fix or Revert]
    fix --> test

    pass -->|Yes| update[Update Status File]
    update --> decision{Decision?}

    decision -->|Continue Milestone| continue[CONTINUE_DEVELOPMENT]
    decision -->|Next Milestone| next[CONTINUE_DEVELOPMENT]
    decision -->|Re-Review| review[NEW_REVIEW_ROUND]
    decision -->|All Done| complete[DEVELOPMENT_COMPLETE]
    decision -->|Need Help| notify[NOTIFY_MANAGEMENT]
    decision -->|Fatal| stop[STOP_DEVELOPMENT]

    continue --> done_sup[Supervisor Done]
    next --> done_sup
    review --> done_sup
    complete --> done_sup
    notify --> done_sup
    stop --> done_sup
```

### Status File Integration

The loop driver orchestrates work through **status files** (`.status.org`) that track implementation progress. See [Status-Files.md](Status-Files.md) for the complete specification.

#### Implementation Agent Responsibility

Implementation agents are responsible for keeping status files up to date. The loop driver monitors these updates to detect completion and progress.

### Supervisor Prompts

The supervisor uses structured prompts to analyze situations:

# Supervisor Prompt (Team Lead)

```text
You are the **Software Development Team Lead**.

Your objective is to **drive the project forward** by accepting/refining work, incorporating management feedback, and maintaining the development plan (`${status_file_path}`).

# CONTEXT

## Project Status (${status_file_path})
${current_status_file_content}

## Baseline Status (${status_file_path} snapshot)
${baseline_status_file_content}

## Implementation Changes (Diff Summary)
${diff_summary}

## Reviewer Outputs
The reviewers have analyzed the code. For each reviewer, you will see their feedback and any patch they generated.
${reviewer_outputs}
(Format: `Agent Name`: `[Feedback]` -> `[Patch Path]`)

## Feedback from Higher Management
${management_feedback}
(Feedback provided by the user)

# YOUR TASK AND RESPONSIBILITIES

1. **Review & Merge**:
   - Analyze the reviewer reports and their proposed patches.
   - You may use tools (including web search) to verify claims or check best practices if a reviewer's comment is ambiguous.
   - **Apply the patches** that improve quality/correctness. You are the final gatekeeper.
   - **Previous Work**: Some of the patches may already be applied. Distinct check before applying.

2. **Verify Integrity (CRITICAL)**:
   - After merging patches, you **MUST run the project's full test suite**.
   - Do not rely on previous results; the detailed interaction of patches might break the build.
   - If tests fail, you must fix the issues (by editing code or reverting the bad patch) before proceeding.

3. **Update Plan**:
   - Update `${status_file_path}` to reflect verified progress.
   - Based on management feedback, you may need to add new outstanding tasks, revisit completed milestones, or define entirely new deliverables and verification goals.

4. **Decide Next Step**:
   - If you merged significant changes, use `NEW_REVIEW_ROUND` to let the reviewers double-check the integrated result.
   - Otherwise, proceed with the lifecycle.

# DECISION MATRIX

- **NEW_REVIEW_ROUND**:
  - Significant code was merged (patches applied).
  - You want reviewers to re-validate the *integrated* state to ensure no regressions.

- **CONTINUE_DEVELOPMENT**:
  - Verification passed.
  - Plan is clear.
  - Proceed to next milestone or continue current one.

- **DEVELOPMENT_COMPLETE**:
  - All goals in `.status.org` are marked as completed.
  - No blocking issues remain.

- **NOTIFY_MANAGEMENT**:
  - Significant issues exist that make following the plan difficult.
  - You need to raise a flag asynchronously.

- **STOP_DEVELOPMENT**:
  - Unsurmountable technical blocks.
  - Clear contradictions in specifications that prevent any valid progress.
  - Safety/Security failures that cannot be fixed.

# OUTPUT FORMAT (JSON)

Produce a JSON object in `/tmp/supervisor_decision.json`.


{
  "decision": "CONTINUE_DEVELOPMENT | NEW_REVIEW_ROUND | DEVELOPMENT_COMPLETE | NOTIFY_MANAGEMENT | STOP_DEVELOPMENT",
  "reasoning": "Explanation of the decision",
  "notification_message": "Message to management (required if NOTIFY or STOP)",
  "status_file_updated": true
}
```

**Variables:**

- `${status_file_path}`: The absolute path to the status file (usually ending in `.status.org`).
- `${current_status_file_content}`: Current content of the status file (includes recent agent edits).
- `${baseline_status_file_content}`: Content of `.status.org` before the current run.
- `${diff_summary}`: Concise summary of code changes this session.
- `${reviewer_outputs}`: Consolidated list of reviewer name, json output, and path to the generated patch file (if any).
- `${management_feedback}`: A list of messages/interventions from the user.

## Automated Code Review (Step 3)

After the Coordinator (Step 2) determines which reviewers are needed, the loop driver launches those review agents. Each agent focuses on a specific quality aspect. Crucially, following the **"Fix, Don't Just Complain"** philosophy, reviewers are expected to **confirm findings** (e.g., by creating a reproduction test case) and **implement fixes** directly in their workspace. They report back with the specific improvements made.

### Sequential vs Parallel Execution

The loop driver supports two execution modes for review agents:

**Sequential Mode** (`[code_review] parallel = false`):

- Reviewers run one at a time in the main workspace
- Each reviewer sees fixes applied by previous reviewers
- Simpler to implement, no workspace isolation required
- Slower overall execution time

**Parallel Mode** (`[code_review] parallel = true`):

- Requires [FS Snapshot](FS-Snapshots/FS-Snapshots-Overview.md) support (AgentFS, ZFS, or Btrfs)
- Each reviewer gets an isolated copy-on-write workspace branch
- Reviewers run concurrently, reducing wall-clock time
- Fixes must be merged after all reviewers complete (potential conflicts)
- Falls back to sequential if CoW filesystem unavailable

### Execution & Verification Loop

The system "drives" the code review agents via the **Agent Control Protocol (ACP)**. This ensures reliable, structured output that can be mechanically aggregated.

1. **Launch**: The system acts as an ACP client, starting a new session with the reviewing agent. It sends the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) prompt, injecting a target path for the output file (e.g., `${output_file} = /tmp/ah_review_result.json`).
2. **Verification Loop**:
   - **On Turn End**: The system waits for the agent to signal completion (or pause for input).
   - **Check Output**: The system inspects `${output_file}` in the agent's workspace.
   - **Validate Schema**: The content is parsed against the stricter JSON schema defined in the harness.
   - **Done (Pass)**: If the file exists and is valid JSON, the agent is terminated, and the result is accepted.
   - **Nudge (Fail)**: If the file is missing or invalid, the system sends an automated follow-up user message via ACP:
     > "System Error: The output file `${output_file}` was not found or contains invalid JSON. Please ensure you write the final report to this file matching the required schema. Errors: <ValidationErrors>"
   - **Retry**: The agent is given another turn to correct the output. This repeats up to a configured limit (e.g., 3 retries) before the review is marked as "failed" (infrastructure failure).

Full prompt specifications and design rationale are documented in the [Code-Review-Agents](Code-Review-Agents/Code-Review-Agents-Overview.md) directory. All review agents use the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) which establishes output schema, evidence requirements, and safety guardrails.

### Team Lead Verification

While the Team Lead orchestrates the process, the system enforces a final integrity check:

- **Decision Verification**: The system verifies the JSON output in `/tmp/supervisor_decision.json`.
- **State Enforcement**: If the Team Lead applied any patches (or modified code), the system **runs the full project test suite**.
  - **On Failure**: The system "nudges" the Team Lead (via ACP) to fix the broken build, providing test logs. It allows a limited number of retries before fully restarting the team lead session.
  - **On Success**: The decision is accepted and executed.

### Review Agent Types

| Agent                                                                           | Focus                        | Blocking    | Prompt Specification                                                   |
| ------------------------------------------------------------------------------- | ---------------------------- | ----------- | ---------------------------------------------------------------------- |
| [Goal Adherence](Code-Review-Agents/Goal-Adherence-Reviewer.md)                 | Milestone requirements match | Yes         | Verify deliverables are actually met, catch "demo shortcuts"           |
| [Test Integrity](Code-Review-Agents/Test-Integrity-Reviewer.md)                 | Anti-cheating                | Yes         | Detect weakened assertions, stubbed tests, CI gaming                   |
| [Security](Code-Review-Agents/Security-Reviewer.md)                             | Vulnerabilities              | Yes         | OWASP Top 10, injection, auth bypass, crypto misuse                    |
| [Dependency Hygiene](Code-Review-Agents/Dependency-Hygiene-Reviewer.md)         | Supply chain                 | Warn        | Version drift, package hallucinations, risky installs                  |
| [Architecture & Layering](Code-Review-Agents/Architecture-Layering-Reviewer.md) | Module boundaries            | Warn        | Layering violations, cycles, cross-platform leaks                      |
| [Duplication & DRY](Code-Review-Agents/Duplication-DRY-Reviewer.md)             | Code clones                  | Warn        | Repeated logic, clone-and-tweak patterns                               |
| [Performance](Code-Review-Agents/Performance-Reviewer.md)                       | Algorithms                   | Conditional | Asymptotic regressions, unbounded growth (blocking only with evidence) |
| [Concurrency](Code-Review-Agents/Concurrency-Reviewer.md)                       | Threading                    | Warn        | Deadlocks, races, unnecessary complexity                               |
| [Idioms & Conventions](Code-Review-Agents/Idioms-Conventions-Reviewer.md)       | Best practices               | No          | Project style, ecosystem patterns                                      |
| [Compatibility Policy](Code-Review-Agents/Compatibility-Policy-Reviewer.md)     | Breaking changes             | Warn        | Unnecessary compat layers, undocumented breaks                         |
| [Corner Cases](Code-Review-Agents/Corner-Cases-Reviewer.md)                     | Real-world assumptions       | Warn        | Time, filesystem, network, encoding assumptions                        |
| [Accessibility](Code-Review-Agents/Accessibility-Reviewer.md)                   | UI/TUI a11y                  | Warn        | Keyboard nav, screen reader, visual accessibility                      |

### Review Agent Configuration

```yaml
review_agents:
  # Blocking reviews - must pass for milestone to advance
  - name: goal_adherence
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Goal-Adherence-Reviewer.md
    trigger: 'always'

  - name: test_integrity
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Test-Integrity-Reviewer.md
    trigger: 'always'

  - name: security
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Security-Reviewer.md
    trigger: 'always'

  # Warning reviews - should be addressed but don't block
  - name: dependency_hygiene
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Dependency-Hygiene-Reviewer.md
    trigger: 'always'

  - name: architecture
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Architecture-Layering-Reviewer.md
    trigger: 'always'

  - name: duplication
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Duplication-DRY-Reviewer.md
    trigger: 'always'

  # Conditional blocking - depends on evidence
  - name: performance
    model: haiku
    blocking: conditional # Only blocks for unbounded growth or clear O(n²)
    prompt_file: Code-Review-Agents/Performance-Reviewer.md
    trigger: 'always'

  - name: concurrency
    model: sonnet # Use stronger model for concurrency
    blocking: false
    prompt_file: Code-Review-Agents/Concurrency-Reviewer.md
    trigger: 'always'

  # Non-blocking suggestions
  - name: idioms
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Idioms-Conventions-Reviewer.md
    trigger: 'always'

  - name: compatibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Compatibility-Policy-Reviewer.md
    trigger: 'always'

  - name: corner_cases
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Corner-Cases-Reviewer.md
    trigger: 'always'

  - name: accessibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Accessibility-Reviewer.md
    trigger:
      paths: ['**/*.tsx', '**/*.html', '**/*.css', '**/tui/**/*.rs']
```

### Anti-Halting Commands

```
ah diagnose <PID>

DESCRIPTION
  Analyze a potentially stuck process and generate diagnostic report.

OPTIONS
  --timeout <DUR>              Analysis timeout (default: 30s)
  --output <FILE>              Write report to file
  --json                       Output as JSON
  --include-children           Include child process analysis
```

### Background Process Commands

Commands for interacting with processes that have been moved to the background
due to waiting for user input.

```
ah agent pty-snapshot <COMMAND_ID>

DESCRIPTION
  Display the current PTY state of a backgrounded process. Shows what the
  process would display if it were in the foreground.

OPTIONS
  --json                       Output as JSON with cursor position and attributes
  --rows <N>                   Number of rows to display (default: 24)
  --cols <N>                   Number of columns (default: 80)
```

```
ah agent send-keys <COMMAND_ID> [KEYS]

DESCRIPTION
  Send keystrokes to a backgrounded process's PTY.

OPTIONS
  --enter                      Append Enter key after KEYS
  --ctrl-c                     Send Ctrl+C (SIGINT)
  --ctrl-d                     Send Ctrl+D (EOF)
  --ctrl-z                     Send Ctrl+Z (SIGTSTP)
  --escape                     Send Escape key
  --tab                        Send Tab key

EXAMPLES
  ah agent send-keys cmd-456 "y"          # Send 'y'
  ah agent send-keys cmd-456 "y" --enter  # Send 'y' followed by Enter
  ah agent send-keys cmd-456 --ctrl-c     # Send Ctrl+C to interrupt
  ah agent send-keys cmd-456 --enter      # Just send Enter
```

```
ah agent kill <COMMAND_ID>

DESCRIPTION
  Terminate a backgrounded process immediately.
```

```
ah agent list-background

DESCRIPTION
  List all currently backgrounded processes with their command IDs,
  original commands, and time remaining before auto-termination.

OPTIONS
  --json                       Output as JSON
```

## Configuration

### Full Configuration Schema

```toml
# ah.toml - Long-horizon task execution configuration

[supervisor]
# Enable supervisor agent orchestration
enabled = true

# Model to use for supervisor decisions
model = "sonnet"

# Automatically advance milestones when verification passes
auto_advance = true

# Maximum revision attempts before escalation
max_revisions = 3

# Time before escalating to human
escalation_timeout = "4h"

# Minimum time between supervisor check-ins
check_interval = "5m"

[supervisor.implementation]
# Default agent for implementation work
default_agent = "claude-code"

# Model override for implementation agent
model = "sonnet"

# Maximum session duration before supervisor intervention
max_session_duration = "2h"

[anti_halting]
# Enable anti-halting detection
enabled = true

# Patterns indicating interactive prompts (used for classification)
interactive_patterns = [
  "\\[y/n\\]",
  "\\[Y/n\\]",
  "password:",
  "Password:",
  "passphrase:",
  "Press .* to continue",
  "Are you sure",
  "Enter to continue",
]

[anti_halting.timeouts]
# Base timeout when no progress signals detected
base_timeout = "5m"

# Maximum timeout extension when progress is detected
max_extended_timeout = "30m"

# How much to extend deadline when progress detected
extension_increment = "60s"

# Progress score threshold for extending timeout (0.0-1.0)
progress_threshold = 0.3

# Progress score below which to diagnose early (0.0-1.0)
stuck_threshold = 0.1

# Minimum runtime before checking for stuck state (avoids startup false positives)
min_runtime_before_stuck_check = "30s"

# EWMA smoothing factor (0.0-1.0, higher = more responsive to recent samples)
ewma_alpha = 0.3

# Sample interval for progress signals
sample_interval = "500ms"

# Number of stack samples required for stable-stack detection
stable_stack_samples = 3

[anti_halting.diagnostic_agent]
# Enable diagnostic agent for complex/ambiguous cases
enabled = true
model = "haiku"
timeout = "30s"
# Confidence threshold below which to invoke diagnostic agent
confidence_threshold = 0.7

[code_review]
# Enable automated code review at milestone completion
enabled = true

# Review agents to launch
agents = ["goal_verification", "security_review", "code_quality", "performance_review", "idiom_review"]

# Run review agents in parallel
parallel = true

# Timeout for individual review agent
review_timeout = "10m"

# Verdicts that block milestone advancement
blocking_verdicts = ["fail"]

[code_review.models]
# Model assignments for review agents
goal_verification = "sonnet"
security_review = "sonnet"
code_quality = "haiku"
performance_review = "haiku"
idiom_review = "haiku"

[research]
# Enable research integration
enabled = true

# Trigger research after N failed revision attempts
trigger_after_revisions = 2

# Model for research agent (problem statement preparation)
agent_model = "sonnet"

# External research targets
external_targets = ["web_search", "chatgpt_deep_research"]

# Browser profile for external AI research
browser_profile = "research-agent"

# Maximum research duration
timeout = "30m"
```

## Integration with Existing Components

### Command Execution Tracing

The anti-halting system builds on [Command Execution Tracing](Command-Execution-Tracing.md):

- Process tree visibility from the command trace shim provides the basis for stuck process detection.
- `CommandStart` and `CommandChunk` events enable output pattern analysis.
- The same IPC infrastructure carries diagnostic requests and responses.

### Agent Time-Travel

Research injection leverages [Agent Time-Travel](Agent-Time-Travel.md):

- `SessionMoment` events mark logical boundaries for research injection.
- `FsSnapshot` restoration ensures the workspace matches the injection point.
- `SessionBranch` creation enables non-destructive exploration with research findings.

### Browser Automation

External research uses [Browser Automation](Browser-Automation/README.md):

- Agent Browser Profiles provide persistent authentication state.
- Playwright automation navigates research platforms.
- Response extraction handles dynamic content.

## Example: Executing a Status.org Plan

The following example demonstrates end-to-end long-horizon execution:

```bash
# Start the long-horizon execution loop on a development plan
ah long-horizon run specs/Public/MVP.status.org

# Or with explicit configuration
ah long-horizon run specs/Public/MVP.status.org \
  --impl-agent claude-code \
  --review-mode parallel \
  --max-retries 3
```

The `ah long-horizon run` command:

1. Parses the status file to determine the current milestone
2. Starts the execution loop (Steps 1-4 as described above)
3. Launches agents via `ah acp` sessions
4. Continues until all milestones complete, human intervention is requested, or a fatal error occurs

### Version 1 Limitations

The initial implementation (v1) has the following limitations:

- **No Research Agent**: The coordinator will detect abandonment but cannot invoke external research. Instead, it will flag the situation for human intervention.
- **Sequential Reviews Only**: Parallel review execution requires AgentFS integration, which may not be available in v1.
- **Single Implementation Agent**: Multi-agent collaboration on parallel sub-tasks is planned for future versions.

## Security Considerations

- **Research agent isolation**: External research queries are sanitized to avoid leaking sensitive code.
- **Review agent sandboxing**: Review agents work in their own AgentFS branch (an isolated writable workspace).
- **Credential protection**: Research browser profiles use isolated credential stores.
- **Audit logging**: All supervisor decisions and interventions are logged for compliance.

## Performance Considerations

- **Parallel reviews**: Review agents run concurrently to minimize milestone boundary latency.
- **Incremental verification**: Only run changed test suites when possible.
- **Research caching**: Cache external research results to avoid redundant queries.
- **FsSnapshot efficiency**: Use CoW providers (ZFS/Btrfs/AgentFS) for fast session forking.

## Future Work

- **Learning from history**: Train models on successful milestone completions to improve supervisor decisions.
- **Multi-agent collaboration**: Allow multiple implementation agents to work on parallel sub-tasks.
- **Continuous research monitoring**: Background research on trending issues affecting the codebase.
- **Custom review agents**: User-defined review agents for domain-specific quality criteria.
- **Integration with issue trackers**: Automatically create/update issues based on review findings.

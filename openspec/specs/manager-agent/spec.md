# manager-agent Specification

## Purpose

Coordinate long-horizon task execution at the workspace level by reconstructing
context from external state, selecting strategy, routing work, and handling
user-facing notifications and feedback.

Deeper background lives in:

- `specs/Public/Manager-Agent.md`
- `specs/Public/Long-Horizon-Task-Execution.md`
- `specs/Public/Agent-Memory.md`
- `specs/Public/Semantic-Index.md`

## Requirements

### Requirement: Stateless session reconstruction

The Manager Agent SHALL reconstruct context from external state on every
invocation rather than relying on long-lived in-memory state.

#### Scenario: Rebuild manager context

- GIVEN a workspace has Agent Memory, Semantic Index data, and pending feedback
- WHEN the Manager Agent is invoked for a new task, feedback event, or heartbeat
- THEN it loads the relevant memory and search results for that workspace
- AND it continues from external state rather than process-local session memory

### Requirement: Workspace-scoped manager role

The system SHALL treat manager orchestration as workspace-scoped.

#### Scenario: Separate manager scope by workspace

- GIVEN two workspaces are configured on the same server
- WHEN manager logic runs for one workspace
- THEN it uses that workspace's memory, channel registrations, and task context
- AND it does not mix state with the other workspace

### Requirement: Strategy selection and task routing

The Manager Agent SHALL analyze incoming work and assemble context before
routing implementation.

#### Scenario: Build implementation context

- GIVEN a new task prompt arrives
- WHEN the Manager Agent processes the task
- THEN it queries the semantic index for relevant specs and docs
- AND it recalls relevant memory and preferences
- AND it uses that context to select strategy and route the work

### Requirement: Heartbeat-driven oversight

The Manager Agent SHALL support proactive oversight of ongoing work through
heartbeat-style invocations.

#### Scenario: Proactive check-in

- GIVEN tasks are active in a workspace
- WHEN a heartbeat trigger fires
- THEN the Manager Agent evaluates active progress, failures, and pending feedback
- AND it decides whether to notify, remind, retry, escalate, or do nothing

### Requirement: Channel-mediated user interaction

The Manager Agent SHALL use communication channels for notifications and for
receiving user responses to feedback requests.

#### Scenario: Channel feedback round-trip

- GIVEN the Manager Agent sends a feedback request through a channel
- WHEN the user responds through that channel
- THEN the response is stored through the feedback mechanism
- AND a subsequent manager or task session can consume that response

### Requirement: Non-daemon manager lifecycle

The Manager Agent SHALL remain stateless per session and SHALL NOT require a
permanent daemon process to preserve continuity.

#### Scenario: Manager process exits

- GIVEN the Manager Agent finishes its current invocation
- WHEN the process exits
- THEN continuity is preserved through external state
- AND future manager invocations can reconstruct the required context

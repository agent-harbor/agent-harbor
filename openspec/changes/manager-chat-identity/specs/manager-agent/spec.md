## ADDED Requirements

### Requirement: Conversational manager identity

The system SHALL expose a stable Manager conversation identity for each
workspace on each supported inbound channel.

#### Scenario: Start a manager conversation

- GIVEN a workspace has a configured inbound channel
- WHEN a user sends a message to that channel for the workspace
- THEN the message is associated with the workspace's Manager conversation
  identity
- AND the user does not need to create or reference a task first

### Requirement: Manager-first inbound routing

Supported inbound channel messages SHALL be interpreted by the Manager before
the system creates a new task or routes a prompt to an implementation session.

#### Scenario: Interpret a follow-up message

- GIVEN a conversation already has an active task
- WHEN the user sends a follow-up message such as "is it done?" or "continue"
- THEN the Manager decides whether the message is a direct question, a feedback
  response, a task continuation, or a request for new work
- AND the system does not automatically create a new task before that decision

### Requirement: Direct manager responses

The Manager SHALL be able to answer orchestration-level questions directly from
authoritative system state.

#### Scenario: Ask for task status

- GIVEN a manager conversation is tracking an active task
- WHEN the user asks "is it done?"
- THEN the Manager reads task and session state
- AND it replies in the same conversation without creating a new task

### Requirement: Active task continuation from conversation state

The Manager SHALL be able to continue the currently active task from the same
conversation when the user's message is a follow-up instruction.

#### Scenario: Continue active work

- GIVEN a manager conversation has an active task with prompt-capable execution
- WHEN the user sends a follow-up instruction
- THEN the Manager routes that instruction to the active task
- AND the conversation remains bound to that task unless the Manager explicitly
  changes the binding

## MODIFIED Requirements

### Requirement: Stateless session reconstruction

The Manager Agent SHALL reconstruct context from external state on every
invocation rather than relying on long-lived in-memory state, including the
conversation state needed to preserve a persistent-feeling manager chat.

#### Scenario: Rebuild manager context

- GIVEN a workspace has Agent Memory, Semantic Index data, pending feedback,
  and persisted manager conversation state
- WHEN the Manager Agent is invoked for a new task, channel message, feedback
  event, or heartbeat
- THEN it loads the relevant memory, search results, and conversation linkage
  for that workspace
- AND it continues from external state rather than process-local session memory

### Requirement: Channel-mediated user interaction

The Manager Agent SHALL use communication channels as conversational manager
surfaces for notifications and inbound user interaction, not just as one-way
notification sinks.

#### Scenario: Reply through the manager conversation

- GIVEN a user is talking to the workspace Manager through a supported channel
- WHEN the Manager needs to acknowledge work, ask for clarification, request
  feedback, or summarize task completion
- THEN it sends those replies in the same channel conversation or thread when
  the channel supports it
- AND the user can continue interacting through that same conversation surface

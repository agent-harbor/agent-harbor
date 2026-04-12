## ADDED Requirements

### Requirement: Manager-targeted inbound routing

Channels that support inbound user input SHALL be able to route messages to the
workspace Manager conversation before task-specific routing is chosen.

#### Scenario: Inbound Telegram message reaches manager

- GIVEN Telegram is registered as a workspace communication channel
- WHEN the user sends a message to the workspace's Telegram conversation
- THEN the system delivers that message to the Manager conversation handler
- AND the handler decides whether to answer directly, continue a task, or create
  new work

### Requirement: Conversation linkage persistence

The system SHALL persist enough conversation metadata to keep manager replies,
feedback prompts, and task updates grouped for the user where the channel
supports grouping.

#### Scenario: Preserve one thread for related work

- GIVEN a channel supports conversation or thread metadata
- WHEN the Manager creates a task and later sends feedback prompts and
  completion updates
- THEN the system preserves the relevant conversation or thread linkage
- AND the user experiences those messages as part of the same conversation

## MODIFIED Requirements

### Requirement: Bidirectional feedback transport

Channels that support inbound user input SHALL feed those responses back into
Agent Harbor's manager and feedback flow, allowing the Manager to interpret the
reply before deciding whether it answers pending feedback, clarifies intent, or
continues active work.

#### Scenario: Receive channel reply while feedback is pending

- GIVEN a feedback request has been delivered through a bidirectional channel
- WHEN the user replies through that channel
- THEN the reply is captured by the channel implementation
- AND the Manager evaluates whether the reply should satisfy the pending
  feedback request
- AND, when it does, the response is stored through the feedback API

### Requirement: Thread-aware conversations where supported

Channels that support threading SHALL preserve a stable manager conversation
context for manager replies, feedback requests, follow-up routing confirmations,
and completion summaries whenever possible.

#### Scenario: Keep manager and task updates together

- GIVEN a threaded channel is in use
- WHEN the Manager acknowledges a task, requests feedback, or reports
  completion
- THEN the system uses the existing conversation or thread context when
  available
- AND related manager and task messages remain grouped for the user

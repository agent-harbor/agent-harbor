# communication-channels Specification

## Purpose

Provide a unified routing and delivery layer for user-facing Agent Harbor
messages across CLI, WebUI, REST integrations, and external channels such as
Slack or Telegram.

Deeper background lives in:

- `specs/Public/Communication-Channels.md`
- `specs/Public/Manager-Agent.md`
- `specs/Public/Long-Horizon-Task-Execution.md`

## Requirements

### Requirement: Workspace-scoped channel registration

Communication channels SHALL be registered and managed per workspace.

#### Scenario: Register a workspace channel

- GIVEN a user registers a channel for a workspace
- WHEN the registration is saved
- THEN the channel configuration is stored under that workspace scope
- AND other workspaces do not implicitly inherit the registration

### Requirement: Routed delivery by urgency and category

The system SHALL route outgoing messages based on message category, urgency, and
user channel preferences.

#### Scenario: Deliver a feedback request

- GIVEN a message is categorized as a feedback request
- WHEN the channel router evaluates routing rules
- THEN it chooses the preferred available channel or fallback
- AND it adapts the message to the destination channel's capabilities

### Requirement: Bidirectional feedback transport

Channels that support inbound user input SHALL feed those responses back into
Agent Harbor's feedback flow.

#### Scenario: Receive channel feedback

- GIVEN a feedback request has been delivered through a bidirectional channel
- WHEN the user replies through that channel
- THEN the reply is captured by the channel implementation
- AND the reply is stored through the feedback API for later consumption

### Requirement: Thread-aware conversations where supported

Channels that support threading SHALL preserve conversation linkage for related
messages whenever possible.

#### Scenario: Keep related feedback in one thread

- GIVEN a threaded channel is in use
- WHEN a follow-up feedback request or completion message is sent
- THEN the system uses the existing conversation or thread context when available
- AND related messages remain grouped for the user

### Requirement: No raw session-stream requirement

Communication Channels SHALL support notifications and feedback without
requiring raw stdout or full session-event streaming in every channel.

#### Scenario: Notification-only channel

- GIVEN a channel supports message delivery but not rich live session streaming
- WHEN Agent Harbor sends progress, feedback, or completion updates
- THEN the channel still participates in user interaction
- AND lack of raw session streaming does not make the channel invalid

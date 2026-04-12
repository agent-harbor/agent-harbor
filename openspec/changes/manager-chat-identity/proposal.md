# manager-chat-identity

## Why

Agent Harbor's current Manager direction already points toward a workspace-scoped
assistant that reconstructs continuity from Semantic Index, Agent Memory, and
Communication Channels. However, the current behavior exposed through Telegram
and similar channels is still task-centric rather than manager-centric:

- the channel feels like a thin task launcher instead of a persistent manager
  identity
- follow-up messages may create a new task rather than being interpreted as part
  of the existing conversation
- status questions such as "is it done?" are not treated as manager questions
- feedback, direct answers, task creation, and task continuation do not share a
  single conversation model

The product gap is that the Manager does not yet behave like a conversational
workspace collaborator in the way users expect from tools such as OpenClaw.

## What Changes

This change introduces a workspace-scoped Manager conversation identity that:

- receives inbound messages from supported channels before a new task is created
- can answer simple manager-level questions directly
- can ask clarifying questions before task creation
- can create a new task when the user is starting new work
- can continue an existing task when the user is following up on active work
- can route replies to pending feedback without exposing internal routing to the
  user
- keeps the same channel conversation or thread for manager replies, feedback
  requests, and task completion updates

The Manager remains stateless per session. The "persistent chat" illusion comes
from reconstructing context from external state rather than from a forever-live
in-memory agent process.

## Scope

In scope:

- manager-first inbound routing for Telegram, Slack, CLI, and WebUI-capable
  conversations
- a manager conversation identity per workspace and per channel conversation
- direct manager responses for status, clarification, and routing outcomes
- persisted conversation linkage between manager, active task, feedback, and
  channel thread metadata
- explicit behavior for deciding whether an inbound message should:
  - receive a direct manager reply
  - answer pending feedback
  - continue an active task
  - create a new task
- task/session linkage strong enough for follow-up prompts to stay attached to
  the intended work

Out of scope:

- raw stdout or full event-stream mirroring into chat channels
- replacing implementation agents with the Manager
- forcing all channels to support the same rich UX
- a permanently running manager daemon that holds authoritative in-memory state

## User-Facing Outcome

After this change, a user should be able to treat a workspace's Manager as a
real conversational identity:

- "Create a task to refactor X"
- "Use Codex for this one"
- "Is it done?"
- "No, continue and also add tests"
- "Choose option 2"

All of those should happen in one conversation surface, with the Manager
deciding how to route each turn.

## Risks

- If conversation-to-task linkage is not specified precisely enough, follow-up turns will still
  spawn incorrect new tasks.
- If manager direct-response scope is too broad, the Manager may hallucinate
  rather than delegating or reading authoritative task state.
- If channel threading assumptions are too strict, some integrations will be
  degraded or impossible to support cleanly.

## Success Criteria

- A supported inbound channel can hold a stable manager conversation identity.
- "Is it done?" on an active task returns a direct manager answer instead of
  creating a new task.
- A follow-up instruction on an active task continues that task rather than
  spawning a new one.
- Pending feedback can be answered in the same conversation without the user
  needing to know feedback IDs or APIs.
- Completion and failure updates appear in the same conversation/thread context
  used to start the work.

# Design: manager-chat-identity

## Summary

The Manager should become a workspace-scoped conversational dispatcher with its
own identity, while remaining stateless per session. The long-lived piece is the
channel ingress process, not the Manager agent itself.

High-level split:

- channel ingress: long-lived transport adapter (Telegram polling, Slack events,
  CLI/WebUI inbound hook)
- manager session: short-lived ACP session invoked per inbound message or
  manager trigger
- task execution: existing Agent Harbor executor and loop-driver orchestration

This preserves the spec's non-daemon Manager model while giving users a stable
conversation surface.

## Current State

Today the system has several partial building blocks:

- Manager prompt enrichment exists for the Agent Harbor executor.
- Communication channels and feedback transport primitives exist.
- The Telegram bridge can create tasks and answer pending feedback.

But it does not yet model the channel as a true Manager conversation:

- inbound messages are not routed through a dedicated Manager decision point
- direct manager answers are effectively absent
- continuation of active work depends on task/session linkage that is currently
  too weak
- task creation, feedback response, and follow-up prompting do not share a
  first-class conversation model

## Target UX

One conversation, one manager identity, one workspace.

Examples:

1. User: "Create a task to update the auth flow."
   Manager: acknowledges, creates a task, and starts tracking it.

2. User: "Is it done?"
   Manager: answers from authoritative task/session state.

3. User: "No, continue and add tests."
   Manager: routes the turn into the active task rather than creating a new one.

4. Manager: "Task X needs input. Reply with yes or no."
   User: "yes"
   Manager: routes the reply to the pending feedback request.

The user should not need to understand task IDs, feedback IDs, or session IDs.

## Architecture

### 1. Manager Conversation State

Introduce persisted workspace conversation state, conceptually:

```text
ManagerConversationState
- workspace_id / workspace_path
- channel_type
- conversation_id
- thread_id
- active_task_id (optional)
- routing_mode
- latest_manager_summary
- latest_task_summary
- last_seen_at
- last_notified_feedback_ids
```

`routing_mode` initially only needs a small state machine:

- `idle`: no active task is currently bound
- `task_active`: new user turns should be interpreted in the context of the
  active task unless the Manager decides otherwise
- `awaiting_feedback`: replies should be interpreted against pending feedback
- `clarifying_new_task`: Manager has asked a pre-task clarification

This state must live in durable storage, not memory.

### 2. Inbound Routing

For any supported inbound channel message:

1. Resolve workspace and conversation identity.
2. Load `ManagerConversationState`.
3. Reconstruct manager context:
   - semantic-search hits
   - relevant memory
   - active task summaries
   - pending feedback
   - recent conversation summary
4. Invoke a Manager ACP session with that context.
5. The Manager returns a structured decision.

Suggested decision envelope:

```json
{
  "action": "direct_reply | ask_clarification | create_task | continue_task | respond_feedback | switch_active_task",
  "message": "optional user-facing manager reply",
  "taskPrompt": "for create_task",
  "taskId": "for continue_task or feedback",
  "feedbackId": "for respond_feedback",
  "feedbackResponse": {},
  "followupPrompt": "for continue_task",
  "stateUpdate": {
    "activeTaskId": "optional",
    "routingMode": "idle | task_active | awaiting_feedback | clarifying_new_task"
  }
}
```

The long-term interface can evolve, but the important design point is that the
Manager is the authority that interprets the turn before routing anything else.

### 3. Direct Manager Responses

The Manager should answer directly when the question is about orchestration
rather than implementation, for example:

- "Is it done?"
- "What tasks are active?"
- "Why are you waiting?"
- "Which task are we talking about?"

These answers should come from authoritative stores:

- tasks
- sessions
- feedback requests
- workspace memory/conversation state

This avoids creating busy-work tasks for management questions.

### 4. Task Creation And Continuation

When the Manager decides to create new work:

- it creates a task under the current workspace
- it links that task to the current conversation state
- it sends a manager-authored confirmation in the same conversation

When the Manager decides to continue existing work:

- it resolves the active task
- it finds the prompt-capable session(s) for that task
- it routes the user turn into that task
- it keeps the conversation bound to the same active task

This requires robust task/session linkage for loop-driver-created sessions.
Without that, follow-up prompts will keep degrading into accidental new tasks.

### 5. Feedback Routing

Pending feedback becomes one of the Manager's possible interpretations of the
next user turn.

When a task has pending feedback:

- the Manager conversation state flips to `awaiting_feedback`
- manager-authored feedback prompts are sent in the same thread
- the next user reply is parsed against the pending feedback request
- once answered, routing returns to `task_active` or `idle`

The user experience remains conversational; the Feedback API remains the source
of truth under the hood.

### 6. Channel Thread Continuity

Channels that support threads should use one stable thread or conversation
context for:

- manager acknowledgements
- clarification questions
- feedback prompts
- follow-up task routing confirmations
- completion/failure summaries

Channels without true threading still participate; they just reuse the same
conversation identifier without requiring raw stream support.

### 7. Stateless Manager Sessions

The Manager itself should still be invoked per event and terminate afterward.

Continuity comes from:

- conversation state
- semantic index
- agent memory
- task/session/feedback stores
- optional stored conversation summaries

This preserves the existing architectural intent while giving the user a
persistent-feeling manager identity.

## API And Storage Implications

Likely additions:

- manager conversation state store and CRUD layer
- inbound manager-message API or equivalent server entrypoint
- reliable task-to-session linkage for Agent Harbor executor sessions
- manager status query path for active task summaries and pending feedback

Possible server-facing abstraction:

```text
POST /api/v1/manager/messages
{
  "workspacePath": "...",
  "channelType": "telegram",
  "conversationId": "...",
  "threadId": "...",
  "content": "is it done?"
}
```

The response can contain manager messages to deliver plus any state transition
metadata.

This is preferable to burying all manager logic inside a transport-specific CLI
bridge.

## Rollout Strategy

### Phase 1

- persist conversation state
- fix task/session linkage for Agent Harbor executor sessions
- ensure follow-up turns stay attached to the intended active task

### Phase 2

- introduce manager-first routing and structured manager decisions
- support direct manager replies for status and clarification

### Phase 3

- unify Telegram, Slack, CLI, and WebUI inbound behavior under the same manager
  dispatch model
- add richer switching between multiple active tasks per conversation if needed

## Open Questions

- Should "one active task per conversation" be the only initial model, or do we
  need explicit task switching commands from the start?
- Where should recent conversation summaries live: dedicated conversation store,
  Agent Memory, or both?
- Should manager direct replies be generated purely from structured state for
  some categories, bypassing an ACP turn for lower latency?

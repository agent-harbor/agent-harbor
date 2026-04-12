# Tasks: manager-chat-identity

## 1. Spec Alignment

- [ ] 1.1 Review the proposal and confirm that the target UX is "chat with the
      workspace manager", not merely "send task notifications through chat".
- [ ] 1.2 Review and refine the OpenSpec deltas for `manager-agent` and
      `communication-channels`.
- [ ] 1.3 Decide whether a separate OpenSpec capability baseline for
      task/session linkage is needed before implementation starts.

## 2. Conversation State

- [ ] 2.1 Add durable storage for manager conversation state keyed by workspace
      and channel conversation identity.
- [ ] 2.2 Persist active-task linkage, routing mode, thread metadata, and
      notified feedback bookkeeping.
- [ ] 2.3 Add tests that verify state survives process restarts.

## 3. Task And Session Linkage

- [ ] 3.1 Audit Agent Harbor executor session creation so loop-driver-created
      sessions are discoverable by task.
- [ ] 3.2 Ensure follow-up prompts can resolve the prompt-capable session(s) for the
      active task.
- [ ] 3.3 Add regression coverage for "follow-up message continues task instead
      of creating a new task".

## 4. Manager Dispatch

- [ ] 4.1 Introduce a manager-message entrypoint that accepts workspace,
      conversation metadata, and inbound user text.
- [ ] 4.2 Implement manager context reconstruction from semantic index, memory,
      active tasks, feedback, and conversation state.
- [ ] 4.3 Define and validate a structured manager decision schema for direct
      replies, clarifications, task creation, task continuation, and feedback
      routing.
- [ ] 4.4 Add tests for manager intent selection and state transitions.

## 5. Channel Integration

- [ ] 5.1 Refactor Telegram ingress to call the manager dispatch path rather
      than owning product logic itself.
- [ ] 5.2 Apply the same routing model to Slack, CLI, and WebUI inbound
      surfaces where supported.
- [ ] 5.3 Preserve stable conversation or thread linkage for manager replies,
      feedback prompts, and completion summaries.

## 6. Direct Manager Responses

- [ ] 6.1 Implement manager-authored direct replies for active-task status,
      pending feedback, and clarification questions.
- [ ] 6.2 Ensure direct replies come from authoritative state and do not invent
      status not present in task/session stores.
- [ ] 6.3 Add regression coverage for prompts like "is it done?" and "what are
      you waiting for?".

## 7. Verification

- [ ] 7.1 Add automated end-to-end coverage for the manager conversation flow,
      including task creation, task continuation, pending-feedback replies, and
      completion updates in the same conversation or thread.
- [ ] 7.2 Add manual QA instructions for Telegram and Slack manager-chat flows.
- [ ] 7.3 Verify that no raw stdout streaming requirement is introduced for
      channels that only support notification-style messages.

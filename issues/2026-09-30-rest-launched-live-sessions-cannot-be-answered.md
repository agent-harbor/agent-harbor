# A feedback request raised by a REST-launched session can never be answered

|             |                                                         |
| ----------- | ------------------------------------------------------- |
| Status      | fixed (2026-10-01)                                      |
| Recorded    | 2026-09-30                                              |
| Observed in | agent-harbor `e88f743e2` (`agents-to-dev-2026-09-30`)   |
| Area        | REST session delivery, feedback responses, ACP launcher |

## Observed

An agent launched through the REST service raises a session-bound feedback
request. Answering it with `POST /api/v1/tasks/<task>/feedback/<id>/respond`
returns HTTP 409:

```json
{
  "type": ".../structured-prompt-unavailable",
  "detail": "... session 52bbcb6f-...: no live prompt subscriber"
}
```

The session is `Live` and its agent is blocked in the feedback tool, polling
`GET .../feedback/<id>` until the status leaves `pending`. It never does: the
answer is written to the feedback row only after a subscriber acknowledges it,
so the request stays `pending`, the delivery operation is recorded `rejected`,
and the task runs to its iteration limit and fails.

This is not specific to one client. The editor plugins, the WebUI and
`ah feedback respond` all use that route, so no feedback request from a
REST-launched session can be answered while the session is alive. It is the
cause of eight failures in the full suite: the six emacs and neovim
`feedback_delayed` / `feedback_immediate` / `voice_click_to_talk` scenarios,
`ide-e2e-harness::scenario_original_m2_saturation_matrix`, and
`unified-e2e::complete_rest_m16_final_gate::e2e_complete_rest_task_details_full_surface`.

## Expected

[REST Service API](../specs/REST-Service/API.md), the feedback respond route,
specifies 200 with `answered` or 200 with `pending`, and admits 409 only for a
request that is already answered, expired or withdrawn — which this one is not.

[Agent Feedback](../specs/Agent-Feedback.md) has the requesting agent block
until the status is no longer `pending`, so a 409 that leaves it `pending`
strands the agent by construction.

[Session Lifecycle](../specs/Session-Lifecycle.md) § Unified Delivery requires
delivery to be "liveness-agnostic to the caller": the durable inbox is appended
before anything is pushed to a process.

The specifications also disagree with each other about a **follow-up prompt**
(as opposed to a feedback answer) sent to a live one-turn REST session:
`Session-Lifecycle.md` says delivery is liveness-agnostic, the API says the
running agent receives it immediately, and the Agent-Session-Supervision
milestone entry for `e5af829f6` describes returning
`accepted=false, stopReason=structured_prompt_unavailable` for exactly this
case. **Not decided by any single spec. Proposed**: a pending, session-bound
feedback request is the consumer of its own answer, so answering it finalizes
the request durably and returns 200; the follow-up-prompt question is separate
and needs its own ruling.

## Reproduction

1. Start the REST service and create a task whose agent raises a feedback
   request bound to its session (the ide-e2e
   `feedback-request-immediate-response` scenario does this).
2. `POST /api/v1/tasks/<task>/feedback/<id>/respond` with any answer.
3. Observe the 409, the `rejected` row in `session_delivery_operations`, and
   `feedback_requests.status` still `pending`.

## Investigation

`crates/ah-rest-server/src/executor.rs` states that REST API sessions are
always non-interactive and passes `--non-interactive`. Both ACP launch paths
gate the structured-prompt subscriber on that flag —
`crates/ah-tui/src/acp_client.rs` for the recorded path that the executor
actually uses (`ah agent record --passthrough` → `ah acp client`), and
`crates/ah-cli/src/agent/start.rs` (`direct_acp_structured_prompt_enabled`)
for the unrecorded one — so `RegisterPromptSubscriber` is never sent. The
answer is only written to the feedback row after a subscriber acknowledges it
(`crates/ah-local-db/src/session_delivery_operations.rs`), the operation is
marked `rejected` (`crates/ah-rest-server/src/session_delivery.rs`), and
`NotSupported` becomes 409 (`error.rs`).

The behaviour arrived with `e5af829f6` ("make prompt delivery durable and
resumable"), whose stated intent was to stop false acknowledgements; nothing
records an intent to leave a blocked agent unanswerable. That commit updated
`Session-Lifecycle.md` but not `API.md` or `Agent-Feedback.md`. Two unit tests
pin the current behaviour (in `session_delivery.rs` and
`platform`-side `manager_decision_delivery.rs`); both encode an outcome the
API spec forbids, so they change with the fix.

`blocking_question_bridge.rs` is the precedent for the proposed fix: it already
treats a parked question as the consumer of its answer.

A related latent defect, same family: an input queued while a one-turn REST
session is still `Provisioning` stays `pending` forever and, being ordered,
then blocks every later delivery to that session with
"waiting behind an earlier ordered input".

Open issues and the deleted-issue history were searched (`structured-prompt`,
`prompt subscriber`, `feedback respond`, `409`) after fetching `origin/agents`;
the only neighbouring record is
`2026-09-30-rest-dormant-session-resume-rejects-git-provider.md`, which is a
different defect — that one is `Dormant` session resume failing on the Git
provider, this one is a `Live` session with no subscriber.

## Resolution

Delivery is now liveness-agnostic, by product-owner ruling. `Session::deliver`
pushes a live session through its registered structured-prompt consumer when it
has one, and otherwise writes the message to the PTY that wraps its TUI; a
session that is not running is resumed as before. A live session is refused
only when no transport can reach it at all, and the error then names every
cause.

This applies to a _follow-up prompt_ as well as a feedback answer, so the
"not decided by any single spec" question recorded above is decided: the
`accepted=false, stopReason=structured_prompt_unavailable` outcome is no longer
the response to a live session without a consumer, only to one with no
reachable transport. `specs/Session-Lifecycle.md`, `specs/REST-Service/API.md`,
`specs/Agent-Feedback.md` and the Session-Lifecycle milestone were corrected to
agree with each other and with the implementation, and the milestone records the
reversal with its date.

The PTY is byte-level and fire-and-forget: over that route `delivered` means the
bytes reached the terminal, not that the agent consumed them. The specs say so
rather than implying the stronger structured-consumer guarantee.

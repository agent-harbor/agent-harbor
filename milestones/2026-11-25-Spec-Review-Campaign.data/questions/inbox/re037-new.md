# New questions (reconcile re037)

## new:1 — Does an `Acknowledge` response answer a notification that requires a response?

Project: agent-harbor, `specs/Notification-Routing.md` § Response payload types. Finding: d015 F23,
cluster `communication-channels`, "notification acknowledgement and response semantics are inconsistent".

**Question.** The spec does not say whether a `/respond` carrying `ResponsePayload::Acknowledge` ("saw it", no
data) satisfies a notification with `expect_response=true`. Today the code validates a payload only when the
notification has a `response_schema`, so without one an `Acknowledge` response completes an approval-type
notification. Should it?

**Options.**

1. An `Acknowledge` payload never satisfies `expect_response=true`: `/respond` refuses it and the notification
   stays `AwaitingResponse` (the d015 confirmation plan asserts this).
2. It satisfies `expect_response=true` only for kinds whose answer carries no data. Each kind declares whether a
   bare acknowledgement is an answer.
3. Keep today's behaviour (with no schema, any payload, `Acknowledge` included, is an answer) and state it.

**From the report** (`reports/d015/report.md`, Proposed amendments):

> **F23** (Notification-Routing § Response payload types): should a `/respond` with `ResponsePayload::Acknowledge`
> satisfy an `expect_response=true` notification that has no `response_schema`? Today it does.

The checker (`reports/d015/checks.json` F23, `ideal_design_clear`): "the spec needs the Goals reworded and a rule
on whether ResponsePayload::Acknowledge satisfies expect_response (an owner choice only for kinds without a
schema)." The Goals half landed in agent-harbor `c7bcb2310`, which is on `agents`. This residual is held in
`reports/d015/ledger-waiting.json` (F23).

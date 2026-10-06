# `GET /api/v1/executors/{id}` answers 404 for every production executor

|             |                                                                          |
| ----------- | ------------------------------------------------------------------------ |
| Status      | open                                                                     |
| Recorded    | 2026-10-06                                                               |
| Observed in | agent-harbor, agentic-UX M9 verification pass                            |
| Area        | `ah-rest-server` executor inventory (`handlers::executor_features`)      |

## Observed

`handlers::executor_features::get_executor_detail` answers `404
{"error":"executor_not_found"}` whenever the executor's advertised feature list
is empty:

```rust
match caller_org_executor_features(&state, &tenant_ctx, &executor_id, "executor-detail").await {
    Ok(features) if features.is_empty() => (StatusCode::NOT_FOUND, …),
```

Its own doc comment states the rule deliberately ("404 if no features are
advertised for the given ID (the executor is either unknown, another org's, or
has been cleared on disconnect)"), and
[Executor-Enrollment.md](../specs/Executor-Enrollment.md) treats the same `404`
as the *absent* answer: "another org's executor is absent (an empty list, `404`
from `GET /executors/{id}`, or `known: false` from reannounce)".

The problem is the conjunction with
[the no-features issue](2026-10-02-executors-send-no-features-heartbeats-or-reannounce-replies.md):
**no production executor advertises any feature today.** The enrollment
daemon's `Hello` never calls `Hello::with_features`, nothing outside tests
constructs a `Heartbeat`, and no executor answers a
`FeaturesReannounceRequest`. So `executor_features` is empty for every real
BYO executor, and the route therefore answers `404 executor_not_found` for a
caller's own, live, enrolled machine — the same status it uses to mean "that
is not yours".

Two readers cannot tell those apart, and they have opposite remedies:
"enroll it / check the id" versus "it is there and advertises nothing yet".

This was found while verifying agentic-UX M9, whose `ah executor show`
deliberately does **not** use this route for exactly this reason (see the
rationale on `ExecutorShowArgs::run`); it reads the fleet inventory instead, so
`show` is unaffected. The route itself is still wrong for anyone who calls it.

## Expected

`GET /api/v1/executors/{id}` should distinguish "this organization has no such
executor" from "this organization's executor advertises nothing", because the
second is the state of every production executor. The sibling
`GET /api/v1/executors/{id}/features` already has the "exists with zero
features" semantics (always `200` with a possibly-empty array), so the shape
exists; what is missing is an existence check on `/{id}` that consults the
gateway/presence authority rather than inferring existence from the feature
inventory.

A `404` that means "absent" has to be computed from something that records
absence. The feature table does not.

## Notes

Not narrowed by M9: M9 reads the inventory and writes none of it, and routes
around this endpoint rather than depending on it.

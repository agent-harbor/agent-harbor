# `POST /api/v1/tasks` silently ignores two things API.md documents: the `extensions` selection and the `Idempotency-Key` header

| | |
|---|---|
| Status | open |
| Recorded | 2026-10-02 |
| Observed in | agent-harbor @ 0e038e2c6 (`agents`, equal to `origin/agents`) |
| Area | `crates/ah-rest-api-contract/src/types.rs` (`CreateTaskRequest`, `ExtrasRequest`); `crates/ah-rest-server/src/handlers/tasks.rs` (`create_task`, `misspelled_budget_field_in`); `specs/REST-Service/API.md` |

## Observed

**The Extension selection.** API.md's task-creation notes say "`extensions`
is an optional `ExtensionsRequest`" and show
`"extensions": { "with": [...], "without": [...], "roles": {...} }`. The wire
type has no such field. `CreateTaskRequest` carries the selection as

```rust
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub extras: Option<ExtrasRequest>,
```

and its doc comment's example is `"extras": { "with": [...], "without": [...] }`.
`CreateTaskRequest` has no `#[serde(deny_unknown_fields)]`, so serde ignores
an `extensions` key. `create_task` deserializes the body with
`serde_json::from_slice` after two pre-checks
(`request_claims_server_owned_provider_provenance` and
`misspelled_budget_field_in`); neither looks at `extensions`. Inferred from the
code, not reproduced: a body written from API.md is accepted with `201`
(`StatusCode::CREATED`), and the task runs with the
layered defaults and without the requested Extensions, with nothing telling
the caller.

**The idempotency key.** API.md's "API Conventions" say "Idempotency:
Supported via `Idempotency-Key` header on POSTs", and its note on durable
instance leases says clients SHOULD send it on `POST /api/v1/tasks` so a
retried request "returns the original task/lease rather than provisioning a
second instance". `create_task` takes no `HeaderMap` (its extractors are the
tenant, team and principal extensions, the state and the body bytes), and a
case-insensitive search for `idempotency` under `crates/ah-rest-server/src`
finds the header read only in `handlers/sandbox_jobs.rs`. Inferred from
that, not reproduced: a retried task creation creates a second task.

## Expected

For the selection: API.md is the REST contract, and the same handler already
refuses a near-miss for `budget` because "ignoring a near-miss would create
an UNCAPPED task and tell the caller nothing". The same reasoning applies to
a dropped Extension selection: the request should either be honoured under
the documented name or rejected. The rename itself is planned
(`milestones/2026-09-25-Extensions.milestones.org` M5, "Ensure request
payloads use `extensions` fields"); the silent acceptance until then is not.

For the idempotency key: API.md's "API Conventions" and its instance-lease
note state it as current behaviour of `POST /api/v1/tasks`. The
implementation is planned in `milestones/Daemon-Hot-Upgrades.milestones.org`
M9 ("REST parity: mutating REST routes (`POST`/`DELETE`) carry the same
`control_command_id` as an `Idempotency-Key` header"), status `planned`, so
this half is a spec that runs ahead of the code, not a missing plan: until
M9 lands, API.md should say which POST routes honour the header today.

## Evidence

Read from the code and spec at `0e038e2c6`; nothing was run. Symbols:
`CreateTaskRequest::extras`, `ExtrasRequest`, `create_task`,
`misspelled_budget_field_in`, and the `idempotency-key` read in
`handlers/sandbox_jobs.rs`. API.md headings: the task-creation "Notes"
(`extensions`), "API Conventions" (Idempotency) and the instance-lease note.
Searched `issues/` (live, and `git log -i -S'Idempotency'` and
`-S'extras'` over its history) and the milestone files; the two milestones
above are the only records, and neither covers the silent acceptance.

## Suggested direction

Until the Extensions rename lands, either accept `extensions` as an alias of
`extras` or refuse a top-level `extensions` key with a pointer to `extras`,
as `misspelled_budget_field_in` does for budget near-misses. Adding
`deny_unknown_fields` to `CreateTaskRequest` would also catch it, but would
break any client that sends fields this server does not know, which is a
wider change. For the header, either qualify API.md's convention or move the
REST half of Daemon-Hot-Upgrades M9 ahead for task creation.

## Related

- `issues/2026-10-01-rest-task-delivery-is-stored-but-never-applied.md`, a
  third task-creation field that is accepted and not acted on.
- codetracer-specs `Observability-Platform/CodeTracer-Homeostate.md` §7.1,
  which sends `extras.with` and de-duplicates task creation itself because of
  these two gaps.

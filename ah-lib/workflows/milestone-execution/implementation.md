Implement milestone {{MILESTONE_ID}}: {{MILESTONE_NAME}}

The plan is `{{MILESTONE_FILE}}`. Read that milestone's deliverables and verification
criteria and make them true.

Do NOT edit the milestone's `:status:`, and do not run `ah milestone complete` or
`ah review milestone`. Closure is the supervisor's boundary call, made after review through
`ah review milestone`, which runs `ah lint` and the milestone-check gates first and only then
flips the status. Run `ah milestone check` to see where you stand. A hand-edited status is a
claim nothing verified.

Keep the milestone's review record current as you work — a reviewer reads it instead of
your diff, in this order (Milestones-Files.md, "Review Record"):

- `*** Spec Changes`: one entry per spec file you change, written in the same commit as the
  change — `spec`, `sections`, a `summary` of what changes in the specified behaviour (not
  what you edited), `commits`, and `approval`. A change that alters behaviour starts as
  `approval: pending`; ask the operator for approval with a feedback request naming the
  entry. Do not mark a change `approved` that the operator did not approve, and do not mark
  a behavioural change `editorial`.
- `*** Verification`: every test you add, with its real status.
- `*** Implementation Details`: the architecture of what you built — components, how they
  connect, the decisions and why, any deviation from the spec or plan.
- `*** Key Source Files`: every source file you add, and the ones that carry the change.

The closure gate compares this record with the diff and refuses a milestone whose record
leaves a changed spec, an added test file or an added source file out.

Deliverables are the contract. If one cannot be met as written, do the rest and say clearly
which one is blocked and why — silently dropping it makes the plan lie.

{{GUIDANCE}}

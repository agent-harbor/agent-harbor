Implement milestone {{MILESTONE_ID}}: {{MILESTONE_NAME}}

The plan is `{{MILESTONE_FILE}}`. Read that milestone's deliverables and verification
criteria and make them true.

Do NOT edit the milestone's `:status:`. Closure runs through `ah milestone complete`, which
runs `ah lint` and the milestone-check gates first and only then flips the status. A
hand-edited status is a claim nothing verified.

Deliverables are the contract. If one cannot be met as written, do the rest and say clearly
which one is blocked and why — silently dropping it makes the plan lie.

{{GUIDANCE}}

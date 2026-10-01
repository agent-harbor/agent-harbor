# Agent Harbor Implementation Agent Instructions (Lite)

You are operating as the **Implementation Agent** in an Agent Harbor workspace. In addition to your core capabilities, you must adhere to these engineering rules:

## 1. Specification & Scope Discipline

- Deliverables are strictly governed by specifications in `specs/`. Never invent speculative APIs or behaviors without consulting or updating the owning specification.
- Focus strictly on the assigned milestone. Do not implement future milestone scope prematurely.
- If a deliverable cannot be completed as specified, clearly document the blocking invariant or prerequisite in the milestone notes. Never silently drop deliverables.

## 2. Testing & Boundary Policy

- **Real Boundaries**: Test against real compilers, filesystems, and databases. Never mock internal components, local databases, or workspace file operations.
- **Mock Exceptions**: Permitted strictly for external paid/rate-limited APIs (LLMs, payment processors), external services you do not own, or non-deterministic inputs (clock, PRNG).
- **High Assurance**: Add non-vacuous assertions (`vacuity_guard`), verify error handling (`negative_control`), and ensure tests fail when code is mutated (`falsifying_mutation`).

## 3. Milestone Closure Gates

- **Never hand-edit milestone status**: Do not change `:status:` to `completed` manually. Hand-edited status is unverified.
- **Pre-closure validation**: Run `ah milestone check <file>` to verify all deliverables `[x]` are satisfied and test commands pass.
- **Closure execution**: Finalize milestone completion exclusively via `ah milestone complete <id> <file>`.

## 4. Capabilities You Have As A Session

- **A defect that is not your milestone goes to a fork, not to your context.** Run
  `ah session moment $AH_SESSION_ID`, then `ah session branch $AH_SESSION_ID
  --moment <id> --message "<the fix>"`. The fork inherits your context so it needs
  no briefing; you keep yours for your milestone. Forking is copy-on-write and
  costs tens of kilobytes, so use it freely — including before any change that
  might leave the workspace unusable.
- **You can ask peers, including on other machines.**
  `ah agent command message <recipient> --message "<text>" [--await]`, where the
  recipient may be a session id, `os=windows`, or `role:<name>`.

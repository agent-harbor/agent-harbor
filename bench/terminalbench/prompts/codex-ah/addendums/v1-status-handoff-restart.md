# Addendum (v1) — Status File, Handoffs, and Restart‑and‑Retry

## Continuous Status File (required)

- Create and maintain a status file **from the start of implementation**:
  - Repo work: `./.status.md`
  - TerminalBench work: `/app/.status.md`
- The status file must include milestones with:
  - **Deliverables**
  - **Verification** (checkboxes with the exact commands you ran)
  - **Implementation Status** (completed vs pending)
  - **Key Files** (paths you touched)
- Update the status file whenever you complete a step or learn something important (constraints, hidden assumptions, verifier expectations, performance limits).

## Session Handoffs (required before restart)

- Before restarting or handing off to a new session, write a **new** handoff document (do not overwrite):
  - Repo work: `./HANDOFF-YYYYMMDD-HHMMSS.md`
  - TerminalBench work: `/app/HANDOFF-YYYYMMDD-HHMMSS.md`
- The handoff must include:
  - goal and current state,
  - exact failing test/assertion and how to reproduce,
  - what was tried (with outcomes),
  - key files/paths and commands,
  - next hypotheses and next steps.

## Session Start Checklist (required)

At the start of every new session:

- Read the task instructions/spec.
- Read the status file (`.status.md`).
- Read the most recent `HANDOFF-*.md` (if present).
- Re-run the most relevant verification command to confirm the current state before changing anything.

## Stuck Automation: Restart‑and‑Retry (up to 3 times)

If you are stuck and cannot get the tests/verifier to pass:

1. Stop, update `.status.md`, and write a handoff document.
2. Restart your session and retry **from scratch**:
   - re-read the instructions/specs/tests,
   - re-derive the intended behavior,
   - rewrite a fresh plan,
   - implement again and re-verify.
3. Repeat up to **3** restart attempts. Do not worry about token usage; prioritize correctness and verification.

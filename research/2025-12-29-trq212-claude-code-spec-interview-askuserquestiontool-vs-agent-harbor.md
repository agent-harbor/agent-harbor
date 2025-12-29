# X (@trq212): Spec-based Claude Code workflow via `AskUserQuestionTool` — Implications for Agent Harbor

<!-- cspell:ignore trq212 AskUserQuestionTool twimg -->

Source (fetched 2025-12-29):

- Tweet: <https://x.com/trq212/status/2005315275026260309>
- Screenshot image (as captured via `pbs.twimg.com`):
  <https://pbs.twimg.com/media/G9ROmpcWgAIcamR?format=jpg&name=large>

## Essence

For large features, start with a **minimal spec**, run a dedicated **interview session** that asks you targeted questions (using Claude Code’s `AskUserQuestionTool`) until the spec is complete, write the updated spec back to disk, then start a **fresh execution session** to implement the spec.

This is a two-phase harness pattern: **requirements elicitation → execution**, with the spec file as the durable handoff artifact.

## What the tweet says (tweet-first)

The tweet describes a preferred workflow:

1. Start with a minimal spec (or even a minimal prompt).
2. Ask Claude Code to **interview you** using the `AskUserQuestionTool`.
3. Start a **new session** to execute the finished spec.

The screenshot shows an example instruction to the “interview session”:

> read this @SPEC.md and interview me in detail using the AskUserQuestionTool about literally anything: technical implementation, UI & UX, concerns, tradeoffs, etc. but make sure the questions are not obvious
>
> be very in-depth and continue interviewing me continually until it's complete, then write the spec to the file

## Workflow primitive (what’s novel / useful)

### Two-session “initializer → executor” split

- **Session A (Initializer / Interviewer)**
  - Reads a spec stub (e.g., `SPEC.md`).
  - Runs an interactive Q&A to flush out requirements, constraints, UX details, and tradeoffs.
  - Writes the refined spec back to the file.
- **Session B (Executor)**
  - Starts fresh (no back-and-forth Q&A context).
  - Reads the spec file and implements it.

### Why it likely works

- Reduces ambiguity early by forcing explicit decisions.
- Produces a durable artifact (`SPEC.md`) that survives chat context loss.
- Separating the “interview” context from the “implementation” context reduces prompt bloat and can keep the executor focused.

## Failure modes / assumptions

- **Interview fatigue**: “continue continually until it’s complete” can overrun the user’s patience; needs boundedness (time/number of questions, or phases).
- **Spec drift**: the executor may still diverge from the spec unless the harness enforces “spec is law” (or at least a spec-compliance check).
- **Over-specification**: too much detail too early can stall implementation; best when the interview prioritizes unknowns and risks.
- **Missing verifiers**: a refined spec still needs acceptance criteria and a verification plan, or it becomes “nice prose”.

## Mapping to Agent Harbor

### Alignment

This fits Agent Harbor’s direction:

- **Spec-driven development** + durable artifacts (`specs/`, status files, run artifacts).
- Multi-session workflows (spawn/fork/restart) are first-class.
- Time-travel makes it cheap to rerun the executor after spec edits.

### Product/harness implications (concrete)

1. **First-class “Interview → Spec” phase**
   - Provide a built-in “Spec Interview” mode that:
     - asks non-obvious questions,
     - writes the resulting spec to a designated file,
     - produces a compact “decisions + open questions” appendix.
2. **Explicit handoff artifact**
   - Treat the spec file as the authoritative input to the executor run.
   - Auto-attach the spec file path to the executor prompt (and avoid duplicating it in chat).
3. **Session boundary as a feature**
   - Make “start new session from this filesystem snapshot” a 1-click action after spec finalization.
4. **Verification-first spec template**
   - Encourage the interviewer to elicit:
     - acceptance criteria,
     - test plan,
     - rollout/risk notes,
     - observability hooks (logs/metrics) where relevant.

## Competitive read

- Not a competitor; this is a workflow/harness pattern for using Claude Code effectively.
- Classification: `workflow/harness patterns`.

## Actionable takeaway

Add a standard Agent Harbor prompt template (or UI flow) for:

- Phase 1: “Interview me until the spec is complete; write to `<file>`.”
- Phase 2: “Execute the spec from `<file>`; verify via `<checks>`; update progress artifacts.”

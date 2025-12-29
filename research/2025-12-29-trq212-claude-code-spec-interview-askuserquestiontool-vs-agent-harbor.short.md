# TL;DR — @trq212 spec-interview workflow (Claude Code) vs Agent Harbor

<!-- cspell:ignore trq212 AskUserQuestionTool -->

- Workflow: write a minimal `SPEC.md` stub, run an “interview” session using `AskUserQuestionTool` to fill in non-obvious requirements/tradeoffs, write the refined spec back to disk, then start a fresh session to execute it.
- Mechanism: separates requirements elicitation from implementation, keeps a durable on-disk spec as the handoff artifact, and reduces executor prompt bloat.
- Failure modes: unbounded Q&A fatigue, spec drift unless enforced, over-specification without verifiers.
- AH mapping: first-class “Interview → Spec” phase + one-click “start executor from snapshot” + spec templates that force acceptance criteria + verification plan.

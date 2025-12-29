# Amp “Handoff (No More Compaction)” — Implications for Agent Harbor

Source: <https://ampcode.com/news/handoff>

Fetch date: 2025-12-29

## Essence (post-first)

Amp removed thread compaction (their `/compact`) and replaced it with **Handoff**:

- Compaction is lossy and encourages long, meandering threads (“stack summary on summary”).
- Instead of summarizing a long thread, Handoff starts a **new focused thread** by extracting only what matters for the next step.

## Workflow (what Handoff does)

- User specifies a goal for the next thread via `/handoff <goal>`.
- Amp analyzes the current thread and generates:
  - a **draft prompt** for the new thread, and
  - a **list of relevant files** (the implied “working set”).
- The prompt appears as a draft in the new thread; the user can edit it before sending.

Examples given by Amp:

- `/handoff now implement this for teams as well, not just individual users`
- `/handoff execute phase one of the created plan`
- `/handoff check the rest of the codebase and find other places that need this fix`

## Mechanism (why it might work)

- Forces the user to restate an explicit next goal, which discourages “keep chatting until context breaks”.
- Moves from “replace history with a model summary” to “create a curated launch prompt + working set”, which is more controllable and reviewable.
- Encourages narrow, verifiable threads (closer to “one feature/fix per loop”).

## Evidence (from the source)

- The article includes UI placement (token usage hover) and short demo videos.
- The post asserts that Handoff produced better behavior than compaction, but does not provide quantitative metrics.

## Failure modes / assumptions

- “Relevant files” selection is itself a recall problem; if wrong, the new thread can start mis-grounded.
- Handoff still depends on the model to extract the right context; without an artifact trail, this can still be lossy.
- If users don’t edit the draft prompt, the system can still smuggle unintended assumptions into the next thread.

## Mapping to Agent Harbor (AH)

### Alignment

- AH already leans on **artifacts-first** workflows and **time-travel/forking** rather than “restart from scratch” (`README.md`).
- Handoff is conceptually a **task-frame boundary**: “close current loop; open a new loop with a clean, explicit next objective”.

### What AH can do better (because of the substrate)

AH can make “handoff” less lossy than a pure chat-layer feature by grounding it in:

- **Session timeline + snapshots**: handoff can be anchored to a specific `FsSnapshot`/moment, not an ambiguous “current thread state” (`specs/Public/Agent-Time-Travel.md`).
- **Artifact index**: files touched/read, commands run, tests run, and their outcomes can seed the handoff prompt mechanically (reduces reliance on summarization).
- **Working set is enforceable**: AH can open the suggested file set in the UI, diff it, and optionally constrain what is loaded into the next session’s context.

### Product hypothesis

Add a first-class **“Handoff → New Task/Session”** action:

- Inputs:
  - `goal` (user-provided),
  - optional “from moment” (latest vs selected timeline moment/snapshot),
  - optional “reuse agent” vs “choose different agent”.
- Outputs:
  - `handoff.md` (draft prompt) + `handoff.json` (structured working set + references to artifacts/logs),
  - a new task/session created from the chosen snapshot (or from a clean base, depending on intent).

This composes naturally with:

- a continuity ledger (`CONTINUITY.md`) as the persistent “macro state”,
- a task-stack view (handoff = “pop frame, push new frame”),
- and multi-agent specialization (handoff to a reviewer/tester agent with a scoped working set).

## Competitive read

This is an **app-layer harness primitive**, not a substrate competitor:

- It improves session continuity and focus without requiring filesystem snapshots or stronger isolation.
- AH can adopt the UX affordance while grounding it in replayable artifacts and deterministic workspace state.

## Actionable takeaway

Treat “handoff” as a first-class alternative to compaction:

- prefer “new frame with explicit goal + mechanically-derived working set” over “summarize history and keep going”.

## Questions for supervisor

1. Should AH handoff default to a **clean base workspace** or to the **latest snapshot** of the current session (or always ask)?
2. What should be the canonical handoff artifact: `handoff.md`, `handoff.json`, or a shared `CONTINUITY.md` update (or all three)?
3. Do we want handoff to be **agent-preserving** (same agent continues) or **agent-switching** by design (e.g., implementer → reviewer → tester)?

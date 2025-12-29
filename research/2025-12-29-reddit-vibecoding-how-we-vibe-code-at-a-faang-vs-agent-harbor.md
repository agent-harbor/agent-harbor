# Reddit (r/vibecoding): “How we vibe code at a FAANG.” — Implications for Agent Harbor

<!-- cspell:ignore vibecoding FAANG SDLC -->

Sources:

- Post: <https://www.reddit.com/r/vibecoding/comments/1myakhd/how_we_vibe_code_at_a_faang/>
- (For comment extraction) Old Reddit HTML: <https://old.reddit.com/r/vibecoding/comments/1myakhd/how_we_vibe_code_at_a_faang/>

This note summarizes the post’s “AI-assisted coding in production” workflow (design docs + review gates + TDD), plus key comment-thread clarifications around what “vibe coding” means, then maps the ideas to Agent Harbor (AH).

## What the post says (post-first)

The OP argues AI-assisted coding _can_ be used for production code, and describes a fairly standard big-company SDLC where AI is used as a multiplier inside the existing gates:

1. **Technical design document first**: proposal → stakeholder alignment → full system design (architecture, integrations, cross-team interfaces).
2. **Design review gate**: senior engineers “shred” the design (front-loading pain).
3. **Subsystem documentation**: after passing review, teams create deeper docs per subsystem.
4. **Backlog + sprint planning**: discrete tasks ordered with PM/TPM involvement.
5. **Software development with TDD**: the coding agent writes tests first; only then use the agent to implement the feature.
6. **Code review gate**: two dev approvals before merge; AI can assist review.
7. **Staging then prod**: validate in staging before release.

Claimed outcome: roughly **~30% faster** from feature proposal to production, with the TL;DR: “solid design doc/architecture + build in chunks + always write tests first.”

## What the comment thread adds (useful clarifications)

A recurring theme in the replies: many readers argue the OP’s process is “not vibe coding,” but rather conventional engineering discipline with AI assistance.

Representative points:

- Top comment: “the best way to vibe code is to not vibe code at all.”
- Multiple comments mock the “vibe coding” label because the workflow is heavy on documentation, review, and staged testing.
- A useful distinction offered by a commenter:
  - “vibe coding” = let the AI write nearly everything and trust it,
  - “AI-assisted coding” = audit/regenerate until it conforms to requirements, or mix AI output with human-written code.

OP’s follow-up clarifies their intent:

- You can still “vibe code” _within_ a larger systems approach: “actual writing is **~80% AI**,” but the “vibes” are grounded in the design doc.
- They mention internal Copilot-like tooling; they personally use “chat mode” for codebase understanding and “agent mode” for unit tests (consistent with the “tests first” claim).

## Mapping to Agent Harbor

### Alignment: this is basically “SDD at org scale”

The OP’s workflow closely matches AH’s Spec-Driven Development emphasis:

- **Planning is the spec surface** (design doc / architecture).
- **Verification gates** dominate (TDD, code review, staging).
- AI’s leverage comes from **accelerating within the loop**, not bypassing it.

### What AH can productize from this

- **Design doc as a first-class artifact in the harness**:
  - Make “design doc → design review → implementation tickets” a visible phase model.
  - Use specialized “review agents” to critique designs _before_ spending hours in YOLO mode.
- **Test-first workflow support**:
  - Default to “tests-first” subagents and require passing checks before moving on (especially for long-horizon runs).
- **Review-as-workflow**:
  - Treat code review as a stage with structured outputs (risk hotspots, invariants, integration contracts), and hook it into time-travel/forking when review finds an architectural dead end.
- **Enterprise story**:
  - The thread is evidence that “agents in prod” is mostly a **process integration problem** (docs + review + verifiers) where AH’s auditability, sandboxing, and orchestration can be a differentiator.

## Competitive read

- Not a competitor; it’s a workflow argument and a useful reminder that “vibe coding” in production settings usually means “AI-assisted coding under strong gates.”
- Classification: `workflow/SDLC practices`.

## Actionable takeaways for Agent Harbor

- Long-horizon success depends on **front-loading architecture** (design doc + review) and **continuous verification** (tests + staging), not on “looser vibes.”
- If AH wants to win enterprise long-horizon benchmarks, it should treat “design review” and “test-first” as default harness phases (not optional habits).

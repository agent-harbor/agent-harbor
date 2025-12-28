# Project Plan: Agent Usage Posts (Tweets/Writeups) → Essence + Agent Harbor Mapping

Goal: analyze ~20–30 real-world “agent usage” posts *on their own terms* (what workflow and lesson they’re conveying), then map each to Agent Harbor (can we use the idea? is it a competing product direction? what do we learn?).

## Inputs (what we need)

- A list of post URLs (or exported text / screenshots if the content is not fetchable without login).
- For each post: author, date (approx ok), and any context thread links if the post references prior messages.

Recommended: create a simple list file `research/agent-usage-posts.links.txt` with one URL per line.

## Method: two-pass analysis (per post, then synthesis)

### Pass A — “Post-first” analysis (no Agent Harbor yet)

For each post, capture:

- **Claim**: what is the author asserting (1–2 sentences)?
- **Workflow**: what is the actual process being recommended (steps, tools, artifacts)?
- **Why it works**: what mechanism is implied (memory, tests, autonomy controls, environment fidelity, UX, etc.)?
- **Evidence**: anecdote, benchmark, case study, metrics, screenshots, repo links.
- **Boundary conditions**: when does it fail? what assumptions are required?
- **Novel primitive**: is this a new “building block” (e.g., autonomy slider, task memory file, eval harness, tool routing)?

### Pass B — Agent Harbor mapping

For the same post, answer:

- **Alignment**: which existing AH concepts does it reinforce? (sandboxing, snapshots, time-travel, multi-OS, audit, prompt injection, test harnesses)
- **Gap**: what does AH *not* yet provide that the post suggests matters?
- **Adoptability**: can we implement/ship this as part of AH without changing our thesis?
- **Risks**: security, complexity, UX cost, support burden.

### Competitive read (explicit)

Classify each post as one of:

- **Substrate-complement**: ideas that make agents work *within* a sandbox/orchestrator (good fit).
- **App-layer**: “Cursor for X” style orchestration/UI that could build on AH or compete at the UI layer.
- **Infra-competitor**: execution/sandbox/snapshot/multi-OS primitives that overlap with AH’s core.
- **Model-layer**: training/inference improvements (usually complementary; affects product assumptions).

## Output artifacts (in `research/`)

1) **Per-post notes**: one short markdown entry per post (or grouped by thread).
2) **Index table**: a single page summarizing all posts with tags + quick conclusions.
3) **Synthesis memo**: top themes + “what to build / what to ignore / what to watch”.
4) **Backlog candidates**: 5–15 concrete product hypotheses phrased as “If we add X, we enable Y; measure by Z”.

## A lightweight template (for each post)

Use this structure (keep it short; link to the source):

- Source:
- Essence:
- Workflow:
- Mechanism:
- Evidence:
- Failure modes / assumptions:
- AH mapping (align/gap/adoptability):
- Competitive read:
- Actionable takeaway:

## Decision framework: “Can we use the ideas?”

Yes, when the “idea” is a workflow primitive or harness pattern that:

- improves reliability of real agents (especially under jagged capability),
- fits our core thesis (safe autonomy via isolation + reproducibility),
- is implementable incrementally and testable,
- doesn’t rely on proprietary access or fragile scraping.

Treat as “competing” (or strategically sensitive) when the post implies:

- a substitute for sandboxing/snapshots/time-travel/multi-OS validation (AH’s substrate),
- a platform-lock-in approach that removes user control/auditability,
- a proprietary “black box” that would force us into a pure UI-layer product.

## Execution plan (practical steps)

1) Collect URLs into `research/agent-usage-posts.links.txt`.
2) Batch triage into categories (substrate/app-layer/infra-competitor/model-layer).
3) Write per-post notes (start with the most referenced/high-signal authors).
4) Synthesize themes into a short memo and a product-backlog list.
5) For the top 3 ideas, propose a small AH experiment each (spec + success criteria).

## What I need from you to start

- Paste the list of bookmarked tweet URLs (or export them to a file in the repo and tell me the path).
- If some are behind auth or deleted, paste the text or provide screenshots for those entries.


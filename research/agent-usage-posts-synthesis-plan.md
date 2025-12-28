# Project Plan: Agent Usage Posts (Tweets/Writeups) → Essence + Agent Harbor Mapping

Goal: analyze ~20–30 real-world “agent usage” posts *on their own terms* (what workflow and lesson they’re conveying), then map each to Agent Harbor (can we use the idea? is it a competing product direction? what do we learn?).

Canonical research methodology (including the two-pass template) lives in `docs/Research-Methodology.md`.

## Inputs (what we need)

- A list of post URLs (or exported text / screenshots if the content is not fetchable without login).
- For each post: author, date (approx ok), and any context thread links if the post references prior messages.

Recommended: create a simple list file `research/agent-usage-posts.links.txt` with one URL per line.

## Output artifacts (in `research/`)

1) **Per-post notes**: one short markdown entry per post (or grouped by thread).
2) **Index table**: a single page summarizing all posts with tags + quick conclusions.
3) **Synthesis memo**: top themes + “what to build / what to ignore / what to watch”.
4) **Backlog candidates**: 5–15 concrete product hypotheses phrased as “If we add X, we enable Y; measure by Z”.

## Per-post note format

Use the template in `docs/Research-Methodology.md`.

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

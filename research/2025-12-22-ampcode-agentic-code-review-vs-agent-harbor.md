# Amp “Agentic Review” (Agentic Code Review) — Implications for Agent Harbor

Source: https://ampcode.com/news/agentic-code-review  
Related (v1 review panel): https://ampcode.com/news/review

This note summarizes Amp’s “agentic code review” feature (post-first), then maps it to Agent Harbor’s product direction (safe long-horizon autonomy, time-travel, harness + memory artifacts, and multi-OS verification).

## Agent Harbor context (relevant anchors)

- **Harness-first reliability**: tests/linters/benchmarks as the operational spec; optimize iterate-verify loops.
- **Secure autonomy**: sandbox profiles + “secure YOLO mode” posture for long runs, with audit trails.
- **Time-travel + forking**: rewind filesystem state, branch non-destructively, and replay to debug failures.
- **Durable memory artifacts**: `.status.md` milestones + structured progress JSON (re-grounding between sessions).
- **Observability + artifacts**: logs, diffs, traces, multi-OS results are first-class outputs.

## What Amp is shipping (post-first summary)

### The premise: code review is the bottleneck for agentic coding

Amp’s earlier “Review” post (Oct 25, 2025) argues that once agents write code quickly, **human review becomes the slow step**:

- Pre-apply approval and “watch every edit” are too fine-grained and waste time on intermediate churn.
- Waiting for a GitHub PR pushes review too late and lacks easy edit/navigation in context.
- Their answer is an in-editor review panel that supports: select commit range → AI summary → “tour” with file order → editable diffs with navigation → stage/commit with generated message.

### The new “Agentic Review” (Dec 18, 2025): a specialized review agent + UI loop

The new post introduces a new agent specialized in code review, surfaced in the Amp VS Code extension’s review panel:

- **Select a target diff range** by dragging across changes (single commit or full branch diff).
- **Pre-scan the diff and recommend an order** to review files, plus a per-file and overall summary.
  - The explicit goal: reduce the “where do I start?” problem on large changesets.
- **Open a full, editable file diff** with code navigation (including uncommitted working changes).
- A **separate review-agent panel** runs deeper analysis and outputs a list of actionable improvements.
  - The intended workflow is a closed loop: feed review comments back into the main “write code” agent to apply fixes.

They claim the new approach is a large improvement over the first review panel iteration, which used a **single-shot LLM request**. The new review agent:

- uses **Gemini 3 Pro** (per the post),
- and a **review-oriented toolset** to go deeper, surface more bugs/actionable feedback, and filter out noise.

### Their “opinionated read–write loop”

They recommend an explicit loop inside the editor:

1) Write code with the agent  
2) Open the review panel (`⌘ ;`)  
3) Drag/select the diff range  
4) Request agentic review and read summaries + diffs while waiting  
5) Feed review comments back into the agent

### Open questions (as stated by Amp)

Amp calls out product/harness questions that aren’t fully solved yet:

- **How do reviews map to threads?** (Not 1:1; you can review output of multiple threads at once.)
- **How do we incorporate review feedback into long-term memory?**
  - If the user accepts/rejects review comments, should the tool learn?
  - Should accepted feedback land in `AGENTS.md`-style rules?
- **What does the TUI review interface look like?**
  - Should a terminal UI support editable review, or integrate with terminal editors/diff viewers?

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### 1) “Agentic review” is a missing primitive in most harnesses

Agent Harbor’s SDD approach already frames verification as the spec (tests pass ⇔ correct), but Amp highlights a distinct layer:

- **Review is not only correctness**; it’s also catching risk, quality, maintainability, and latent bugs that tests may miss.
- When agents generate large diffs, the human bottleneck becomes “diff comprehension + risk assessment”.

**AH opportunity:** treat “review” as a first-class stage in the harness, not just an ad-hoc human activity.

### 2) Diff triage (file ordering + summaries) is a concrete “context engineering” win

The most concrete UI innovation in the post is not “an LLM talks about your diff”; it’s **making large diffs navigable**:

- recommend *where to start*,
- summarize per-file,
- keep the diff editable and navigable.

**AH opportunity:** produce a “review packet” artifact for any agent run:

- ordered file list + rationale,
- per-file summaries,
- a structured list of review findings with links (file + symbol + diff hunk),
- and a suggested fix plan (each item mapped to a verifier if possible: tests/lint/perf).

This naturally fits Agent Harbor’s “artifacts as outputs” posture.

### 3) Separation of roles: writer agent vs reviewer agent

Amp’s design implies two different agent modes:

- a **write agent** optimized for generating changes quickly,
- a **review agent** optimized for skepticism, bug-hunting, and actionable feedback.

**AH opportunity:** encode this as an explicit multi-agent workflow:

- run writer in a sandbox workspace,
- run reviewer over the resulting diff + repo context,
- optionally run a “fixer” pass that applies reviewer findings and re-verifies.

This is also consistent with “jagged intelligence” reality: cross-checking reduces single-agent blind spots.

### 4) Closing the feedback loop needs durable memory artifacts

Amp’s open question (“should accepted feedback go into AGENTS.md?”) is exactly Agent Harbor’s domain:

- Long-horizon productivity depends on **durable, inspectable memory** (rules + progress + decisions).

**AH opportunity (pragmatic):** store review outcomes as structured artifacts:

- `review-findings.json` (accepted/rejected, category, file anchors),
- a small “learned constraints” file that only incorporates *human-approved, repeated* feedback,
- and a per-project style/rules pack (to avoid polluting core methodology with local preferences).

This keeps “learning” auditable and reversible (time-travel + revertable artifacts).

### 5) Review across threads maps cleanly to “review a snapshot/branch”, not a conversation thread

Amp notes that review is not 1:1 with threads. Agent Harbor’s snapshot semantics suggest a clean mapping:

- review a **workspace state** (snapshot/branch head), regardless of which agent threads produced it.

That also enables:

- comparing “before vs after” snapshots,
- reviewing merged diffs across multiple tasks,
- and running review concurrently with tests/benchmarks.

### 6) TUI review is a product wedge for Agent Harbor

Amp explicitly asks about a TUI version. Agent Harbor already has a TUI/WebUI direction; we can differentiate by:

- integrating with terminal-native diffs (`git`, `delta`, `less`, `vim`) or building an editable diff viewer,
- attaching review findings to exact diffs/tests/logs,
- pairing review with time-travel playback (“why did this change happen?”).

## Competitive read (is this competing with Agent Harbor?)

- Amp is building an IDE-centered “LLM app layer” product that includes workflow primitives (diff triage, review loop, agent specialization).
- Agent Harbor overlaps on *workflow/harness* territory, but our moat is in:
  - safe execution substrate (sandboxing + isolation),
  - time-travel/rollback semantics,
  - reproducibility and audit trails,
  - multi-OS verification and scalable orchestration.
- Strategically, Amp’s work is a strong signal that “agentic review UX” is a real bottleneck and a product surface we should treat as first-class.

## Practical takeaways to test in Agent Harbor

- Treat “review” as an explicit harness phase: writer → reviewer → fixer → verify → ship.
- Generate a structured “review packet” artifact for each run (ordered diffs, summaries, findings).
- Persist review acceptance decisions as durable memory artifacts; promote only human-approved, repeated guidance into rules files.
- Map review to workspace snapshots (not chat threads) so multi-thread work can be reviewed as a single coherent diff.
- Build a TUI/WebUI review experience around diffs + navigation + edit-apply, integrated with time-travel playback and verification results.


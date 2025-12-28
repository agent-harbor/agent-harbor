# Codebuff (tweet + OSS repo + evals) — Implications for Agent Harbor

Sources:
- Tweet thread (product claim + positioning): https://x.com/jahooma/status/2001437518965674315
- Open-source repo README: https://github.com/CodebuffAI/codebuff
- Evals framework README: https://github.com/CodebuffAI/codebuff/tree/main/evals

This note summarizes Codebuff’s claims and architecture (post-first), then maps them to Agent Harbor’s product direction (safe long-horizon autonomy, time-travel, multi-OS verification, and first-class artifacts).

## Agent Harbor context (relevant anchors)

- **Secure autonomy**: “secure YOLO mode” posture for long runs (sandboxed execution + audit trails).
- **Time-travel + forking**: rewind filesystem state, branch non-destructively, and replay to debug failures.
- **Harness-first reliability**: tests/linters/benchmarks as the operational spec; optimize iterate→verify loops.
- **Durable artifacts**: logs, diffs, traces, and multi-OS results as first-class outputs.

## What Codebuff is claiming/shipping (post-first summary)

### 1) It’s a “harness” product, not just a prompt

The tweet frames Codebuff as an agent harness “maximizing performance” of a specific model (Opus 4.5), with claims of:

- “100+ seconds faster” than Claude Code on common tasks (claim; no public methodology in the tweet).
- A flicker-free terminal UI (OpenTUI).
- Specialized subagents (file picker, best-of-n editor, reviewer).

The repo README positions Codebuff as an open-source multi-agent coding assistant (CLI + SDK), and claims a benchmark result:

- “Codebuff beats Claude Code at 61% vs 53% on our evals across 175+ tasks” (claim, tied to their evals framework).

### 2) Multi-agent role separation

Codebuff describes a standard “specialist” decomposition:

1. **File Explorer Agent**: scans codebase to find relevant files / architecture.
2. **Planner Agent**: builds a file-edit plan.
3. **Editor Agent**: performs edits.
4. **Reviewer Agent**: validates changes.

This is notable less for novelty and more for shipping it as a product surface (tooling + UI + tracing).

### 3) Customization surface: `.agents/` + traces

Two product primitives show up in the CLI:

- `codebuff init-agents` generates a `.agents/` workspace (TS types + examples) to define custom agents and workflows.
- `--trace` logs subagent activity to `.agents/traces/*.log`.

This is effectively “agents as code” plus “runs as artifacts”.

## Their eval methodology (deep dive)

### “Git commit reimplementation” as a benchmark

Instead of unit-test-based benchmarks (e.g., SWE Bench) they evaluate by reconstructing real commits:

- The harness checks out a repo at `commit^` (parent) and asks the coding agent to implement a spec derived from the original commit’s changes.
- The process is **interactive**: up to 5 conversational rounds.
- A separate “prompting agent” plays the role of a human dev: it decides `continue` / `complete` / `halt` and generates follow-up prompts.
- The run is then judged by an AI judge (Gemini 2.5 Pro per README) against the ground-truth commit diff.

### Scoring emphasizes more than “did it pass tests”

They score on four 0–10 axes:

- Completion (match the intended change)
- Efficiency (how many turns/steps/churn)
- Code quality (structure/maintainability)
- Overall

They also track duration and cost, and run 3 judges in parallel (median).

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### 1) Codebuff validates “harness UX” as a battleground

The biggest signal is not that Codebuff uses multiple agents; it’s that they invest in:

- UI responsiveness (flicker-free TUI),
- explicit role separation,
- and “trace-as-a-feature”.

**AH opportunity:** treat “operator UX” (monitoring long runs, reviewing diffs, jumping between tasks) as part of the product moat, not an implementation detail.

### 2) “Best-of-n editor” is a concrete, testable capability

The tweet highlights a “best-of-n editor” subagent. As a harness primitive this can be operationalized:

- Generate N candidate patches for a target file/region.
- Use a reviewer/ranker agent (and/or verifiers) to select.
- Apply and verify.

**AH fit:** this aligns with time-travel/forking: you can branch per candidate, run verifiers in parallel, and keep the full provenance.

### 3) Commit reconstruction evals map cleanly to Agent Harbor

Their eval harness is a useful pattern for AH’s own evaluation strategy:

- It evaluates tool-using, multi-turn behavior, not just “final answer correctness”.
- It encourages measuring time/cost/churn (which matter for long-running agents).

**AH opportunity:** add a first-class “real-work” eval track that:

- uses reproducible repo snapshots,
- defines a spec surface,
- records traces/diffs/logs,
- and scores against a ground truth (with human + automated signals).

### 4) Prompt-injection and trust boundaries are under-discussed (for any harness)

Codebuff’s README includes examples like “fix SQL injection” and supports terminal commands. The eval framework even notes “Claude runner supports bypass permissions”.

**AH differentiation:** bake in explicit trust boundaries (repo-local rules/specs trusted; retrieved web/tool text untrusted by default) and permissioned execution profiles for risky commands.

### 5) Artifact design: `.agents/traces` is the right direction

The `--trace` flag producing stable logs is a strong, low-level design choice.

**AH opportunity:** standardize a run artifact layout (diffs + command logs + per-subagent traces + verifier outputs) so time-travel and review tools can “attach” to runs reliably.

## Competitive read (is this competing with Agent Harbor?)

- Codebuff competes in the **agentic coding harness/app layer** (terminal UI, orchestration, multi-agent workflows).
- It appears less focused (publicly) on the deeper substrate that Agent Harbor is targeting:
  - secure long-horizon autonomy (sandbox profiles),
  - time-travel/forking semantics,
  - multi-OS orchestration and reproducibility.
- Because Codebuff is open-source and evaluation-oriented, it’s also a valuable *signal source* for what users are responding to (speed/UX, specialization, trace artifacts, and eval-driven iteration).

## Practical takeaways for Agent Harbor

- Treat TUI responsiveness and “operator UX” (diff navigation, progress, context switching) as a first-class performance surface.
- Make “best-of-n editing” a harness primitive (branch per candidate; verify in parallel; preserve provenance).
- Add an eval track based on **commit reconstruction** + **multi-turn prompting** + **time/cost/churn** metrics (beyond pass/fail).
- Standardize trace/log artifact paths so review and time-travel tools can reliably attach.
- Keep trust boundaries explicit: retrieved text/tool output is untrusted; only human-approved feedback becomes durable rules.


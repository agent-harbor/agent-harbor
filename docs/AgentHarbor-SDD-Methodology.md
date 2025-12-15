# Agent Harbor Spec-Driven Development (SDD) Methodology — Overview

This document summarizes the Agent Harbor SDD methodology and how we package it into reusable “system prompt” templates for coding agents and benchmark runs.

For the canonical, full prompt text used by this repository, see `AGENTS.md`.

---

## What the methodology is optimizing for

- **Correctness over cleverness**: agents are expected to be wrong on first attempt; reliability comes from fast iterate-verify loops.
- **Tests as the operational spec**: the implementation is correct iff automated verification passes.
- **Minimal, root-cause fixes**: avoid unrelated refactors and symptom patches that increase regression risk.
- **Long-horizon reliability**: explicit progress tracking so multi-hour/day tasks can resume cleanly.

---

## Core rules (behavioral constraints)

1. **Never modify tests to make them pass.** Fix the implementation instead.
2. **Do not change public APIs unless specs/tests require it.**
3. **Read before you write.** Start from the most authoritative sources (specs, failing tests, current code).
4. **Verify continuously.** Run the smallest failing test first, then broaden to the full suite and linters.
5. **Make the smallest correct change.** Prefer straightforward code over premature abstraction.

---

## Workflow (how an agent should operate)

- **Orientation**
  - Identify relevant code and the verifier (tests) that define correctness.
  - Form a mental model of the failure/requirements before editing.

- **Planning**
  - For non-trivial tasks, plan in small milestones with explicit deliverables and verification steps.

- **Implementation**
  - Work bottom-up, keep changes localized, and follow existing conventions.

- **Verification**
  - Run the most specific check that proves the change works.
  - Iterate until green; do not “paper over” failures.

---

## Progress artifacts (how we record state)

- **`.status.md` milestone files**: long-horizon plans that enumerate deliverables and automated verification.
- **Structured progress JSON**: for tasks spanning context windows, track what’s done/next and current blockers.

This is why the repo contains many `*.status.md` files under `specs/` and elsewhere.

---

## Prompt packaging in this repository

We maintain multiple prompt variants because different agent front-ends accept prompts in different formats:

- **Repo-scoped guidance (canonical):** `AGENTS.md`
  - Used as the primary “how to work here” instruction source.

- **Benchmark-ready distilled base prompt:** `codex-5.2-master-prompt.md`
  - A condensed version intended to be injected as the user-visible prompt for CLI agents.
  - Kept stable; benchmark-specific variants are versioned separately.

- **Claude Code injection base template:** `prompts/cc-ah-prompt.md.j2`
  - Jinja2 template containing `{{ instruction }}` where the benchmark task text is inserted.
  - Kept stable; benchmark-specific variants are versioned separately.

- **Versioned benchmark prompt snapshots (do not overwrite):** `bench/terminalbench/prompts/**`
  - TerminalBench prompt variants are stored as immutable, versioned files so historical runs remain reproducible even if we iterate.

---

## Benchmark adaptation: TerminalBench

TerminalBench tasks are defined by a verifier under `/tests` and typically require exact artifacts/services under `/app`. In many setups, the **verifier can see `/tests` but the agent cannot** (hidden tests). To align the SDD methodology with this style of evaluation, we added a “TerminalBench addendum” to the benchmark prompts:

- If `/tests/test_outputs.py` is visible to the agent, start from it and mirror exact artifact paths and ports.
- If `/tests` is **not** visible to the agent, treat the **task instruction text** as the spec surface:
  - extract a “contract checklist” (paths, ports, identifiers) and implement it verbatim,
  - write a small local check script under `/app` that validates only what you can infer from the instruction.
- Treat missing files, missing imports, and missing services as first-class failures to fix immediately.
- Install deps and generate code explicitly (avoid “module not found” and missing build steps).
- Validate by running the same commands as the verifier when possible (e.g., `pytest -q /tests/test_outputs.py`), otherwise validate against your local check.

Observed pitfalls from live TerminalBench runs:

- **Hidden tests are strict about identifiers** (field names, socket paths, flags, etc). Do not “normalize” or abbreviate names from the instruction.
- **Case sensitivity matters** for token-level constraints (e.g., “replace only with synonyms” tasks compare words case-sensitively).
- **Do not create `/tests`** in the agent container; it can interfere with verifier test uploads. Use the patched runner `bin/harbor-patched` when running Harbor locally.
- **Tooling varies by task image**: some images lack `python`, `rg`, or `ps`. Install missing utilities or use available alternatives.
- “Consult a smarter model” runs in a more restrictive sandbox (often read-only); treat it as advice, not as a place to run networked checks.

These directives live in the versioned TerminalBench prompt templates:

- `bench/terminalbench/prompts/codex-ah/v3-terminalbench-addendum.md.j2`
- `bench/terminalbench/prompts/cc-ah/v3-terminalbench-addendum.md.j2`

---

## How to extend this methodology

When adding a new benchmark or a new agent front-end:

1. Keep the **core constraints** intact (tests-as-spec, verify, minimal diffs).
2. Add a **small, task-specific addendum** when the environment has special rules (e.g., required paths/ports).
3. Prefer **minimal “delta prompts”** when the baseline agent is already strong, to avoid prompt interference.
4. Version prompts like code: create a new immutable prompt snapshot under `bench/<benchmark>/prompts/`, tie it to benchmark runs, and record results.

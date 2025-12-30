# UI-Bench (`uibench.ai`) — Benchmark Notes

<!-- cspell:ignore uibench underspecified TrueSkill -->

Sources inspected (fetched `2025-12-30`):

- Leaderboard: <https://www.uibench.ai/>
- About page: <https://www.uibench.ai/about>

## What it is

UI-Bench positions itself as a controlled benchmark for evaluating **visual excellence** in AI-driven web/app design tools (i.e., “text-to-app / prompt-to-UI” products) using **blinded, pairwise human judgments** (about page + leaderboard).

## Evaluation / scoring (what’s publicly stated)

- Leaderboard is “aggregated across `n = 4,047` blinded pairwise matches” (leaderboard).
- Rankings are “based on **TrueSkill** model” (leaderboard).
- Leaderboard shows:
  - Rating (μ) with a 95% confidence interval
  - Win rate (%) (leaderboard)
- About page claims judgments come from “professional designers, web developers, and UX experts” and frames this as “expert pairwise comparison” (about page).

## What it measures (and what it doesn’t)

Measures best:

- Human preference for **visual presentation** given the benchmark prompts (layout, typography, spacing, component composition, aesthetic polish).

Does not directly measure (from publicly visible materials):

- Functional correctness, business logic, security, test coverage, maintainability, or production-readiness of the generated code.
- Cost/latency, stability over retries, or “how hard it is to get the result” (prompting skill / iteration count).

## Limitations / fairness considerations

- **Subjectivity is the signal**: pairwise preference is inherently subjective; the benchmark is valuable for “what looks better” but cannot stand in for software engineering quality.
- **Prompt selection effects**: “real-world prompts” are claimed, but the public pages don’t expose prompt set composition, coverage, or update cadence; tools can be advantaged by prompt/tool fit.
- **Tool operation is underspecified**: public pages don’t describe how each tool is run (number of attempts, best-of-N, human intervention, post-editing, time limits), which can strongly affect outcomes.
- **Rater effects**: without visibility into rater pool size, calibration, and inter-rater reliability, it’s hard to reason about bias and reproducibility beyond the reported confidence intervals.
- **TrueSkill details omitted**: public page states TrueSkill, but not the full model configuration (priors, match selection policy, stopping criteria), which affects leaderboard stability.

## Agent Harbor lens (why it matters)

- UI-Bench is a useful reference for “front-end polish as a product surface” and highlights that **human review loops** can be formalized (blinded pairwise) when fully-automated tests are hard.
- For Agent Harbor-style evaluation, UI-Bench-like methods would need to be paired with **verifiers** (lint/tests/security/behavioral checks) to avoid optimizing for appearance-only outputs.

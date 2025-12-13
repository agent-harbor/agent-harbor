---
title: Code Review Agents Overview
status: Draft
last_updated: 2025-12-13
---

# Code Review Agents

This directory contains prompt specifications for the automated code review agents used by Agent Harbor's [Long-Horizon Task Execution](../Long-Horizon-Task-Execution.md) system. These agents are launched at milestone boundaries to validate code quality, security, and correctness before the supervisor advances to the next milestone.

## Design Principles

1. **Narrow scope + explicit rubric**: Each agent has one job and a short checklist ([promptingguide.ai](https://www.promptingguide.ai/guides/optimizing-prompts))
2. **Require evidence and allow "unknown"**: Agents must cite exact evidence from the diff ([arXiv](https://arxiv.org/abs/2403.08937))
3. **Standardized output schema**: Structured verdicts over freeform commentary ([Arize AI](https://arize.com/blog/evidence-based-prompting-strategies-for-llm-as-a-judge-explanations-and-chain-of-thought/))
4. **Explicit tradeoffs**: Balance code health with developer progress ([Google Code Review Standard](https://google.github.io/eng-practices/review/reviewer/standard.html))
5. **Anti-prompt-injection**: Treat repo contents as untrusted data ([OWASP](https://cheatsheetseries.owasp.org/cheatsheets/LLM_Prompt_Injection_Prevention_Cheat_Sheet.html))
6. **Calibrated severity**: Security and test integrity are blocking; style suggestions are non-blocking

## Shared Infrastructure

All review agents use the [Shared Review Harness](Shared-Review-Harness.md) as a prompt prefix, which establishes:

- Output schema (verdict, blocking issues, warnings, suggestions, questions)
- Evidence requirements
- Performance vs. maintainability rules
- Anti-prompt-injection guardrails

## Available Review Agents

| Agent                   | Focus                                   | Blocking    | Prompt File                                                            |
| ----------------------- | --------------------------------------- | ----------- | ---------------------------------------------------------------------- |
| Security                | Vulnerabilities, injection, auth bypass | Yes         | [Security-Reviewer.md](Security-Reviewer.md)                           |
| Dependency Hygiene      | Outdated deps, supply chain risks       | Warn        | [Dependency-Hygiene-Reviewer.md](Dependency-Hygiene-Reviewer.md)       |
| Idioms & Conventions    | Project style, ecosystem patterns       | No          | [Idioms-Conventions-Reviewer.md](Idioms-Conventions-Reviewer.md)       |
| Duplication & DRY       | Code clones, repeated logic             | Warn        | [Duplication-DRY-Reviewer.md](Duplication-DRY-Reviewer.md)             |
| Architecture & Layering | Module boundaries, cycles               | Warn        | [Architecture-Layering-Reviewer.md](Architecture-Layering-Reviewer.md) |
| Test Integrity          | Test cheating, weakened assertions      | Yes         | [Test-Integrity-Reviewer.md](Test-Integrity-Reviewer.md)               |
| Goal Adherence          | Milestone requirements match            | Yes         | [Goal-Adherence-Reviewer.md](Goal-Adherence-Reviewer.md)               |
| Compatibility Policy    | Breaking changes, legacy layers         | Warn        | [Compatibility-Policy-Reviewer.md](Compatibility-Policy-Reviewer.md)   |
| Performance             | Algorithms, data structures             | Conditional | [Performance-Reviewer.md](Performance-Reviewer.md)                     |
| Concurrency             | Threading, synchronization              | Warn        | [Concurrency-Reviewer.md](Concurrency-Reviewer.md)                     |
| Corner Cases            | Real-world assumptions                  | Warn        | [Corner-Cases-Reviewer.md](Corner-Cases-Reviewer.md)                   |
| Accessibility           | UI/TUI accessibility                    | Warn        | [Accessibility-Reviewer.md](Accessibility-Reviewer.md)                 |

## Supervisor Policy

The supervisor treats review verdicts according to this policy:

- **Blocking streams** (fail blocks milestone): Security, Test Integrity, Goal Adherence
- **Conditionally blocking**: Performance (only if regression is obvious, benchmarks show regression, or unbounded resource growth)
- **Non-blocking**: All others (require measurement/justification before mandating refactors)

## Usage

Review agents are launched by the supervisor via the REST API:

```bash
POST /api/v1/sessions/{id}/reviews
{
  "agents": ["security", "test_integrity", "goal_adherence", "performance"],
  "base_ref": "main",
  "milestone": "M3"
}
```

See [Long-Horizon-Task-Execution.md](../Long-Horizon-Task-Execution.md) for full integration details.

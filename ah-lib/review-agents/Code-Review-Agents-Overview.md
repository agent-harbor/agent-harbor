---
title: Code Review Agents Overview
status: Draft
last_updated: 2025-12-13
---

# Code Review Agents

This directory contains prompt specifications for the automated code review agents used by Agent Harbor's [Long-Horizon Task Execution](../Long-Horizon-Task-Execution.md) system. These agents are launched at milestone boundaries to validate code quality, security, and correctness before the supervisor advances to the next milestone.

## Design Principles

1. **Fix, Don't Just Complain**: Agents are expected to reproduce issues and implement fixes directly in their isolated workspace.
2. **Narrow scope + explicit rubric**: Each agent has one job and a short checklist.
3. **Require evidence**: Agents must cite exact evidence and verify fixes (e.g., via regression tests).
4. **Standardized output schema**: Structured verdicts including `fixes_applied`.
5. **Calibrated severity**: Security and test integrity are blocking if unfixable.

## Shared Infrastructure

All review agents use the [Shared Review Harness](Shared-Review-Harness.md) as a prompt prefix, which establishes:

- Output schema (verdict, fixes_applied, blocking_issues, warnings)
- Evidence requirements
- Performance vs. maintainability rules

## Available Review Agents

| Agent                   | Focus                                   | Blocking (if unfixable) | Prompt File                                                            |
| ----------------------- | --------------------------------------- | ----------------------- | ---------------------------------------------------------------------- |
| Security                | Vulnerabilities, injection, auth bypass | Yes                     | [Security-Reviewer.md](Security-Reviewer.md)                           |
| Dependency Hygiene      | Outdated deps, supply chain risks       | Warn                    | [Dependency-Hygiene-Reviewer.md](Dependency-Hygiene-Reviewer.md)       |
| Idioms & Conventions    | Project style, ecosystem patterns       | No                      | [Idioms-Conventions-Reviewer.md](Idioms-Conventions-Reviewer.md)       |
| Duplication & DRY       | Code clones, repeated logic             | Warn                    | [Duplication-DRY-Reviewer.md](Duplication-DRY-Reviewer.md)             |
| Architecture & Layering | Module boundaries, cycles               | Warn                    | [Architecture-Layering-Reviewer.md](Architecture-Layering-Reviewer.md) |
| Test Integrity          | Test cheating, weakened assertions      | Yes                     | [Test-Integrity-Reviewer.md](Test-Integrity-Reviewer.md)               |
| Goal Adherence          | Milestone requirements match            | Yes                     | [Goal-Adherence-Reviewer.md](Goal-Adherence-Reviewer.md)               |
| Compatibility Policy    | Breaking changes, legacy layers         | Warn                    | [Compatibility-Policy-Reviewer.md](Compatibility-Policy-Reviewer.md)   |
| Performance             | Algorithms, data structures             | Conditional             | [Performance-Reviewer.md](Performance-Reviewer.md)                     |
| Concurrency             | Threading, synchronization              | Warn                    | [Concurrency-Reviewer.md](Concurrency-Reviewer.md)                     |
| Corner Cases            | Real-world assumptions                  | Warn                    | [Corner-Cases-Reviewer.md](Corner-Cases-Reviewer.md)                   |
| Accessibility           | UI/TUI accessibility                    | Warn                    | [Accessibility-Reviewer.md](Accessibility-Reviewer.md)                 |

## Supervisor Policy

The supervisor treats review verdicts according to this policy:

- **Fixed Issues**: Automatically merged if verification tests pass.
- **Unfixable Blocking Issues**: Implementation agent must revise (session halts or forks).
- **Warnings**: Logged but do not block milestone advancement unless excessive.

## Usage

Review agents are launched by the supervisor using `ah agent start` for isolation:

```bash
ah agent start --agent claude --prompt "Review code for security vulnerabilities..."
```

See [Long-Horizon-Task-Execution.md](../Long-Horizon-Task-Execution.md) for full integration details.

## Repository-Specific Review Agents

Projects can define custom review agents to enforce domain-specific rules.

### Directory Structure

Custom agents live in `.agents/reviewers/`:

```
.agents/reviewers/
├── migrations.md          # Prompt for "migrations" agent
├── api_contracts.md       # Prompt for "api_contracts" agent
└── branding.md            # Prompt for "branding" agent
```

### Configuration

Register them in `.agents/config.toml` (or `ah.toml`):

```toml
[[review_agents]]
name = "migrations"
model = "sonnet"
blocking = true
prompt_file = ".agents/reviewers/migrations.md"
trigger = "path:migrations/**"  # Only run if migrations changed

[[review_agents]]
name = "branding"
model = "haiku"
blocking = false
prompt_file = ".agents/reviewers/branding.md"
trigger = "always"
```

### Workflow Integration

Custom agents are automatically picked up by the supervisor's `ah review launch` command if configured. They use the same [Shared Review Harness](Shared-Review-Harness.md) and must follow the same JSON output schema.

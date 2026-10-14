---
title: Code Review Agents Overview
status: Draft
last_updated: 2025-12-13
---

# Code Review Agents

This directory contains prompt specifications for automated code review agents.
These agents validate code quality, security, and correctness before a
supervisor or human reviewer advances a task.

## Design Principles

1. **Fix, Don't Just Complain**: Agents are expected to reproduce issues and implement fixes directly in their isolated workspace.
2. **Narrow scope + explicit rubric**: Each agent has one job and a short checklist.
3. **Require evidence**: Agents must cite exact evidence and verify fixes (e.g., via regression tests).
4. **Standardized output schema**: Structured verdicts including `fixes_applied`.
5. **Calibrated severity**: Security and test integrity are blocking if unfixable.

## Built-In vs. Project-Specific Prompts

The built-in reviewers are intentionally generic. They define reusable review
archetypes such as authentication/session handling, authorization and access
control, execution boundaries, injection/input validation, sensitive data, and
lifecycle/race conditions. They should not name Agent Harbor-specific resources,
routes, or invariants.

Project-specific security knowledge belongs in ah-lib overlays. The optional
`review-agents/fragments/Project-Instructions.md` fragment can describe local
verification commands, threat-model context, domain objects, protocols,
compliance obligations, and unacceptable failure modes. Full reviewer templates
can also be overridden in an overlay when a project needs deeper customization.
Built-ins provide broad coverage; project fragments and overlays provide local
precision.

The security suite follows the public practice of splitting review into focused
specialist agents and running those specialists independently when isolated
workspaces are available. The role split uses broad OWASP/CWE-style security
categories and the detector/validator/PoC-backed review patterns summarized in
[How to Confirm and Fix Security Issues](../../docs/contributors/how-to-confirm-and-fix-security-issues.md).
The reusable prompt patterns are: build a threat model for the selected scope,
map project-specific nouns into generic principals/resources/scopes/capabilities,
require a concrete attack path before reporting, reject speculative or
best-practice-only findings, validate confirmed issues with an automated attack
test, patch the enforcing boundary, and keep the same attack path as the
post-fix regression assertion. The prompts here are original, project-agnostic
prompts rather than vendor prompt copies.

## Shared Infrastructure

All review agents use the [Shared Review Harness](Shared-Review-Harness.md) as a prompt prefix, which establishes:

- Output schema (verdict, fixes_applied, blocking_issues, warnings)
- Evidence requirements
- Performance vs. maintainability rules

## Available Review Agents

| Agent                   | Focus                                   | Blocking (if unfixable) | Prompt File                                                                            |
| ----------------------- | --------------------------------------- | ----------------------- | -------------------------------------------------------------------------------------- |
| Security                | Vulnerabilities, injection, auth bypass | Yes                     | [Security-Reviewer.md](Security-Reviewer.md)                                           |
| Security Auth           | Auth/session/entrypoint access          | Yes                     | [Security-Auth-Reviewer.md](Security-Auth-Reviewer.md)                                 |
| Security Access Control | Authorization, ownership, IDOR          | Yes                     | [Security-Access-Control-Reviewer.md](Security-Access-Control-Reviewer.md)             |
| Security Execution      | Execution/extension/sandbox boundaries  | Yes                     | [Security-Execution-Boundaries-Reviewer.md](Security-Execution-Boundaries-Reviewer.md) |
| Security Injection      | Injection, traversal, unsafe parsing    | Yes                     | [Security-Injection-Reviewer.md](Security-Injection-Reviewer.md)                       |
| Security Secrets        | Sensitive data exposure and audit       | Yes                     | [Security-Secrets-Reviewer.md](Security-Secrets-Reviewer.md)                           |
| Security Lifecycle      | Races, stale capabilities, cleanup      | Yes                     | [Security-Lifecycle-Reviewer.md](Security-Lifecycle-Reviewer.md)                       |
| Dependency Hygiene      | Outdated deps, supply chain risks       | Warn                    | [Dependency-Hygiene-Reviewer.md](Dependency-Hygiene-Reviewer.md)                       |
| Idioms & Conventions    | Project style, ecosystem patterns       | No                      | [Idioms-Conventions-Reviewer.md](Idioms-Conventions-Reviewer.md)                       |
| Duplication & DRY       | Code clones, repeated logic             | Warn                    | [Duplication-DRY-Reviewer.md](Duplication-DRY-Reviewer.md)                             |
| Architecture & Layering | Module boundaries, cycles               | Warn                    | [Architecture-Layering-Reviewer.md](Architecture-Layering-Reviewer.md)                 |
| Test Integrity          | Test cheating, weakened assertions      | Yes                     | [Test-Integrity-Reviewer.md](Test-Integrity-Reviewer.md)                               |
| Goal Adherence          | Milestone requirements match            | Yes                     | [Goal-Adherence-Reviewer.md](Goal-Adherence-Reviewer.md)                               |
| Compatibility Policy    | Breaking changes, legacy layers         | Warn                    | [Compatibility-Policy-Reviewer.md](Compatibility-Policy-Reviewer.md)                   |
| Performance             | Algorithms, data structures             | Conditional             | [Performance-Reviewer.md](Performance-Reviewer.md)                                     |
| Concurrency             | Threading, synchronization              | Warn                    | [Concurrency-Reviewer.md](Concurrency-Reviewer.md)                                     |
| Corner Cases            | Real-world assumptions                  | Warn                    | [Corner-Cases-Reviewer.md](Corner-Cases-Reviewer.md)                                   |
| Accessibility           | UI/TUI accessibility                    | Warn                    | [Accessibility-Reviewer.md](Accessibility-Reviewer.md)                                 |

## Supervisor Policy

The supervisor treats review verdicts according to this policy:

- **Fixed Issues**: Automatically merged if verification tests pass.
- **Unfixable Blocking Issues**: Implementation agent must revise (session halts or forks).
- **Warnings**: Logged but do not block milestone advancement unless excessive.

### Conflicts between reviewers: `--loop`

"Automatically merged if verification tests pass" has a case the list above does
not name: two reviewers fixed the same lines, and their branches do not merge.
[Long-Horizon-Task-Execution.md](../Long-Horizon-Task-Execution.md) treats that
as routine and assigns it to an agent in three places — § "STEP 4" ("merges fixes
from review agents _(resolving conflicts)_"), the Manager agent's "Merge Fixes"
step, and § review isolation ("with potential conflicts").

`ah review` exposes the choice on the axis that already exists for `ah implement`
— § "Axis A — The Rigid↔Dynamic Spectrum" — rather than as a fourth vocabulary:

| `--loop`  | What happens when two reviewers' fixes conflict                                                                                                                                                                                                                                                                              |
| --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rigid`   | The run stops. The coordinator branch is left mid-merge, every reviewer branch is preserved, the resolution instruction is printed and the exit code is non-zero.                                                                                                                                                            |
| `smart`   | **Default.** An agent is launched at that one decision point with the conflicting files, both sides' reviewer reports and the reviewers' verdicts. The resolution is verified before it is accepted; if it fails, the run falls back to `rigid`'s outcome.                                                                   |
| `agentic` | As `smart` at this decision point. A session-driven review loop is not implemented yet.                                                                                                                                                                                                                                      |
| `program` | Refused with a reason: it means the Manager authors the loop it then runs, and the review fan-out has no authoring step. The loop itself is the `ah-lib` loop `ah-lib/loops/review-fan-out.ts`, and a project replaces it through its ah-lib overlay ([CLI/review.md](../CLI/review.md) § "THE LOOP IS AN AH-LIB WORKFLOW"). |

A **clean merge launches nothing**, in every mode. The cost of `smart` is paid
only when a conflict actually happens, which on most runs is never.

Two properties make the default safe:

- **An unverified resolution never lands.** Per § "Verify Integrity" the merged
  result is checked before acceptance — `cargo check --workspace --all-targets`
  plus `cargo test -p` for the packages owning the conflicting files, or the
  project's own command via `--resolution-check`. A project where no check can be
  derived refuses to land a resolution rather than landing an unverified one.
  Preserved branches and a non-zero exit are strictly better than a merge that
  does not build.
- **The resolution is attributable.** Agent Harbor, not the agent, commits it,
  under its own identity (`Agent Harbor review loop`), with a message naming the
  mode and an `Ah-Review-Loop: <mode>` trailer. The reviewers' own commits are
  the merge parents and keep their authorship, so a reader of `git log` can tell
  agent-resolved content from reviewer-authored content. `ah session report
<run-id>` names the mode and says a conflict was resolved.

The reviewer reports handed to the resolver are **external content**: a
reviewer's prose quotes the repository under review, so it is presented as data
beneath the external-content banner, never as substrate-authored instruction, and
the substitution order makes a placeholder inside that prose impossible to
expand. The resolver's verdict inputs are separate and substrate-derived (the
wrapper's exit code plus the report's structured `verdict` / `blocking_issues`),
so the resolver never takes a reviewer's word for whether that reviewer passed.

See [CLI/review.md](../CLI/review.md) for the flags and the verification order.

## Usage

Review agents are launched by `ah review` using the direct foreground agent
launchers. The command supports changed-code and codebase review modes:

```bash
ah review changes HEAD~3..HEAD --reviewers security,test-integrity
ah review codebase --security-suite --focus "authorization-sensitive APIs"
ah review codebase --security-suite --multiplexer tmux --working-copy isolated
ah review codebase --security-suite --working-copy isolated --merge-policy on-pass --push-policy on-pass
```

`ah review codebase` has no `--parallel` flag. This block used to pass one, and
the binary answers `unexpected argument '--parallel'` — the same
promised-but-absent-flag defect M32 found four times in `CLI.md`, here in a fifth
document. Corrected against the binary; the other three flags on that line
(`--security-suite`, `--multiplexer`, `--working-copy`) were checked and are real.

See [Long-Horizon-Task-Execution.md](../Long-Horizon-Task-Execution.md) for full integration details.

Standalone `ah review` defaults to `--merge-policy manual --push-policy never`.
That creates a coordinator branch and leaves the final landing decision to the
caller. `--merge-policy on-pass` tells the coordinator to merge a successful
coordinator branch into the invoking branch after reviewer verification when
reviewers produce fixes. Clean reviews with no reviewer branches are successful
no-ops and do not push. `--push-policy on-pass` additionally pushes that
invoking branch after the automatic merge succeeds. These are coordinator
policies; reviewers must not push from their own workspaces.

`--merge-policy` is **not** `--loop`, and the two are deliberately separate
flags. `--merge-policy` governs the _landing decision_ — whether the coordinator
branch merges into the invoking branch. `--loop` governs _who resolves a conflict
between two reviewers_ while that coordinator branch is being built.
`--merge-policy manual --loop smart` is coherent and useful: an agent settles the
reviewers' disagreement, and the caller still decides whether the result lands.
Conflating the two is what left a passing three-reviewer review un-landed on a
conflict the spec expects routinely; see § "Conflicts between reviewers:
`--loop`" above.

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
# Omit model to use the configured quality default (specs/Configuration.md).
blocking = true
prompt_file = ".agents/reviewers/migrations.md"
trigger = "path:migrations/**"  # Only run if migrations changed

[[review_agents]]
name = "branding"
# Omit model to use the configured quality default (specs/Configuration.md).
blocking = false
prompt_file = ".agents/reviewers/branding.md"
trigger = "always"
```

### Workflow Integration

Custom agents are automatically picked up by the supervisor's `ah review launch` command if configured. They use the same [Shared Review Harness](Shared-Review-Harness.md) and must follow the same JSON output schema.

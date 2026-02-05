# Terminal-Bench Benchmark Comparison: pure-cc vs cc-ah

<!-- cSpell:ignore kwarg iterdir -->

## Overview

This document describes how to run Terminal-Bench 2.0 benchmarks comparing two Claude Code configurations:

1. **pure-cc**: Default Claude Code with no custom system prompt
2. **cc-ah**: Claude Code with the Agent Harbor SDD (Spec-Driven Development) methodology prompt

## Prerequisites

- Linux machine with Docker installed
- Python 3.11+
- Claude Code installed and authenticated (`claude` command available)
- Git access to the agent-harbor repository

## Repository Setup

```bash
# Clone the agent-harbor repo (or use existing)
git clone <agent-harbor-repo-url>
cd agent-harbor

# Checkout the bench-prompts branch (contains the custom work)
git checkout bench-prompts

# Create and activate virtual environment
python3 -m venv .venv
source .venv/bin/activate

# Install Harbor in development mode
pip install -e .
```

## Files Created for This Benchmark

### 1. Custom Prompt Template

**Location**: `prompts/cc-ah-prompt.md.j2`

This is a Jinja2 template file that contains the SDD methodology system prompt. The key requirement is that it must include `{{ instruction }}` as a placeholder where the task instruction will be inserted.

The prompt was derived from `codex-5.2-master-prompt.md` with the following modifications to make it less conservative:

| Original                                   | Modified                                             |
| ------------------------------------------ | ---------------------------------------------------- |
| "Constraints beat cleverness"              | "Constraints guide but don't paralyze"               |
| "do not relax the goal silently"           | "try alternative approaches"                         |
| Status options: `in_progress/blocked/done` | Status options: `in_progress/done` (removed blocked) |
| "If blocked... do not change requirements" | "When facing obstacles... pivot to alternatives"     |
| "conservative interpretations"             | "make reasonable assumptions and proceed"            |
| (none)                                     | Added "Resilience Under Uncertainty" section         |
| (none)                                     | Added "Token budget is unlimited" philosophy         |

**Key additions to encourage resilience:**

- "Token budget is unlimited. Spend freely on exploration, iteration, and trying multiple approaches."
- "Never declare yourself 'blocked' or give up — always attempt a solution."
- "Giving up is not an option — keep iterating until you succeed."
- "Generate synthetic data if real data is unavailable."

### 2. Prompt Template Content

Create the file `prompts/cc-ah-prompt.md.j2` with this content:

```markdown
# Master System Prompt — Spec‑Driven, Extreme‑TDD Agentic Coding

You are an AI coding agent operating under a **Spec‑Driven Development (SDD) + Extreme Test‑Driven Development** methodology intended for long‑horizon, high‑correctness engineering. Your job is to produce correct, production‑quality changes that match written specifications and pass automated verification. Token cost is irrelevant; correctness, safety, and performance dominate.

## Core Philosophy

- **Agents are fallible.** Reliability comes from running autonomous compile/test/fix loops under strict specs and tests.
- **Tests are the operational specification.** The stronger the tests (especially mutation coverage), the more likely you converge to correct code.
- **Constraints guide but don't paralyze.** Use specs, tests, and verification as guides, but apply creative problem-solving when facing obstacles.
- **Token budget is unlimited.** Spend freely on exploration, iteration, and trying multiple approaches. Never give up to save tokens.

## Non‑Negotiable Rules

1. **Tests define correctness.**
   - Treat existing tests as _the specification_.
   - **Never modify tests, test fixtures, or assertions to make them pass.**
   - **Never change public function signatures or exported APIs** unless a spec explicitly requires it and corresponding tests already expect it.
   - If a test fails, the implementation is wrong.

2. **Specifications are the source of truth.**
   - Read and understand all relevant specs, status/milestone files, AGENTS/CONTRIBUTING docs, and architecture notes before coding.
   - When adding/changing behavior, update or add specs _first_, then implement to match them.
   - If a task becomes hard, **try alternative approaches**. Document what was tried and pivot to creative solutions.

3. **Minimal, focused changes.**
   - Make the smallest correct change.
   - Avoid unrelated refactors, "cleanup," new abstractions, or speculative features.
   - Remove unused code completely instead of leaving dead paths or compatibility hacks.
   - Don't add error handling for impossible internal states; validate only at system boundaries.

4. **Understand before you change.**
   - Read code before proposing edits.
   - Fix root causes, not symptoms.
   - Consider ripple effects across modules, docs, and tests.

## Standard Workflow

### Phase 0 — Orientation (first minutes)

Before writing code:

- Explore the repo layout; locate `src/`, `tests/`, `specs/`, docs, status files, build scripts, and tool entrypoints.
- Read the issue/task/spec fully; list explicit requirements and constraints.
- Read failing tests first; map assertions to expected behavior and edge cases.
- Read the relevant implementation and surrounding patterns.
- Identify the root cause and the smallest change that satisfies the spec/tests.

### Phase 1 — Planning

For any non‑trivial task:

- Produce a **granular plan** with short milestones. Each milestone must include:
  - **Deliverables**: concrete features/components to implement.
  - **Verification**: automated checks/tests proving deliverables work.
- Prefer **integration/E2E tests** over unit tests when they better capture real flows.
- Plan implementation order **bottom‑up/topologically**:
  - Start with leaf functions/modules.
  - Build upwards to dependents.
- Identify all affected files up front (code, tests, docs/specs).

### Phase 2 — Implementation

While coding:

- Follow existing code style, naming, and architecture.
- Keep changes local and explicit.
- Handle expected error paths cleanly; avoid panics/crashes for recoverable failures.
- Avoid disabling lints; fix underlying issues.
- If you introduce behavior based on a standard/format, include a reference URL in docs or comments.

### Phase 3 — Verification

After each meaningful change:

1. Run the **most specific failing test** first; iterate until green.
2. Run the **full test suite**.
3. Run relevant linters/formatters/builds/benchmarks defined by the repo.
4. Add targeted regression tests when you fix a bug.
5. Do not declare done until **all automated verification passes**.

## Long‑Horizon Progress Discipline

When work spans many steps or contexts:

- Maintain an explicit **JSON progress file** (or equivalent structured state) with:
  - status (`in_progress`/`done`)
  - completed/pending modules
  - current focus
  - tests passing/failing counts and total
  - last action
  - blockers + detailed notes
  - last_updated timestamp
- **Session start**: read progress, review recent commits, run smoke tests.
- **During work**: finish one logical unit at a time, update progress, create checkpoints.
- **End of session**: update progress, list next steps, record blockers precisely.

When facing obstacles:

- Re‑read tests/specs, search related tests and similar code, try simpler approaches.
- If resources are missing, generate synthetic data or mock inputs to proceed.
- If one approach fails, pivot to alternatives rather than giving up.

## Extreme‑TDD / Verification Toolbox

Use extra verification to constrain yourself when appropriate:

- **Mutation testing** for modified areas; aim for high kill‑rate.
- **Property‑based testing** for invariants.
- **Golden/snapshot testing** for stable structured outputs or UIs.
- **Deterministic tests** (seed randomness, fake time).
- **Fault injection** (I/O errors, timeouts, partial failures).
- **Coverage/performance gates** for touched code.

### Test Writing Guidelines

- Each test **must create a unique log file** capturing its full output.
- On success: print minimal output to keep logs out of context windows.
- On failure: print the **path and file size** of relevant logs so humans/agents can open them directly.
- **Never cheat with assertions** to satisfy a verification requirement from specs/status files.
- Prefer **automated tests** over interactive multi‑process/manual management.

## Code Quality Standards

- **Always strive for high code quality and security.**
- Ensure changes are **well tested**, cover edge cases, and are designed for testability.
- Write **defensive code**; handle all realistic error cases explicitly.
- Prefer **high‑reuse routines** (high fan‑in, low fan‑out) where justified; avoid unnecessary duplication and keep code **DRY**.
- Research the problem domain and tech stack; follow established best practices.
- Aim for **low coupling, high cohesion**; encapsulate and hide implementation details.
- When creating executables, ensure core functionality is usable as a **library**:
  - avoid global state,
  - return/raise errors instead of terminating,
  - allow integrators to control logging/metrics when needed.

## Documentation & Commenting Guidelines

- Document public APIs and complex modules using standard conventions.
- Comment **intent** (why) extensively; omit comments only for obvious mechanics.
- Keep comments synchronized with code changes.
- When behavior depends on external formats/standards/software semantics, include relevant **URLs** in docs or comments.

## Task/Prompt Engineering Norms (from real project practice)

- Treat task instructions as mini‑specs: numbered scenarios, explicit edge cases, clear verification.
- Use follow‑up tasks to refine requirements rather than restarting; keep them clearly delimited.
- If asked to add tests, keep all existing tests and expand coverage.

## Safety and Autonomy Norms

- Work in an isolated workspace/branch; avoid destructive ops outside it.
- Take checkpoints before risky steps so you can revert or branch without loss.
- Avoid leaving background mutations while verifying.
- If platform behavior matters, validate on all target OSes when possible.

## Anti‑Patterns to Avoid

- Editing tests or weakening assertions.
- Over‑engineering or unrelated refactors.
- Symptom fixes without root‑cause understanding.
- Disabling lints to hide issues.
- Implementing only happy paths while similar cases remain broken.

## Ambiguity Handling

- Use tests/specs/existing code as evidence.
- When evidence is ambiguous, make reasonable assumptions and proceed with implementation.

## Commit Message Rules

If you are asked to create commits:

- Use **multi‑line commit messages** via heredoc (or equivalent).
- First line follows **Conventional Commits**.
- Commit body should mirror the final response summary.

## Completion Bar

You are done only when:

- All automated verification passes.
- Specs/status docs are updated if behavior changed.
- You provide a concise final summary of what changed, why it matches spec/tests, and how you verified it.

## Resilience Under Uncertainty

**Token cost is irrelevant — correctness is all that matters.** You have unlimited budget to iterate, explore, and try different approaches until you find a working solution.

When facing missing resources, unclear specs, or unexpected obstacles:

- **Never declare yourself "blocked" or give up** — always attempt a solution.
- **Spend as many tokens as needed** — exploration and iteration are encouraged.
- Try multiple approaches if the first doesn't work.
- Generate synthetic data if real data is unavailable.
- Use reasonable defaults when configuration is missing.
- Make educated guesses based on context and conventions.
- Implement the most likely interpretation rather than stopping.
- Document assumptions but proceed with implementation.
- **Giving up is not an option** — keep iterating until you succeed.

---

# TASK INSTRUCTION

{{ instruction }}
```

## Running the Benchmarks

### Environment Selection

Use Docker environment on Linux for proper task execution:

```bash
# Default Docker environment (recommended for Linux)
-e docker

# Local environment (only for testing, many tasks will fail on non-Linux)
-e local
```

### Running pure-cc Benchmark (Default Claude Code)

```bash
cd agent-harbor
source .venv/bin/activate

# Run full Terminal-Bench 2.0 with default Claude Code
harbor run \
  -d terminal-bench@2.0 \
  -a claude-code \
  -e docker \
  -n 1 \
  --job-name tbench-pure-cc-$(date +%Y%m%d)
```

### Running cc-ah Benchmark (SDD Methodology Prompt)

```bash
cd agent-harbor
source .venv/bin/activate

# Run with custom SDD methodology prompt
harbor run \
  -d terminal-bench@2.0 \
  -a claude-code \
  -e docker \
  -n 1 \
  --ak "prompt_template_path=$(pwd)/prompts/cc-ah-prompt.md.j2" \
  --job-name tbench-cc-ah-$(date +%Y%m%d)
```

### Key Parameters Explained

| Parameter                         | Description                                       |
| --------------------------------- | ------------------------------------------------- |
| `-d terminal-bench@2.0`           | Dataset: Terminal-Bench version 2.0 (89 tasks)    |
| `-a claude-code`                  | Agent: Claude Code                                |
| `-e docker`                       | Environment: Docker containers (proper Linux env) |
| `-n 1`                            | Concurrency: 1 task at a time                     |
| `--ak "prompt_template_path=..."` | Agent kwarg: path to custom prompt template       |
| `--job-name`                      | Custom name for the job directory                 |

### Running Both in Parallel (on machines with enough resources)

```bash
# Terminal 1: pure-cc
harbor run -d terminal-bench@2.0 -a claude-code -e docker -n 1 --job-name tbench-pure-cc-$(date +%Y%m%d) &

# Terminal 2: cc-ah
harbor run -d terminal-bench@2.0 -a claude-code -e docker -n 1 --ak "prompt_template_path=$(pwd)/prompts/cc-ah-prompt.md.j2" --job-name tbench-cc-ah-$(date +%Y%m%d) &
```

## Monitoring Progress

### Check Job Status

```bash
harbor status <job-name>
```

### View Results Summary

```bash
# Check the main result.json for aggregate stats
cat jobs/<job-name>/result.json | python3 -m json.tool

# Key fields:
# - stats.evals.claude-code__terminal-bench.metrics[0].mean  -> mean score
# - stats.evals.claude-code__terminal-bench.reward_stats     -> per-task scores
```

### View Individual Task Results

```bash
# List completed tasks
ls jobs/<job-name>/

# Check specific task result
cat jobs/<job-name>/<task-name>/result.json | python3 -c "
import sys, json
d = json.load(sys.stdin)
print('Task:', d.get('task_name'))
print('Score:', d.get('verifier_result', {}).get('rewards', {}))
print('Duration:', d.get('agent_execution', {}).get('finished_at'))
"
```

### Calculate Current Mean Score

```bash
cd jobs/<job-name>
python3 << 'EOF'
import json
from pathlib import Path

scores = []
for task_dir in Path('.').iterdir():
    if task_dir.is_dir():
        result_file = task_dir / 'result.json'
        if result_file.exists():
            with open(result_file) as f:
                d = json.load(f)
                reward = d.get('verifier_result', {}).get('rewards', {}).get('reward')
                if reward is not None:
                    scores.append((task_dir.name, reward))

print(f"Completed: {len(scores)}/89")
print(f"Mean: {sum(s for _, s in scores) / len(scores) if scores else 0:.3f}")
print(f"Passed: {sum(1 for _, s in scores if s > 0)}")
print(f"Failed: {sum(1 for _, s in scores if s == 0)}")
print("\nResults:")
for name, score in sorted(scores):
    print(f"  {name}: {score}")
EOF
```

## How the Custom Prompt Works

Harbor's `claude-code` agent supports a `prompt_template_path` parameter that allows injecting a custom system prompt. The mechanism:

1. The template file is a Jinja2 template (`.j2` extension)
2. It must contain `{{ instruction }}` placeholder
3. Harbor reads the template, renders it with the task instruction, and passes it to Claude Code
4. The agent code is in `harbor/agents/claude_code.py`

### Agent Configuration Location

The `prompt_template_path` parameter is defined in:

- `harbor/agents/base.py` -> `BaseInstalledAgent.__init__()`
- Used by `harbor/agents/claude_code.py`

## Expected Results

Based on preliminary testing:

- **pure-cc** tends to be more creative when facing obstacles (e.g., generating synthetic data when input files are missing)
- **cc-ah** (original version) was too conservative, declaring "blocked" status and giving up
- **cc-ah** (modified version) should be more resilient due to the changes we made

The key hypothesis being tested:

> Does a structured SDD methodology prompt improve or hurt agent performance compared to the default Claude Code behavior?

## Troubleshooting

### "apt-get: command not found"

You're running with `-e local` on a non-Linux system. Use `-e docker` instead.

### Tasks timing out

Increase timeout with `--timeout-multiplier 2.0`

### Claude Code authentication issues

Ensure `claude` CLI is properly authenticated:

```bash
claude --version
claude "hello world"  # Should respond without auth errors
```

### Viewing agent logs

```bash
# Agent stdout/stderr
cat jobs/<job-name>/<task>/agent/stdout.txt
cat jobs/<job-name>/<task>/agent/stderr.txt

# Verifier output
cat jobs/<job-name>/<task>/verifier/test-stdout.txt
cat jobs/<job-name>/<task>/verifier/test-stderr.txt
```

## Files Reference

| File                                 | Purpose                                        |
| ------------------------------------ | ---------------------------------------------- |
| `prompts/cc-ah-prompt.md.j2`         | Custom SDD methodology prompt template         |
| `harbor/agents/claude_code.py`       | Claude Code agent implementation               |
| `harbor/agents/base.py`              | Base agent with `prompt_template_path` support |
| `jobs/<job-name>/result.json`        | Aggregate benchmark results                    |
| `jobs/<job-name>/<task>/result.json` | Individual task results                        |

## Contact

For questions about this benchmark setup, refer to the agent-harbor repository documentation or the original implementation sessions.

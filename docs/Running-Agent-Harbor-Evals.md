# Running Agent Harbor Evals

This guide explains how to run AI coding agent benchmarks using Agent Harbor's evaluation infrastructure.

## Overview

Agent Harbor supports running several industry-standard benchmarks for evaluating AI coding agents:

| Benchmark              | Description                                              | Task Type             |
| ---------------------- | -------------------------------------------------------- | --------------------- |
| **SWE-bench**          | Princeton's benchmark for resolving real GitHub issues   | Bug fixes, features   |
| **SWE-bench Verified** | Human-validated subset of SWE-bench (500 tasks)          | Bug fixes, features   |
| **SWE-bench Pro**      | Scale AI's long-horizon benchmark (107+ lines, 4+ files) | Complex changes       |
| **Terminal-Bench**     | Stanford's benchmark for CLI agent tasks                 | Terminal operations   |
| **Commit0**            | Library generation from scratch                          | Full library creation |

## Prerequisites

1. **Nix development environment**: Enter the dev shell via `direnv allow` or `nix develop`
2. **Git submodules**: Should be auto-initialized by `.envrc`
3. **Build the `ah` binary**: Run `cargo build --bin ah` (or `just build-ah` if available)
4. **Docker**: Required for running isolated evaluation environments

## Installation

### Install All Benchmarks

```bash
just evals-install-deps
```

This creates separate virtual environments for each benchmark in `.venv-evals/` to avoid dependency conflicts:

```
.venv-evals/
├── swe-bench/       # SWE-bench and SWE-bench Pro
├── terminal-bench/  # Terminal-Bench
├── commit0/         # Commit0
└── harbor/          # Harbor framework
```

### Install Individual Benchmarks

```bash
just evals-install-swe-bench
just evals-install-terminal-bench
just evals-install-commit0
just evals-install-harbor
```

### Verify Installation

```bash
just evals-list
```

Expected output:

```
Available Benchmarks:
------------------------------------------------------------
  [✓] swe-bench            - Princeton's benchmark for resolving real GitHub issues
  [✓] swe-bench-verified   - Human-validated subset of SWE-bench (500 tasks)
  [✓] terminal-bench       - Stanford's benchmark for CLI agent tasks
  [✓] commit0              - Library generation from scratch benchmark
  [✓] swe-bench-pro        - Scale AI's long-horizon benchmark (107+ lines, 4+ files)
  [✓] harbor               - Terminal-Bench execution harness (for reference)
```

## Running Evaluations

### Quick Start

```bash
# List available tests for SWE-bench Verified
just evals-list-tests swe-bench-verified

# Run a specific SWE-bench Verified test with Claude
just evals-swe-bench-verified django__django-16379 --agent claude

# Run with a specific model
just evals-swe-bench-verified sympy__sympy-13480 --agent claude --model claude-sonnet-4-5
```

### General Syntax

```bash
just evals-run --benchmark <benchmark> --test <test_id> --agent <agent> [options]
```

### Available Agents

| Agent      | Default Model               | Provider   |
| ---------- | --------------------------- | ---------- |
| `claude`   | claude-sonnet-4-5           | Anthropic  |
| `codex`    | gpt-4.1                     | OpenAI     |
| `goose`    | claude-sonnet-4-5           | Anthropic  |
| `opencode` | anthropic/claude-sonnet-4-5 | OpenRouter |
| `gemini`   | gemini-2.5-pro              | Google     |

See [Anthropic model docs](https://platform.claude.com/docs/en/about-claude/models/overview) for available models.

## Running Specific Benchmarks

### SWE-bench

SWE-bench tests require specifying an instance ID in the format `{repo}__{issue_number}`:

```bash
# List available tests
just evals-list-tests swe-bench-verified

# Filter tests by repository
just evals-list-tests swe-bench-verified --filter django

# Run a specific test
just evals-swe-bench-verified django__django-16379 --agent claude

# Run from the full SWE-bench dataset (2294 tasks)
just evals-swe-bench sympy__sympy-20590 --agent claude
```

**Valid test instances** (from SWE-bench Verified - 500 human-validated tasks):

| Repository                  | Example Instance IDs                                                   |
| --------------------------- | ---------------------------------------------------------------------- |
| `django/django`             | `django__django-16379`, `django__django-15388`, `django__django-14787` |
| `sympy/sympy`               | `sympy__sympy-13480`, `sympy__sympy-12419`, `sympy__sympy-11618`       |
| `scikit-learn/scikit-learn` | `scikit-learn__scikit-learn-13779`, `scikit-learn__scikit-learn-13142` |
| `matplotlib/matplotlib`     | `matplotlib__matplotlib-23314`, `matplotlib__matplotlib-22711`         |
| `pytest-dev/pytest`         | `pytest-dev__pytest-7432`, `pytest-dev__pytest-5413`                   |
| `sphinx-doc/sphinx`         | `sphinx-doc__sphinx-8595`, `sphinx-doc__sphinx-7975`                   |
| `pallets/flask`             | `pallets__flask-4992`, `pallets__flask-4045`                           |
| `psf/requests`              | `psf__requests-3362`, `psf__requests-2317`                             |
| `astropy/astropy`           | `astropy__astropy-12907`, `astropy__astropy-13033`                     |
| `pydata/xarray`             | `pydata__xarray-4094`, `pydata__xarray-3364`                           |

**Finding more test IDs**:

- Use `just evals-list-tests <benchmark> --filter <keyword>` to search
- Browse online: <https://huggingface.co/datasets/princeton-nlp/SWE-bench_Verified>

### SWE-bench Pro

SWE-bench Pro uses the same syntax but includes more complex, multi-file tasks:

```bash
just evals-swe-bench-pro <test_id> --agent claude
```

### Terminal-Bench

Terminal-Bench evaluates agents on CLI tasks:

```bash
# Run with default settings
just evals-terminal-bench --agent claude

# Run a specific task
just evals-terminal-bench --test <task_name> --agent claude
```

### Commit0

Commit0 tests library generation from scratch:

```bash
# Set up the benchmark
just evals-commit0 --agent claude

# Run a specific library
just evals-commit0 --test <library_name> --agent claude
```

## Advanced Options

### Using `ah task` Mode

For full task management with branch creation and progress tracking:

```bash
just evals-task --benchmark swe-bench-verified --test django__django-16379 --agent claude
```

This uses `ah task` instead of `ah agent start`, which:

- Creates a dedicated git branch for the task
- Tracks progress and status
- Provides better isolation

### Specifying Models

Override the default model for any agent:

```bash
# Use a specific Claude model (see https://platform.claude.com/docs/en/about-claude/models/overview)
just evals-swe-bench-verified django__django-16379 --agent claude --model claude-opus-4-5

# Use a specific OpenAI model
just evals-swe-bench-verified django__django-16379 --agent codex --model gpt-4.1-mini
```

### Sandbox Options

Control the sandbox environment:

```bash
# Specify sandbox mode (for ah task)
just evals-task --benchmark swe-bench --test <test_id> --agent claude --sandbox local

# Sandbox options: local, devcontainer, disabled
```

### Filesystem Snapshots

Control snapshot behavior:

```bash
just evals-run --benchmark swe-bench --test <test_id> --agent claude --fs-snapshots zfs

# Options: auto, zfs, btrfs, agentharborfs, git, disable
```

### Working Copy Mode

```bash
just evals-run --benchmark swe-bench --test <test_id> --agent claude --working-copy cow-overlay

# Options: auto, cow-overlay, worktree, in-place
```

### Dry Run

Preview commands without executing:

```bash
just evals-dry-run --benchmark swe-bench-verified --test django__django-16379 --agent claude
```

### Verification

By default, after the agent generates a patch, SWE-bench verification runs automatically using Docker:

1. Builds a Docker image with the correct repo version and dependencies
2. Applies the agent's patch
3. Runs the test suite
4. Reports if the fix passes or fails

**Skip verification** (just generate the patch):

```bash
just evals-swe-bench-verified django__django-16379 --agent claude --skip-verify
```

**Custom verification timeout** (default: 1800 seconds = 30 min):

```bash
just evals-swe-bench-verified django__django-16379 --agent claude --verify-timeout 3600
```

**Requirements for verification:**

- Docker installed and running
- ~120GB free storage, 16GB RAM recommended
- x86_64 architecture (ARM/macOS will build images locally)

## Understanding Output

### Working Directory

Evaluations create timestamped directories in:

- `eval-runs/` (default)
- Or ZFS test filesystem if available (for CoW snapshots)

Each run directory contains:

```
eval-runs/swe-bench-verified-django__django-16379-20250101-120000/
├── repo/              # Cloned repository at the correct commit
├── instance.json      # Task metadata (problem statement, hints)
└── agent_patch.diff   # Generated patch (after completion)
```

### Exit Codes

| Code | Meaning            |
| ---- | ------------------ |
| 0    | Success            |
| 1    | Error (check logs) |

## Troubleshooting

### "datasets package not installed"

Run `just evals-install-deps` to install benchmark dependencies.

### "Virtual environment not found"

The venv for that benchmark hasn't been created. Run:

```bash
just evals-install-<benchmark>
```

### NixOS Dynamic Linking Errors

If you see errors like `libstdc++.so.6: cannot open shared object file`, reload your nix shell:

```bash
direnv reload
# or exit and re-enter the directory
```

This ensures the `LD_LIBRARY_PATH` is properly set for pip-installed packages with native extensions (numpy, pyarrow, etc.).

Some benchmarks (Terminal-Bench, Harbor) use `uv_build` which doesn't work on NixOS. These are automatically installed from PyPI instead of editable mode.

### Dependency Conflicts

Each benchmark uses its own virtual environment in `.venv-evals/<benchmark>/` to avoid conflicts. If you encounter issues, try reinstalling:

```bash
rm -rf .venv-evals/<benchmark>
just evals-install-<benchmark>
```

## Just Targets Reference

| Target                            | Description                          |
| --------------------------------- | ------------------------------------ |
| `evals-install-deps`              | Install all benchmark dependencies   |
| `evals-install-swe-bench`         | Install SWE-bench only               |
| `evals-install-terminal-bench`    | Install Terminal-Bench only          |
| `evals-install-commit0`           | Install Commit0 only                 |
| `evals-install-harbor`            | Install Harbor only                  |
| `evals-list`                      | List available benchmarks            |
| `evals-list-tests <benchmark>`    | List available tests for a benchmark |
| `evals-run`                       | Run evaluation (general)             |
| `evals-swe-bench <test>`          | Run SWE-bench test                   |
| `evals-swe-bench-verified <test>` | Run SWE-bench Verified test          |
| `evals-swe-bench-pro <test>`      | Run SWE-bench Pro test               |
| `evals-terminal-bench`            | Run Terminal-Bench                   |
| `evals-commit0`                   | Run Commit0                          |
| `evals-dry-run`                   | Preview commands                     |
| `evals-task`                      | Run with `ah task` mode              |

## Further Reading

Detailed benchmark documentation is available in `specs/Research/Evals/`:

- `SWE-bench.md` - SWE-bench details and dependencies
- `SWE-bench-Pro.md` - SWE-bench Pro specifics
- `Terminal-Bench.md` - Terminal-Bench architecture
- `Commit0.md` - Commit0 library generation benchmark
- `DPAI-Arena.md` - JetBrains DPAI Arena (future)
- `Cline-Bench.md` - Cline Bench initiative (future)

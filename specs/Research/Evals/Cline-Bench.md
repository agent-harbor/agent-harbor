# Cline Bench

## Overview

Cline Bench is a benchmark initiative from the Cline team (open-source coding agent) focused on creating high-fidelity evaluation environments derived from **real open-source development scenarios**. Unlike synthetic benchmarks, it captures actual engineering constraints from production codebases.

**Status**: Initiative announced November 2025; actively collecting tasks from community contributions.

## Key Information

| Property                   | Value                                                       |
| -------------------------- | ----------------------------------------------------------- |
| **Announcement**           | [Cline Blog](https://cline.bot/blog/cline-bench-initiative) |
| **GitHub Organization**    | <https://github.com/cline>e>                                |
| **Collection Method**      | Opt-in via Cline Provider                                   |
| **Repository Requirement** | Open-source only                                            |
| **Environment Format**     | Prime Intellect's Environments Hub specification            |

## Design Philosophy

### Why Real-World Tasks Matter

Cline Bench specifically addresses limitations of synthetic benchmarks:

- **Ambiguity**: Real tasks have incomplete context
- **Dependency friction**: Actual version conflicts and setup issues
- **Multi-step reasoning**: Complex problem decomposition
- **Iterative problem-solving**: Real debugging cycles

### Task Collection Methods

1. **Opt-in Usage**: Engineers using Cline Provider on open-source projects contribute tasks automatically

2. **Manual Contributions**: Direct submissions from engineers working on open-source repositories

3. **Commercial Open Source**: High-value problems from commercial OSS maintainers

## Task Structure

Each published task includes:

| Component                 | Description                         |
| ------------------------- | ----------------------------------- |
| **Starting Snapshot**     | Git commit hash of repository state |
| **Starting Prompt**       | Modified for evaluation fairness    |
| **Verification Criteria** | Automated tests to check completion |

Tasks follow the **Prime Intellect Environments Hub** specification for reproducibility.

## Benchmark Goals

### 1. Reliable Evaluation

Models tested on real engineering tasks rather than puzzles, providing accurate real-world capability assessment.

### 2. Open Scientific Progress

Standardized environments enable:

- Studying failure modes
- Identifying capability gaps
- Sharing improvement techniques

### 3. Training Data Generation

Each task provides:

- Clear initial state
- Starting prompt
- Verifiable end state

Suitable for supervised fine-tuning (SFT) and reinforcement learning (RL).

## Dependencies

### Estimated Dependencies

Since Cline Bench is an initiative rather than a released package, dependencies are inferred from Cline itself and the Environments Hub spec:

```python
# Expected dependencies (not confirmed)
dependencies = [
    # Cline core dependencies
    "vscode-extension-api",    # VS Code integration
    "typescript",              # Cline is TypeScript-based

    # Evaluation harness (likely)
    "docker",                  # Container isolation
    "git",                     # Repository management
    "pytest/jest/etc",         # Test runners

    # Environment specification
    # Prime Intellect Environments Hub format
]
```

### Cline Agent Requirements

The Cline agent itself requires:

- VS Code (extension-based)
- API keys for LLM providers
- Node.js runtime

## Nix Integration Assessment

### Difficulty: **Unknown (Low-Medium expected)**

### Current Status

- **No public repository yet** for the benchmark harness
- Task collection is ongoing
- Evaluation infrastructure not yet released

### Expected Integration Path

Once released, Cline Bench will likely require:

```nix
# Hypothetical Cline Bench environment
cline-bench-env = pkgs.mkShell {
  buildInputs = [
    pkgs.nodejs
    pkgs.docker
    pkgs.git
    # Language-specific toolchains as needed
    pkgs.python3
    pkgs.rustc
    pkgs.go
    # etc.
  ];
};
```

### Advantages for Nix Integration

1. **Open-source repositories**: All tasks come from OSS, likely with reproducible environments
2. **Standard format**: Prime Intellect's Environments Hub is designed for reproducibility
3. **Docker-based isolation**: Standard containerization approach

## Agent Harbor Integration Opportunities

1. **Repository-based tasks**: Agent Harbor's git workspace management aligns well

2. **Session recording**: Cline Bench's focus on real debugging cycles matches Agent Harbor's time-travel capability

3. **Multi-language support**: Real OSS projects span many languages - Agent Harbor's language-agnostic sandbox is beneficial

4. **Contribution pipeline**: Agent Harbor could integrate Cline Bench task collection for Agent Harbor users

## Comparison with Other Benchmarks

| Aspect          | Cline Bench           | SWE-bench     | Terminal-Bench |
| --------------- | --------------------- | ------------- | -------------- |
| **Task Source** | Real OSS usage        | GitHub issues | Curated tasks  |
| **Languages**   | Multi-language        | Python        | Multi-language |
| **Collection**  | Crowdsourced          | Historical    | Hand-crafted   |
| **Attribution** | Contributors credited | N/A           | N/A            |

## Community Participation

### Contributing Tasks

Engineers can contribute by:

1. Opting into Cline Provider on open-source projects
2. Working on open-source repositories with Cline
3. Submitting interesting engineering problems manually

### Attribution

- Contributors are directly credited if their task is selected
- Attribution can be removed on request
- Open science philosophy: inspect, reproduce, study

## Limitations

1. **Not yet released**: Benchmark harness not publicly available
2. **Open-source only**: No private repository tasks
3. **Cline-centric**: Currently focused on Cline Provider users
4. **Evolving specification**: Task format may change

## Current Status

- **November 2025**: Initiative announced
- **Ongoing**: Task collection from community
- **Future**: Public release of benchmark and harness

## References

- [Cline Bench Initiative Announcement](https://cline.bot/blog/cline-bench-initiative)
- [Cline GitHub Organization](https://github.com/cline)
- [LLM Benchmarks Overview (Cline Blog)](https://cline.bot/blog/llm-benchmarks)

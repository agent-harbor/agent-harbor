# Commit0

## Overview

Commit0 is a "from scratch" AI coding benchmark that challenges agents to rebuild entire Python libraries. Unlike patch-based benchmarks, Commit0 requires agents to generate complete library implementations from specifications and pass comprehensive unit test suites. This represents true **long-horizon** coding capability.

## Key Information

| Property           | Value                                                                                             |
| ------------------ | ------------------------------------------------------------------------------------------------- |
| **Repository**     | <https://github.com/commit-0/commit0>0>                                                           |
| **Website**        | <https://commit-0.github.io>o>                                                                    |
| **Paper**          | [arXiv:2412.01769](https://arxiv.org/abs/2412.01769) - "Commit0: Library Generation from Scratch" |
| **PyPI**           | <https://pypi.org/project/commit0/>/>                                                             |
| **License**        | MIT                                                                                               |
| **Python Version** | >=3.10                                                                                            |
| **Library Count**  | 57 Python libraries                                                                               |

## Benchmark Characteristics

### What Makes Commit0 Unique

1. **From-scratch generation**: Agents must write entire libraries, not just patches
2. **Long-horizon reasoning**: Requires considering many files, tests, and dependencies
3. **Interactive feedback**: Agents receive static analysis and execution feedback
4. **Comprehensive testing**: Libraries have full test suites and documentation

### Task Structure

Each task provides:

- API specification document
- Unit test suite
- Lint and type checking requirements
- Documentation describing expected behavior

## Current Performance (2025)

| Model                        | Easy Libraries | All Libraries |
| ---------------------------- | -------------- | ------------- |
| Without feedback             | 17%            | 6%            |
| With execution feedback      | 26%            | -             |
| State-of-the-art (iterative) | ~26%           | <10%          |

**Key insight**: No current agent can fully reproduce complete libraries.

## Dependencies

### Core Python Dependencies

```toml
requires-python = ">=3.10"
dependencies = [
    "ruff>=0.6.4",              # Fast Python linter
    "pre-commit>=3.8.0",        # Git hooks
    "typer>=0.12.0",            # CLI framework
    "docker>=7.1.0",            # Container management
    "fastcore>=1.7.8",          # Utility library
    "ghapi>=1.0.6",             # GitHub API
    "gitpython>=3.1.43",        # Git operations
    "pytest>=8.3.3",            # Testing framework
    "datasets==3.0.1",          # HuggingFace datasets (pinned)
    "modal>=0.66.26",           # Cloud execution
    "strenum>=0.4.15",          # String enums
    "e2b-code-interpreter>=1.0.4", # E2B sandbox
    "python-dotenv>=1.0.1",     # Environment config
]
```

### Agent Dependencies (Optional)

```toml
[project.optional-dependencies]
agent = [
    "import-deps>=0.3.0",       # Import analysis
    "PyMuPDF>=1.24.5",          # PDF processing
    "aider-chat",               # Aider agent (custom fork)
]
```

### Custom Dependencies

```toml
[tool.uv.sources]
# Uses a custom fork of aider
aider-chat = { git = "https://github.com/wenting-zhao/aider.git" }
```

### Build System

```toml
[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"
```

## CLI Commands

```bash
# Setup - clone repository split
commit0 setup

# Build the chosen split
commit0 build

# Get tests for a repository
commit0 get-tests

# Run tests on a repository
commit0 test

# Evaluate the chosen split
commit0 evaluate
```

## Nix Integration Assessment

### Difficulty: **Medium**

### Nixpkgs Availability

| Dependency           | In nixpkgs | Notes                            |
| -------------------- | ---------- | -------------------------------- |
| ruff                 | ✅         | `ruff` or `python3Packages.ruff` |
| typer                | ✅         | `python3Packages.typer`          |
| docker               | ✅         | System + Python package          |
| gitpython            | ✅         | `python3Packages.GitPython`      |
| pytest               | ✅         | `python3Packages.pytest`         |
| datasets             | ✅         | `python3Packages.datasets`       |
| modal                | ❌         | Not in nixpkgs                   |
| e2b-code-interpreter | ❌         | Not in nixpkgs                   |
| fastcore             | ✅         | `python3Packages.fastcore`       |
| ghapi                | ✅         | `python3Packages.ghapi`          |
| PyMuPDF              | ✅         | `python3Packages.pymupdf`        |
| aider-chat           | ❌         | Custom fork, not in nixpkgs      |

### Integration Challenges

1. **Cloud execution dependencies**: Both `modal` and `e2b-code-interpreter` are cloud sandbox services not in nixpkgs

2. **Custom aider fork**: The benchmark uses a forked version of aider-chat, requiring:

   ```nix
   aider-fork = pkgs.python3Packages.buildPythonPackage {
     pname = "aider-chat";
     src = pkgs.fetchFromGitHub {
       owner = "wenting-zhao";
       repo = "aider";
       # ... version info
     };
   };
   ```

3. **Pinned datasets version**: `datasets==3.0.1` is version-pinned, may conflict with other benchmarks

### Recommended Nix Approach

```nix
# Commit0 local execution
commit0-env = pkgs.python3.withPackages (ps: [
  ps.ruff
  ps.pre-commit
  ps.typer
  ps.docker
  ps.fastcore
  ps.ghapi
  ps.GitPython
  ps.pytest
  ps.datasets
  ps.python-dotenv
  # Optional for agent mode:
  ps.pymupdf
  # Custom derivations needed for: modal, e2b, aider-fork
]);
```

### Local-Only Mode

Commit0 can run locally without cloud services by:

1. Using Docker for isolation
2. Skipping Modal-based parallelization
3. Running tests locally

## Agent Harbor Integration Opportunities

1. **Sandbox for library development**: Agent Harbor can provide isolated environments for agents to build libraries without affecting the host

2. **Multi-file editing support**: Commit0 requires generating many files - Agent Harbor's workspace management is well-suited

3. **Iterative feedback loop**: Agent Harbor's session recording could capture the iterative development process for analysis

4. **Test parallelization**: Agent Harbor's multi-agent capability could run tests across different library splits in parallel

5. **Time-travel for debugging**: When agents produce failing tests, session forking allows replaying with different approaches

## Evaluation Workflow

```
┌─────────────────┐
│  Specification  │
│    Document     │
└────────┬────────┘
         │
         ▼
┌─────────────────┐
│   Agent (e.g.   │
│  aider, Claude) │
└────────┬────────┘
         │
         ▼
┌─────────────────┐     ┌─────────────────┐
│  Generated      │────▶│  Static         │
│  Library Code   │     │  Analysis       │
└────────┬────────┘     └─────────────────┘
         │
         ▼
┌─────────────────┐
│   Unit Tests    │
│   Execution     │
└────────┬────────┘
         │
         ▼
┌─────────────────┐
│   Pass Rate     │
│   Metrics       │
└─────────────────┘
```

## Supported Agent Frameworks

Currently only **aider** is officially supported for agent-based evaluation, though the interactive CLI allows manual testing with any agent.

## Limitations

1. **Python-only**: Limited to Python libraries, may not generalize to other languages
2. **Well-specified requirements**: Requires detailed API documentation and comprehensive test suites
3. **No partial credit**: Tasks are pass/fail based on test results

## References

- [Commit0 Documentation](https://commit-0.github.io/)
- [Research Paper (arXiv)](https://arxiv.org/abs/2412.01769)
- [OpenReview Discussion](https://openreview.net/forum?id=MMwaQEVsAg)

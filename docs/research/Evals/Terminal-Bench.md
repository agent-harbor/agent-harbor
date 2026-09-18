# Terminal-Bench

## Overview

Terminal-Bench is a benchmark developed by Stanford University and Laude Institute for evaluating AI agents' ability to complete complex, end-to-end tasks in terminal environments. Unlike one-shot code generation benchmarks, it measures agents' capabilities in planning, executing, and recovering across multi-step CLI workflows.

**High relevance to Agent Harbor**: This benchmark directly aligns with Agent Harbor's sandboxed CLI execution model.

## Key Information

| Property              | Value                                                 |
| --------------------- | ----------------------------------------------------- |
| **Repository**        | <https://github.com/laude-institute/terminal-bench>h> |
| **Website**           | <https://www.tbench.ai>i>                             |
| **Harness Framework** | <https://github.com/laude-institute/harbor>r>         |
| **License**           | Apache-2.0                                            |
| **Python Version**    | >=3.12                                                |
| **Task Count**        | ~80+ (Core v0.1.1), ~100 total (beta)                 |

## Task Categories

| Category           | Description                                 |
| ------------------ | ------------------------------------------- |
| Coding             | Code compilation, debugging, implementation |
| Build/Test         | Dependency management, test execution       |
| Data/ML            | ML workflows, data processing               |
| Systems/Networking | System configuration, networking tasks      |
| Security           | Security-related operations                 |
| Core CLI           | Filesystem operations, process management   |

## Architecture

Terminal-Bench consists of two main components:

1. **Task Dataset**: Collection of tasks with:
   - English instruction
   - Test script for verification
   - Oracle (reference) solution

2. **Execution Harness**: Connects language models to sandboxed terminal environments via the **Harbor** framework (note: separate project from Agent Harbor).

## Dependencies

### Core Python Dependencies

```toml
requires-python = ">=3.12"
dependencies = [
    "anthropic>=0.45.2",       # Anthropic API client
    "asciinema>=2.4.0",        # Terminal recording
    "boto3>=1.37.13",          # AWS SDK
    "docker>=7.1.0",           # Container management
    "openai>=1.59.9",          # OpenAI API client
    "pandas>=2.2.0",           # Data analysis
    "psycopg2-binary>=2.9.9",  # PostgreSQL driver
    "sqlalchemy>=2.0.25",      # SQL toolkit
    "streamlit>=1.31.1",       # Dashboard UI
    "tenacity>=9.0.0",         # Retry logic
    "tqdm>=4.67.1",            # Progress bars
    "ruamel-yaml>=0.18.10",    # YAML parsing
    "pyyaml>=6.0.0",           # YAML support
    "tabulate>=0.9.0",         # Table formatting
    "mcp>=1.7.0",              # Model Context Protocol
    "litellm>=1.67.5",         # Multi-LLM interface
    "pydantic>=2.10.5",        # Data validation
    "supabase>=2.15.1",        # Supabase client
    "inquirer>=3.4.0",         # Interactive prompts
    "typer>=0.16.0",           # CLI framework
    "jinja2>=3.1.0",           # Templating
]
```

### Build System

```toml
[build-system]
requires = ["uv_build>=0.7.20,<0.8.0"]
build-backend = "uv_build"
```

### Docker Base Images

Terminal-Bench provides pre-built Docker images:

- `ghcr.io/laude-institute/t-bench/ubuntu-24-04:latest`
- `ghcr.io/laude-institute/t-bench/python-3-13:latest`
- `ghcr.io/laude-institute/t-bench/deveval:latest`

Each task has its own Dockerfile (240+ Dockerfiles in the repository).

## Harbor Framework (Execution Harness)

The separate **Harbor** framework (`laude-institute/harbor`) is the official harness for running Terminal-Bench 2.0:

```toml
dependencies = [
    "pydantic>=2.11.7",
    "shortuuid>=1.0.13",
    "typer>=0.16.0",
    "requests>=2.32.4",
    "pyyaml>=6.0.2",
    "rich>=14.1.0",
    "toml>=0.10.2",
    "tenacity>=9.1.2",
    "openai<1.100.0",
    "python-dotenv>=1.1.1",
    "litellm>=1.79.0",
    "jinja2>=3.1.6",
    "dirhash>=0.5.0",
    "e2b>=2.4.2",               # E2B cloud sandboxes
    "modal>=1.2.1",             # Modal cloud execution
    "datasets>=4.4.1",          # HuggingFace datasets
    "runloop-api-client>=0.64.0", # Runloop integration
    "daytona>=0.121.0",         # Daytona dev environments
]
```

## Nix Integration Assessment

### Difficulty: **Medium-High**

### Nixpkgs Availability

| Dependency | In nixpkgs | Notes                                    |
| ---------- | ---------- | ---------------------------------------- |
| anthropic  | ✅         | `python3Packages.anthropic`              |
| docker     | ✅         | System + Python package                  |
| openai     | ✅         | `python3Packages.openai`                 |
| pandas     | ✅         | `python3Packages.pandas`                 |
| streamlit  | ✅         | `python3Packages.streamlit`              |
| litellm    | ⚠️         | May need version pinning                 |
| mcp        | ❌         | Not in nixpkgs, custom derivation needed |
| supabase   | ❌         | Not in nixpkgs, custom derivation needed |
| e2b        | ❌         | Not in nixpkgs (cloud sandbox service)   |
| modal      | ❌         | Not in nixpkgs                           |
| daytona    | ❌         | Not in nixpkgs                           |

### Integration Challenges

1. **Python 3.12+ requirement**: Terminal-Bench requires Python 3.12+, which is available in recent nixpkgs

2. **Cloud service dependencies**: Multiple cloud sandbox integrations (e2b, modal, daytona) are not in nixpkgs. Options:
   - Package them as custom derivations
   - Use only local Docker execution
   - Create overlay with missing packages

3. **MCP (Model Context Protocol)**: The `mcp` package is not in nixpkgs and represents a newer protocol

4. **Per-task Dockerfiles**: 240+ task-specific Dockerfiles need Docker runtime

### Recommended Nix Approach

```nix
# Terminal-Bench local execution (without cloud services)
terminal-bench-local = pkgs.python312.withPackages (ps: [
  ps.anthropic
  ps.asciinema
  ps.boto3
  ps.docker
  ps.openai
  ps.pandas
  ps.sqlalchemy
  ps.streamlit
  ps.tenacity
  ps.tqdm
  ps.pyyaml
  ps.tabulate
  ps.pydantic
  ps.typer
  ps.jinja2
  # Custom derivations needed for: mcp, supabase, litellm
]);
```

For full functionality, a custom overlay would be needed:

```nix
# Example overlay structure
overlays.terminal-bench = final: prev: {
  python3Packages = prev.python3Packages // {
    mcp = final.python3Packages.buildPythonPackage { /* ... */ };
    supabase = final.python3Packages.buildPythonPackage { /* ... */ };
  };
};
```

## Agent Harbor Integration Opportunities

Terminal-Bench is **highly aligned** with Agent Harbor's capabilities:

1. **Replace Docker isolation**: Agent Harbor's sandbox can provide the isolated terminal environment
2. **Native CLI agent support**: Terminal-Bench evaluates CLI agents that Agent Harbor already supports (Claude Code, Codex, etc.)
3. **Session recording**: Both systems support terminal session recording (asciinema)
4. **Time-travel debugging**: Agent Harbor's session forking could enable replaying failed Terminal-Bench tasks
5. **Multi-OS validation**: Agent Harbor could run Terminal-Bench tasks across Linux/macOS/Windows

### Potential Integration Architecture

```
                    ┌─────────────────┐
                    │  Terminal-Bench │
                    │    Task Suite   │
                    └────────┬────────┘
                             │
                    ┌────────▼────────┐
                    │  Agent Harbor   │
                    │    Sandbox      │
                    └────────┬────────┘
                             │
          ┌──────────────────┼──────────────────┐
          │                  │                  │
   ┌──────▼──────┐   ┌──────▼──────┐   ┌──────▼──────┐
   │ Claude Code │   │    Codex    │   │   Goose    │
   └─────────────┘   └─────────────┘   └─────────────┘
```

## Current Performance (2025)

| Agent                | Terminal-Bench 2.0 |
| -------------------- | ------------------ |
| Codex CLI (GPT-5)    | 49.6%              |
| Claude Sonnet 4.5    | ~45%               |
| Other GPT-5 variants | ~45%               |

## Usage

```bash
# Install
uv tool install terminal-bench
# or
pip install terminal-bench

# Run evaluation
tb run \
    --agent terminus \
    --model anthropic/claude-3-7-latest \
    --dataset-name terminal-bench-core \
    --dataset-version 0.1.1 \
    --n-concurrent 8
```

## References

- [Terminal-Bench Documentation](https://www.tbench.ai/docs)
- [Task Gallery](https://www.tbench.ai/tasks)
- [Harbor Framework](https://github.com/laude-institute/harbor)
- [VentureBeat: Terminal-Bench 2.0 Launch](https://venturebeat.com/ai/terminal-bench-2-0-launches-alongside-harbor-a-new-framework-for-testing)

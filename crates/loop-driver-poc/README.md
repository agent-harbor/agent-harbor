# Loop Driver PoC

A standalone Rust binary that orchestrates AI coding agents via ACP (Agent Communication Protocol) for long-horizon software development tasks.

## Overview

The Loop Driver supports three operation modes:

| Mode   | Description                | Use Case                       |
| ------ | -------------------------- | ------------------------------ |
| **M0** | Single task execution      | Quick one-off tasks            |
| **M1** | Status file execution      | Milestone-based development    |
| **M2** | Full loop with coordinator | Autonomous multi-step projects |

## Quick Start

```bash
# Build the binary
cargo build -p loop-driver-poc

# M0: Simple task
./"${CARGO_TARGET_DIR:-target}"/debug/loop-driver-poc \
  --workspace /tmp/my-project \
  --task "Create a hello world Python script"

# M1: Execute a milestone from status file
./"${CARGO_TARGET_DIR:-target}"/debug/loop-driver-poc \
  --workspace /tmp/my-project \
  --status-file /tmp/my-project/project.status.org

# M2: Full autonomous loop
./"${CARGO_TARGET_DIR:-target}"/debug/loop-driver-poc \
  --workspace /tmp/my-project \
  --status-file /tmp/my-project/project.status.org \
  --run-loop
```

## Operation Modes

### M0: Single Task Mode

Execute a single coding task with automatic verification.

```bash
loop-driver-poc \
  --workspace /tmp/my-workspace \
  --task "Implement a calculator with add and subtract functions"
```

**What happens:**

1. Launches the AI agent (default: `opencode-local acp`)
2. Sends the task prompt
3. Monitors for completion (via ACP `stopReason: "end_turn"`)
4. Runs automatic verification (tests, file checks)
5. Captures all evidence to timestamped output directory

### M1: Status File Mode

Execute the current milestone from a status file (org-mode format).

```bash
loop-driver-poc \
  --workspace /tmp/task-tracker \
  --status-file /tmp/task-tracker/project.status.org
```

**What happens:**

1. Parses the status file to find the current milestone
2. Generates a detailed implementation prompt including:
   - Milestone description and deliverables
   - Verification commands
   - Project context
3. Launches the agent with the generated prompt
4. Monitors for completion
5. Runs verification and captures evidence

### M2: Full Loop Mode

Run a complete Implementation → Coordinator loop for autonomous development.

```bash
loop-driver-poc \
  --workspace /tmp/task-tracker \
  --status-file /tmp/task-tracker/project.status.org \
  --run-loop
```

**What happens:**

1. **Implementation Phase**: Executes the current milestone (same as M1)
2. **Evidence Flush**: Writes all artifacts to disk
3. **Coordinator Phase**: Launches a second agent to:
   - Review the implementation against requirements
   - Analyze test results and verification status
   - Decide next steps (continue, retry, or flag for human review)
4. Captures coordinator analysis for review

## Status File Format

The loop driver reads org-mode status files (`*.status.org`). See [Status-Files.md](../../specs/Status-Files.md) for the full specification.

**Minimal example:**

```org
#+TITLE: My Project Status

* Document
  :PROPERTIES:
  :current_milestone: M1
  :END:

* Milestones

** M1: Initial Setup
   :PROPERTIES:
   :status: planned
   :END:

   Create the basic project structure.

*** Deliverables
    - [ ] Create src/ directory
    - [ ] Add main.py with hello world

*** Verification
    python main.py
```

**Key properties:**

- `current_milestone`: Which milestone to execute (e.g., `M1`)
- `status`: Milestone status (`planned`, `in_progress`, `completed`, `blocked`)

## Safety Guards

The loop driver includes safety guards that refuse to run unless the workspace is in an allowed test filesystem location:

| Allowed Path                | Description                |
| --------------------------- | -------------------------- |
| `/AH_test_zfs/`             | ZFS test dataset           |
| `/tmp/`                     | System temporary directory |
| `$TMPDIR/`                  | User's temporary directory |
| `{project_root}/test-runs/` | Project-local test runs    |

This prevents accidental modification of production code. Use `--skip-safety` to override (dangerous, for testing only).

## Sandbox Execution

The loop driver can execute agent terminal commands in a Linux namespace sandbox for enhanced security. When sandbox mode is enabled, commands run with filesystem isolation, optional network restrictions, and resource limits.

### Enabling Sandbox Mode

```bash
# Basic sandbox execution
loop-driver-poc \
  --workspace /tmp/project \
  --task "Build the project" \
  --sandbox

# Sandbox with network access (e.g., for npm install)
loop-driver-poc \
  --workspace /tmp/project \
  --task "Install dependencies and run tests" \
  --sandbox \
  --allow-network

# Static mode with explicit read-write paths
loop-driver-poc \
  --workspace /tmp/project \
  --task "Generate documentation" \
  --sandbox \
  --sandbox-mode static \
  --mount-rw /home/user/.cache
```

### Sandbox Modes

| Mode        | Description                                                             |
| ----------- | ----------------------------------------------------------------------- |
| **dynamic** | Interactive allow-list with approval prompts for first access (default) |
| **static**  | Read-only view with pre-configured blacklists; no interactive gating    |

### Sandbox Flags

| Flag              | Description                                                                   |
| ----------------- | ----------------------------------------------------------------------------- |
| `--sandbox`       | Run the agent's terminal commands and the verification command in the sandbox |
| `--allow-network` | Allow internet egress via slirp4netns (default: loopback-only)                |
| `--sandbox-mode`  | Sandbox mode: `dynamic` or `static` (default: `dynamic`)                      |
| `--mount-rw`      | Additional read-write mount path (can be specified multiple times)            |
| `--overlay`       | Overlay mount path for copy-on-write (can be specified multiple times)        |

### Example: Sandboxed Development Task

```bash
# Run a development task with sandbox isolation
# - Network access for package downloads
# - Read-write access to cargo cache
# - Overlay for /usr/local modifications
RUST_LOG=info loop-driver-poc \
  --workspace /tmp/rust-project \
  --task "Add a new feature with tests" \
  --sandbox \
  --allow-network \
  --mount-rw /home/user/.cargo \
  --overlay /usr/local
```

### Requirements

Sandbox execution requires:

- Linux operating system
- User namespace support (typically available on modern Linux kernels)
- For network access: slirp4netns utility

## Evidence Collection

All session artifacts are captured to a timestamped directory:

```
test-runs/loop-driver-runs/{timestamp}_{milestone}/
├── 01_task_prompt.txt          # Prompt sent to implementation agent
├── 02_acp_transcript.jsonl     # All ACP protocol messages
├── 03_agent_stdout.txt         # Captured stdout
├── 04_agent_stderr.txt         # Captured stderr
├── 05_workspace_diff.patch     # Git diff of changes
├── 06_exit_status.json         # Exit code and reason
├── 07_auto_verification.json   # Test results
├── 08_status_file_before.org   # Status file snapshot (before)
├── 09_status_file_after.org    # Status file snapshot (after)
├── 11_coordinator_prompt.txt   # Prompt sent to coordinator (M2 only)
├── 12_coordinator_transcript.jsonl  # Coordinator ACP messages (M2 only)
├── 13_coordinator_output.txt   # Coordinator decision (M2 only)
└── REVIEW_THIS.md              # Human-readable summary
```

## Supported ACP Agents

The loop driver supports multiple ACP-compatible agents:

| Type         | Command               | Description                           |
| ------------ | --------------------- | ------------------------------------- |
| `opencode`   | opencode-local acp    | OpenCode agent (default)              |
| `codex`      | codex-acp             | OpenAI Codex via nix-ai-tools wrapper |
| `claude`     | claude-code-acp       | Claude Code via nix-ai-tools wrapper  |
| `goose`      | goose acp             | Block's Goose agent                   |
| `mock-agent` | mock-agent --mode acp | Mock agent for testing                |

Use `--agent-type` to select a predefined agent, or `--agent-cmd` for custom agents.

## CLI Reference

```
Usage: loop-driver-poc [OPTIONS] --workspace <WORKSPACE>

Options:
  -w, --workspace <WORKSPACE>      Workspace directory for the agent
  -t, --task <TASK>                Task prompt (M0 mode)
  -s, --status-file <STATUS_FILE>  Status file to execute (M1/M2 mode)
      --run-loop                   Run full loop with coordinator (M2 mode)
      --timeout <TIMEOUT>          Timeout in seconds [default: 600]

Agent Selection:
      --agent-type <TYPE>          Agent type: opencode, codex, claude, goose, mock-agent
                                   [default: opencode]
      --agent-cmd <CMD>            Custom agent command (overrides --agent-type)
      --coordinator-agent-type <TYPE>
                                   Coordinator agent type (M2 mode, defaults to --agent-type)
      --coordinator-agent-cmd <CMD>
                                   Custom coordinator command (M2 mode)

Sandbox Configuration:
      --sandbox                    Enable sandbox execution for terminal commands
      --allow-network              Allow network access in sandbox (requires --sandbox)
      --sandbox-mode <MODE>        Sandbox mode: dynamic or static [default: dynamic]
                                   (requires --sandbox)
      --mount-rw <PATH>            Additional read-write mount paths (repeatable)
                                   (requires --sandbox)
      --overlay <PATH>             Overlay mount paths for copy-on-write (repeatable)
                                   (requires --sandbox)

Safety:
      --skip-safety                Skip safety validation (DANGEROUS)
  -h, --help                       Print help
  -V, --version                    Print version
```

## Environment Variables

- `RUST_LOG`: Set logging level (e.g., `RUST_LOG=info` or `RUST_LOG=debug`)

## Examples

### Example 1: Quick Task with Default Agent (OpenCode)

```bash
# Create workspace
mkdir -p /tmp/calculator && cd /tmp/calculator && git init

# Run simple task with default agent
RUST_LOG=info loop-driver-poc \
  --workspace /tmp/calculator \
  --task "Create a Python calculator with add, subtract, multiply, divide functions"

# Review results
cat test-runs/loop-driver-runs/*/REVIEW_THIS.md
```

### Example 2: Task with Claude Code

```bash
# Run task with Claude Code agent
RUST_LOG=info loop-driver-poc \
  --workspace /tmp/project \
  --task "Create a REST API with Flask" \
  --agent-type claude
```

### Example 3: Milestone Development with Codex

```bash
# Copy test fixture
cp -r test-fixtures/task-tracker /tmp/task-tracker

# Execute current milestone with Codex
RUST_LOG=info loop-driver-poc \
  --workspace /tmp/task-tracker \
  --status-file /tmp/task-tracker/task-tracker.status.org \
  --agent-type codex

# Check verification results
cat test-runs/loop-driver-runs/*/07_auto_verification.json
```

### Example 4: Full Loop with Different Agents

```bash
# Use Claude for implementation, OpenCode for coordination
RUST_LOG=info loop-driver-poc \
  --workspace /tmp/task-tracker \
  --status-file /tmp/task-tracker/task-tracker.status.org \
  --run-loop \
  --agent-type claude \
  --coordinator-agent-type opencode \
  --timeout 900

# Review coordinator analysis
cat test-runs/loop-driver-runs/*/13_coordinator_output.txt
```

### Example 5: Custom Agent Command

```bash
# Use a custom ACP-compatible agent
RUST_LOG=info loop-driver-poc \
  --workspace /tmp/project \
  --task "Implement feature X" \
  --agent-cmd "my-custom-agent --acp-mode --model gpt-5"
```

## Automatic Verification

After task completion, the loop driver automatically runs verification:

1. **Tests**: Runs test command from the milestone's `*** Verification` section
2. **File checks**: Verifies expected files exist (README, tests directory)
3. **Status validation**: Checks status file structure is valid

Results are captured in `07_auto_verification.json`.

## Architecture

```
src/
├── main.rs             # CLI interface, M0 orchestration
├── agent_type.rs       # ACP agent type definitions (opencode, codex, claude, etc.)
├── session.rs          # M1 mode: status file execution
├── loop_driver.rs      # M2 mode: full loop orchestration
├── coordinator.rs      # Coordinator agent for M2
├── supervisor.rs       # Supervisor for multi-iteration loops
├── review_runner.rs    # Sequential review execution
├── parallel_reviews.rs # Parallel review fallback
├── acp_extensions.rs   # Harbor ACP extensions (snapshots, branches)
├── status_file.rs      # Status file parser
├── prompt.rs           # Prompt generation
├── evidence.rs         # Evidence capture and artifacts
├── verification.rs     # Automatic verification
└── safety.rs           # Test filesystem validation
```

## Development

```bash
# Run tests
cargo test -p loop-driver-poc

# Run linter
cargo clippy -p loop-driver-poc -- -D warnings

# Build release
cargo build -p loop-driver-poc --release
```

## Troubleshooting

### Agent times out

Increase the timeout for complex tasks:

```bash
loop-driver-poc --timeout 900 ...  # 15 minutes
```

### Workspace validation fails

Ensure workspace is in an allowed location:

```bash
# Use project test-runs directory
loop-driver-poc --workspace ./test-runs/my-test ...

# Or use /tmp
loop-driver-poc --workspace /tmp/my-test ...
```

### No stopReason detected

Check the ACP transcript for completion signals:

```bash
grep -i "stopReason" test-runs/loop-driver-runs/*/02_acp_transcript.jsonl
```

If the agent completed but stopReason wasn't detected, check agent compatibility with ACP protocol.

# Loop Driver PoC (M0)

A standalone Rust binary that launches an AI coding agent via ACP and monitors for completion.

## Overview

This is the first milestone (M0) of the Long-Horizon Loop Driver. It demonstrates the basic loop:

1. Launch `opencode-local acp` (or other ACP agent) via `AcpAgentSession`
2. Send a simple coding task prompt
3. Monitor for completion (session end or idle timeout)
4. Run automatic verification (tests, file checks)
5. Capture all evidence to timestamped output directory

## Safety

The loop driver includes safety guards that refuse to run unless the workspace is in an allowed test filesystem location:

- `/AH_test_zfs/` - ZFS test dataset
- `/tmp/` - System temporary directory
- `$TMPDIR/` - User's temporary directory
- `{project_root}/test-runs/` - Project-local test runs

This prevents accidental modification of production code or data.

## Usage

```bash
# Basic usage
loop-driver-poc \
  --workspace /tmp/my-test-workspace \
  --task "Implement a simple task tracker CLI"

# With custom agent and timeout
loop-driver-poc \
  --workspace /AH_test_zfs/test_dataset/workspace \
  --task "Add logging to the API server" \
  --agent "opencode-local acp" \
  --timeout 300
```

## Evidence Collection

All session artifacts are captured to a timestamped directory:

```
{workspace}/../loop-driver-runs/{timestamp}_{task_slug}/
├── 01_task_prompt.txt          # Exact prompt sent
├── 02_acp_transcript.jsonl     # All ACP messages
├── 03_agent_stdout.txt         # Captured stdout
├── 04_agent_stderr.txt         # Captured stderr
├── 05_workspace_diff.patch     # Git diff of changes
├── 06_exit_status.json         # Exit code and reason
├── 07_auto_verification.json   # Test results
└── REVIEW_THIS.md              # Summary and checklist
```

## Automatic Verification

The loop driver automatically runs verification after task completion:

1. **Tests**: Runs test command from `AGENTS.md` (e.g., `pytest tests/`)
2. **File checks**: Verifies expected files exist (README, tests directory)
3. **Status file**: Validates structure of `*.status.org` or `*.status.md` files

## Architecture

The implementation consists of:

- `src/main.rs` - CLI interface and session orchestration
- `src/safety.rs` - Test filesystem validation
- `src/evidence.rs` - Evidence capture and artifact generation
- `src/verification.rs` - Automatic verification of agent work

## Development

```bash
# Run tests
cargo test -p loop-driver-poc

# Run linter
cargo clippy -p loop-driver-poc -- -D warnings

# Build
cargo build -p loop-driver-poc
```

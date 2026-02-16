# Scenario Files

This directory contains all scenario files used for testing Agent Harbor components.
Scenarios follow the [Scenario Format](../../specs/Public/Scenario-Format.md) specification.

## Directory Structure

Scenarios are organized primarily by **content type**, not by the component that uses them.

```
tests/scenarios/
├── auth/            # Authentication and handshake scenarios
├── basic/           # Simple prompt/response scenarios
├── examples/        # Demo/example scenarios for documentation
├── mock-agent/      # Legacy test fixture scenarios (generic file operations)
├── multimodal/      # Rich content scenarios (images, audio)
├── permissions/     # Permission request scenarios
├── realistic/       # Complex multi-feature realistic sessions
├── recorder/        # Recorder-specific test scenarios
├── screenshots/     # Screenshot test scenarios
├── session/         # Session lifecycle scenarios
├── task-workflows/  # Task CLI workflow scenarios
├── terminal/        # Terminal operation scenarios
└── webui/           # WebUI-specific scenarios
```

## Subdirectory Purposes

### auth/

Authentication and handshake scenarios:

- `initialize_and_auth.yaml` - Initialize + auth handshake
- `auth_failure.yaml` - Authentication failure handling

### basic/

Simple single-operation scenarios:

- `acp_echo.yaml` - Simple prompt/response
- `basic_file_write.yaml` - Basic file creation
- `hello_scenario.yaml` - Hello world example
- `simple_test.yaml` - Simple test command

### terminal/

Terminal and PTY operation scenarios:

- `acp_terminal.yaml` - Terminal operations via ACP
- `terminal_only.yaml` - PTY-only output
- `terminal_follow_detach.yaml` - Terminal follow/detach flow

### session/

Session management scenarios:

- `acp_loadsession_meta.yaml` - Session loading with metadata
- `acp_round_trip.yaml` - Full ACP round-trip testing
- `session_new_and_load.yaml` - Session create/load lifecycle
- `pause_resume.yaml` - Pause/resume functionality
- `prompt_turn_basic.yaml` - Basic prompt flow
- `repository_catalog_startup` - Verifies TUI startup populates `repository_catalog` from legacy `repos` table (see `crates/ah-core/tests/repository_catalog_*_tests.rs`)

### permissions/

Permission request scenarios:

- `acp_permission_and_read.yaml` - Permission requests and file reads

### multimodal/

Rich content scenarios:

- `acp_meta_multimodal.yaml` - Images and audio content

### realistic/

Complex multi-feature scenarios:

- `acp_realistic_session.yaml` - Comprehensive session with tools, plans, thinking
- `realistic_development_scenario.yaml` - Full development workflow
- `long_running_demo.yaml` - Extended demo session

### task-workflows/

Task CLI workflow scenarios (ah task subcommand):

- `task_create_new_branch.yaml` - Branch creation
- `task_follow_up_append.yaml` - Follow-up task handling
- `task_metadata_only_commit.yaml` - Metadata commit behavior
- `task_push_behaviors.yaml` - Push behavior testing
- `task_multi_agent_follow.yaml` - Multi-agent scenarios
- `task_delivery_pr_requires_push.yaml` - PR delivery flow
- `task_browser_disabled.yaml` - Browser-disabled mode
- `task_follow_tmux.yaml` - Tmux follow mode

### recorder/

Recorder-specific test scenarios (component-specific assertions):

- `recorder_replay_test.yaml` - Recording replay testing
- `recorder_error_handling.yaml` - Error handling in recordings
- `recorder_ipc_integration.yaml` - IPC integration with snapshots
- `snapshot_anchoring_precision.yaml` - Snapshot byte-level anchoring

### mock-agent/

Legacy test fixture scenarios - generic file operation templates used
by various test harnesses. These serve as placeholder scenarios for
testing infrastructure rather than specific features.

### screenshots/

Screenshot test scenarios for UI documentation:

- `agent_start_screenshot_test.yaml` - Agent startup screenshots
- `demo_screenshot_test.yaml` - Demo screenshots

### webui/

WebUI-specific scenarios:

- `test_scenario.yaml` - Basic WebUI scenario
- `sse_timing_verification.yaml` - SSE event timing tests
- `simulation_smoke.yaml` - Smoke test scenarios

### examples/

Simple demonstration scenarios:

- `snapshot_test_scenario.yaml` - Filesystem snapshot demo
- `tui_testing_scenario.yaml` - TUI testing demo

## Adding New Scenarios

1. Choose the appropriate subdirectory based on the scenario's **content type**
2. Follow the [Scenario Format](../../specs/Public/Scenario-Format.md) specification
3. Only create component-specific directories for scenarios with narrow, non-reusable focus
4. Consider reusing or extending existing scenarios when possible
5. Add appropriate tags for discoverability
6. For database integration scenarios, see `crates/ah-core/tests/repository_catalog_*_tests.rs`

## Running Tests with Scenarios

Most scenarios are run through the Rust test suite:

```bash
just test-rust
```

Specific scenario tests can be run with:

```bash
just test-rust-single <test_name>
```

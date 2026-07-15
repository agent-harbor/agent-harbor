# Testing External TUI Programs

This guide covers testing terminal programs that we don't control using the `tui-testing` framework. This approach spawns real processes in controlled pseudo-terminals, enabling end-to-end visual verification.

## When to Use This Approach

Use tui-testing when:

- Testing programs you don't own or can't modify
- Verifying end-to-end behavior with real process execution
- Testing IPC between parent test runner and child TUI
- Capturing screenshots at specific interaction points

## Architecture Overview

```
┌─────────────────────────────────────────────────────────┐
│                    Test Runner (Parent)                  │
│  - TestedTerminalProgram spawns child with pty          │
│  - TuiTestRunner manages ZeroMQ IPC                     │
│  - Captures vt100 terminal buffer on screenshot request │
│  - Compares screenshots against golden files (insta)    │
└─────────────────────────┬───────────────────────────────┘
                          │ ZeroMQ IPC
                          │ TUI_TESTING_URI env var
                          ▼
┌─────────────────────────────────────────────────────────┐
│                    Child Process (TUI)                   │
│  - TuiTestClient connects via TUI_TESTING_URI           │
│  - Requests screenshots with request_screenshot(label)  │
│  - Continues execution after screenshot captured        │
└─────────────────────────────────────────────────────────┘
```

Key files:

- `crates/tui-testing/src/runner.rs` - TestedTerminalProgram, TuiTestRunner
- `crates/tui-testing/src/client.rs` - TuiTestClient for child processes
- `crates/tui-testing/src/protocol.rs` - ZeroMQ IPC protocol
- `crates/tui-testing/README.md` - Framework documentation

## Basic Usage

### Spawning a TUI Program

```rust
use tui_testing::*;

#[tokio::test]
async fn test_tui_program() -> anyhow::Result<()> {
    let binary_path = "/path/to/tui-program";

    let mut runner = TestedTerminalProgram::new(binary_path)
        .args(["subcommand", "--flag"])
        .width(80)
        .height(24)
        .spawn()
        .await?;

    // Wait for TUI to initialize
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Read and parse terminal output
    runner.read_and_parse().await?;

    // Get screen contents for assertions
    let screen = runner.screen_contents();

    // Send Ctrl+C to exit
    runner.send_control('c').await?;
    runner.wait().await?;

    Ok(())
}
```

See `crates/ah-tui/tests/scenario_render.rs:47-108` for a complete example.

### Sending Input

```rust
// Send text
runner.send("Hello world").await?;

// Send special keys (ANSI escape sequences)
runner.send("\x1b[B").await?;  // Down arrow
runner.send("\x1b[A").await?;  // Up arrow
runner.send("\r").await?;       // Enter

// Send control characters
runner.send_control('c').await?;  // Ctrl+C
runner.send_control('d').await?;  // Ctrl+D
```

### Mouse Input

The runner emits SGR (mode 1006) mouse sequences, which crossterm parses when the
program enables mouse capture. Available today:

```rust
runner.send_mouse_click(col, row).await?;   // 1-based coordinates
runner.send_mouse_scroll_up(col, row).await?;
runner.send_mouse_scroll_down(col, row).await?;
```

**Planned primitives** (required for the mouse-driven session-viewer features —
click-to-open, footer switch, status-bar view switcher; see
[Click-To-Open-File.md](Click-To-Open-File.md)):

```rust
// Mouse motion / hover — exercises hover-underline and overlay affordances
runner.send_mouse_move(col, row).await?;
// Button-held drag (press → move → release)
runner.send_mouse_drag((c0, r0), (c1, r1)).await?;

// Match-by-screen-content clicking — locate rendered text in the vt100 grid and
// click it, without hard-coding coordinates that shift with layout.
let (col, row) = runner.find_text("src/main.rs").expect("path on screen");
runner.click_text("src/main.rs").await?;              // first occurrence
runner.click_text_occurrence("RAN", 2).await?;        // Nth occurrence
```

These build on the existing `screen()` / `screen_contents()` vt100 inspection and
back the real-agent E2E tests for the session-viewer surfaces. The WebUI E2E uses
Playwright's native equivalents (`mouse.move`, coordinate `click`, `getByText`) so
the **same scenario files** can assert click-to-open on every surface.

### Capturing Screenshots

From the test runner side:

```rust
// Read current terminal state
runner.read_and_parse().await?;

// Get screen contents as string
let screen = runner.screen_contents();

// Normalize non-deterministic content
let normalized = normalize_screen_content(&screen);

// Compare against golden file
insta::assert_snapshot!("screenshot_label", normalized);
```

From the child process side (if you control the TUI):

```rust
use tui_testing::TuiTestClient;

// Connect via environment variable
if let Ok(uri) = std::env::var("TUI_TESTING_URI") {
    let client = TuiTestClient::connect(&uri)?;

    // Request screenshot at key moment
    client.request_screenshot("after_login")?;

    // Continue execution...
    client.request_screenshot("main_menu")?;
}
```

## Screenshot Flow

1. **Timeline event**: Scenario reaches screenshot point
2. **IPC request**: Child calls `request_screenshot("label")`
3. **Buffer capture**: Parent captures vt100 terminal state
4. **Storage**: Saved to `target/tmp/<scenario>/<profile>/screenshots/<label>.golden`
5. **Comparison**: `insta` verifies against golden file

## Content Normalization

Normalize non-deterministic content before snapshot comparison:

```rust
fn normalize_screen_content(content: &str) -> String {
    let mut normalized = content.to_string();

    // Normalize timestamps
    normalized = regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z")
        .unwrap()
        .replace_all(&normalized, "[TIMESTAMP]")
        .to_string();

    // Normalize relative times
    normalized = regex::Regex::new(r"\d+(?:s|m|h|d) ago")
        .unwrap()
        .replace_all(&normalized, "[TIME_AGO]")
        .to_string();

    // Remove cursor visibility sequences
    normalized = normalized.replace("\x1b[?25h", "").replace("\x1b[?25l", "");

    // Normalize cursor position
    normalized = regex::Regex::new(r"\x1b\[\d+;\d+H")
        .unwrap()
        .replace_all(&normalized, "[CURSOR_POS]")
        .to_string();

    normalized
}
```

See `crates/ah-tui/tests/scenario_render.rs:199-227`.

## Scenario-Driven Testing

For complex interaction sequences, use scenario files:

```yaml
# tests/scenarios/example.yaml
name: login_flow
terminal:
  width: 80
  height: 24

timeline:
  - userInput:
      text: 'username'

  - screenshot: 'after_username'

  - userInput:
      text: "\t" # Tab to password field

  - userInput:
      text: 'password123'

  - screenshot: 'after_password'

  - userInput:
      text: "\r" # Enter to submit

  - screenshot: 'main_menu'
```

The scenario format supports:

- `userInput` - Keyboard input sequences
- `screenshot` - Capture terminal state
- `assert` - Verify file system state
- `baseTimeDelta` - Time advancement

See `specs/Public/Scenario-Format.md` for complete specification.

## Test Harness Architecture

For more sophisticated testing, use the test harness abstraction:

```
┌─────────────────────────────────────────────────────────────┐
│                      TestHarness Trait                       │
│  - Unified interface for event delivery                     │
│  - Protocol-agnostic TestEvent abstraction                  │
└─────────────────────────┬───────────────────────────────────┘
                          │
        ┌─────────────────┼─────────────────┐
        ▼                 ▼                 ▼
┌──────────────────┐ ┌──────────────────┐ ┌──────────────────┐
│ AcpClientHarness │ │ LocalTaskHarness │ │ RestTaskHarness  │
│ (JSON-RPC)       │ │ (socket)         │ │ (REST + SSE)     │
└──────────────────┘ └──────────────────┘ └──────────────────┘
```

TestEvent provides protocol-agnostic representation:

- `Text` - Assistant text output
- `ToolUse` - Tool invocation
- `ToolResult` - Tool completion
- `Thinking` - Reasoning content
- `Status` - Session state changes
- `FileEdit` / `FileRead` - File operations
- `Log` - Debug/info messages

See `tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md` for architecture details.

## Golden File Management

```bash
# Review pending snapshot changes interactively
just insta-review

# Accept all pending changes
just insta-accept

# Run snapshot tests (fail on mismatch)
just insta-test
```

## Error Handling

Handle process failures gracefully:

```rust
match runner.read_and_parse().await {
    Ok(_) => {
        // Process running, capture screenshot
        runner.send_control('c').await?;
        runner.wait().await?;
    }
    Err(e) => {
        // Process exited early
        return Err(anyhow::anyhow!(
            "TUI failed to initialize or exited early: {}",
            e
        ));
    }
}
```

## Best Practices

1. **Wait for initialization**: Allow time for TUI to render before capturing
2. **Normalize timestamps**: Remove non-deterministic content before comparison
3. **Use meaningful labels**: Screenshot labels should describe the UI state
4. **Test multiple sizes**: Verify layout at different terminal dimensions
5. **Handle early exit**: Check for process failure before assertions
6. **Clean shutdown**: Send Ctrl+C and wait for graceful exit

## Comparison: TestBackend vs tui-testing

| Aspect       | TestBackend             | tui-testing                |
| ------------ | ----------------------- | -------------------------- |
| Control      | Full (your code)        | Limited (external program) |
| Speed        | Fast (no process spawn) | Slower (real process)      |
| Fidelity     | Simulated terminal      | Real pty                   |
| Dependencies | None                    | ZeroMQ, process spawning   |
| Use case     | Unit/integration tests  | E2E/acceptance tests       |

Use **TestBackend** for programs you control, **tui-testing** for external programs or when you need real process execution fidelity.

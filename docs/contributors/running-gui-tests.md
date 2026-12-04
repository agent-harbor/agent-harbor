# Running GUI Tests on Linux

This guide explains how to run the terminal multiplexer GUI tests in various modes on Linux, including headless execution, video recording, and live streaming.

## Overview

The test suite includes 6 terminal multiplexers divided into two categories:

| Category      | Multiplexers          | Display Required     |
| ------------- | --------------------- | -------------------- |
| GUI terminals | kitty, wezterm, tilix | Yes (X11 or Wayland) |
| PTY-based     | tmux, screen, zellij  | No (terminal only)   |

GUI terminals need a display server (X11 or Wayland) to run. PTY-based multiplexers work in any terminal environment.

## Quick Reference

```bash
# Run all tests (GUI in Xvfb + PTY without display)
just test-mux-all

# Run only GUI tests in headless X11
just test-mux-gui-all

# Run only PTY tests (no display needed)
just test-mux-pty-all

# Run with video recording
just test-mux-gui-all --record

# Run in your current desktop session (windows will appear)
just test-mux-gui-all-local
```

## Headless X11 Testing (Xvfb)

### Running All GUI Tests

The recommended way to run GUI tests is in a single Xvfb session:

```bash
just test-mux-gui-all
```

This runs kitty, wezterm, and tilix tests sequentially in ONE virtual display, which is efficient and creates only one recording if enabled.

### Running Individual Tests

For debugging specific multiplexers:

```bash
just test-mux-kitty      # Kitty only
just test-mux-wezterm    # WezTerm only
just test-mux-tilix      # Tilix only
```

> **Note:** Each individual target launches its own Xvfb instance. For full test runs, prefer `test-mux-gui-all` to avoid the overhead of multiple Xvfb startups.

### Video Recording

Record the virtual display to an MP4 file:

```bash
just test-mux-gui-all --record
```

Or use the environment variable:

```bash
HEADLESS_GUI_RECORD=1 just test-mux-gui-all
```

**Recording location:** `target/test-recordings/test-YYYYMMDD-HHMMSS.mp4`

### Live Streaming

Watch the tests run in real-time via mpv:

```bash
just test-mux-gui-all --stream
```

Or:

```bash
HEADLESS_GUI_STREAM=1 just test-mux-gui-all
```

This opens an mpv window showing the Xvfb display contents.

### Recording + Streaming

Do both simultaneously:

```bash
just test-mux-gui-all --record --stream
```

This saves a recording AND shows a live view.

## Headless Wayland Testing

### Running Wayland Tests

WezTerm supports both X11 and Wayland. To test in headless Wayland:

```bash
just test-mux-wayland-all
```

### Compositor Selection

The script supports three Wayland compositors. You can select one explicitly:

```bash
# Use Sway (default for recording, has active render loop)
just test-mux-wayland-all --compositor sway

# Use Weston (default for basic tests, lightweight)
just test-mux-wayland-all --compositor weston

# Use Cage (kiosk mode, has damage-based rendering issues)
just test-mux-wayland-all --compositor cage
```

Or use the convenience just targets:

```bash
just test-mux-wayland-sway      # Force Sway compositor
just test-mux-wayland-weston    # Force Weston compositor
just test-mux-wayland-cage      # Force Cage compositor
```

**Compositor comparison:**

| Compositor | wlr-screencopy | Headless Render Loop   | Best For                  |
| ---------- | -------------- | ---------------------- | ------------------------- |
| Sway       | Yes            | Active                 | Recording (recommended)   |
| Weston     | No             | N/A                    | Basic tests (lightweight) |
| Cage       | Yes            | Passive (damage-based) | Testing, but low FPS      |

### Wayland Video Recording

> **Note:** Wayland recording uses Sway compositor by default (when `--record` is specified) because it has an active render loop that produces consistent frame output.

```bash
just test-mux-wayland-all --record
```

**Recording location:** `target/test-recordings/wayland-test-YYYYMMDD-HHMMSS.mp4`

> **Known limitation:** Wayland headless recording typically achieves lower framerates (~1-5 FPS) compared to X11/Xvfb (~30 FPS). This is due to Wayland's damage-based rendering model where frames are only produced when screen content changes. For higher framerate recordings, prefer X11/Xvfb testing with `just test-mux-gui-all --record`. See [docs/contributors/wayland-headless-recording-issue.md](wayland-headless-recording-issue.md) for technical details.

### Wayland Live Streaming

```bash
just test-mux-wayland-all --stream
```

## Local Desktop Testing

To run tests in your current desktop session (useful for observing GUI behavior):

```bash
just test-mux-gui-all-local
```

> **Warning:** This will spawn actual windows on your display and may interrupt your workflow. The test windows will appear and disappear as tests run.

## PTY-Based Tests (No Display)

Terminal multiplexers that run inside a terminal (tmux, screen, zellij) don't need any display server:

```bash
just test-mux-pty-all
```

Individual tests:

```bash
just test-mux-tmux
just test-mux-screen
just test-mux-zellij
```

These tests explicitly unset `DISPLAY` to verify they work in pure TTY environments.

## Complete Test Suite

Run everything (GUI + PTY):

```bash
just test-mux-all
```

With recording for GUI tests:

```bash
just test-mux-all --record
```

## Running Arbitrary Programs

The wrapper scripts can run any program, not just tests.

### X11/Xvfb

```bash
# Run any command in a virtual X11 display
just xvfb-run <command> [args...]

# With recording
just xvfb-run-record <command> [args...]

# With streaming
just xvfb-run-stream <command> [args...]

# Examples:
just xvfb-run firefox --screenshot /tmp/screenshot.png https://example.com
just xvfb-run-record glxgears
just xvfb-run-stream kitty
```

### Wayland

```bash
# Run any command in a headless Wayland compositor
just wayland-run <command> [args...]

# With recording
just wayland-run-record <command> [args...]

# With streaming
just wayland-run-stream <command> [args...]

# Examples:
just wayland-run weston-info
just wayland-run-record wezterm
```

### Direct Script Usage

For more control, use the scripts directly:

```bash
# X11
./scripts/xvfb-run-test.sh [--record] [--stream] <command> [args...]

# Wayland (auto-selects compositor based on options)
./scripts/wayland-run-test.sh [--record] [--stream] <command> [args...]

# Wayland with explicit compositor selection
./scripts/wayland-run-test.sh --compositor sway <command> [args...]
./scripts/wayland-run-test.sh --compositor weston <command> [args...]
./scripts/wayland-run-test.sh --compositor cage <command> [args...]
```

## Configuration

### Environment Variables

| Variable                     | Default                  | Description                                  |
| ---------------------------- | ------------------------ | -------------------------------------------- |
| `HEADLESS_GUI_RECORD`        | `0`                      | Set to `1` to enable recording               |
| `HEADLESS_GUI_STREAM`        | `0`                      | Set to `1` to enable streaming               |
| `HEADLESS_GUI_COMPOSITOR`    | (auto)                   | Wayland compositor: `sway`, `weston`, `cage` |
| `HEADLESS_GUI_RECORDING_DIR` | `target/test-recordings` | Directory for recordings                     |
| `HEADLESS_GUI_RESOLUTION`    | `1920x1080`              | Display resolution                           |
| `HEADLESS_GUI_DEPTH`         | `24`                     | Color depth                                  |
| `HEADLESS_GUI_FRAMERATE`     | `30`                     | Video framerate                              |
| `HEADLESS_GUI_PLAYER`        | `mpv`                    | Video player for streaming                   |

### Example: Custom Recording Directory

```bash
HEADLESS_GUI_RECORDING_DIR=/tmp/my-recordings just test-mux-gui-all --record
```

## Output Files

### Recording Files

All recordings are saved to `target/test-recordings/` (or `$HEADLESS_GUI_RECORDING_DIR`):

```
target/test-recordings/
├── test-20260116-143052.mp4           # X11 recording
├── test-20260116-144523.mp4           # Another X11 recording
└── wayland-test-20260116-150312.mp4   # Wayland recording
```

File naming:

- X11: `test-YYYYMMDD-HHMMSS.mp4`
- Wayland: `wayland-test-YYYYMMDD-HHMMSS.mp4`

### Viewing Recordings

```bash
# Play a recording
mpv target/test-recordings/test-20260116-143052.mp4

# Get recording info
ffprobe target/test-recordings/test-20260116-143052.mp4
```

## Test Organization

### GUI Unit Tests vs Integration Tests

For multiplexers like Kitty and WezTerm, tests that require a running GUI instance are organized into a dedicated `mod gui` submodule and marked with `#[ignore]`. This keeps them separate from pure unit tests that can run without a display.

**Structure in code:**

```
kitty::tests::test_parse_window_id       # Unit test - runs in normal CI
kitty::tests::gui::test_split_pane       # GUI test - ignored by default
wezterm::tests::test_parse_json_response # Unit test - runs in normal CI
wezterm::tests::gui::test_split_pane     # GUI test - ignored by default
```

> **Note:** Tilix tests in `tilix.rs` are all pure unit tests - the GUI integration tests are in `tests/integration_tests.rs`.

**Why this matters:**

- `just test-rust` (CI) runs only non-GUI unit tests - fast and reliable
- `just test-mux-kitty` (Xvfb) runs both integration tests AND the `gui::` unit tests

**Running GUI unit tests manually:**

```bash
# Inside Xvfb wrapper
./scripts/xvfb-run-test.sh cargo nextest run -p ah-mux --run-ignored=only -E 'test(/::gui::/)'

# Or with just
just test-mux-kitty   # Runs both integration + gui unit tests
```

## Troubleshooting

### "Xvfb not found"

Ensure you're in the nix development shell:

```bash
nix develop
# or if using direnv, it should activate automatically
```

### "weston not found" or "wf-recorder not found"

The nix shell needs to be reloaded after recent flake updates:

```bash
direnv reload
# or
exit  # exit current shell
nix develop  # re-enter
```

### Tests pass locally but fail in CI

- GUI tests require the `bare-metal` runner label for hardware access
- Check if `XDG_RUNTIME_DIR` is set (required for Wayland)
- Review the uploaded recording artifacts for visual debugging

### GLX/OpenGL errors with Kitty

Kitty is GPU-accelerated but falls back to software rendering in Xvfb. Minor GLX warnings are expected and don't affect test results:

```
[glfw error 65544]: process_desktop_settings: failed with error...
```

### Recording file is empty or very small

- Ensure the command ran long enough to capture frames
- Check that ffmpeg/wf-recorder started before the command finished
- Try increasing the test timeout

## CI Integration

The GitHub Actions workflow (`.github/workflows/gui-tests.yml`) runs:

1. **gui-tests-x11**: All GUI tests in Xvfb with recording
2. **gui-tests-wayland**: Wayland GUI tests in headless Sway with recording (`just test-mux-wayland-all --record`)
3. **pty-tests**: All PTY tests without display

On test failure, recordings are uploaded as artifacts and retained for 7 days.

## Browser Automation Live Tests

The browser automation adapters have live integration tests that verify login detection, chat interface identification, and UI interactions against real cloud AI services. These tests use Playwright with a real browser.

### Quick Reference

```bash
# One-shot execution (starts/stops compositor per run)
just test-live-nested              # Headless (invisible)
just test-live-nested-window       # Visible compositor window
just test-live-nested-stream       # Headless + mpv live preview
just test-live-nested-record       # Headless + video recording

# Development workflow (persistent compositor)
just test-live-compositor-start-window  # Start visible compositor
just test-live-dev                       # Run tests (auto-detects compositor)
just test-live-compositor-stop           # Stop when done
```

### Persistent Compositor for Development

For iterative test development, use a persistent compositor that stays running while you run tests multiple times:

```bash
# Start the compositor (choose one mode)
just test-live-compositor-start          # Headless mode
just test-live-compositor-start-window   # Visible window mode

# Check status
just test-live-compositor-status

# Run tests (auto-detects running compositor)
just test-live-dev                       # All services
just test-live-dev-service claude        # Single service (claude, chatgpt, gemini, grok)

# Dynamic video recording (without restarting compositor)
just test-live-compositor-record-start
just test-live-dev-service claude
just test-live-compositor-record-stop

# Stop when done
just test-live-compositor-stop
```

**Workspace isolation:** Each git worktree gets its own compositor instance. State is stored in `.live-test-compositor/` at the worktree root.

### Test Modes

The tests support two modes controlled by environment variables:

| Variable              | Values               | Description                                   |
| --------------------- | -------------------- | --------------------------------------------- |
| `LIVE_TESTS_MODE`     | `headless`, `nested` | Browser visibility mode                       |
| `LIVE_TESTS_READONLY` | `true`, `false`      | Skip tests that write to chat (input prompts) |

Read-only mode is useful for milestone M-Live-1 through M-Live-3 which only require read-only behaviors.

### Direct Script Usage

The persistent compositor can also be controlled directly:

```bash
# Start/stop
./scripts/live-test-compositor.sh start [--window]
./scripts/live-test-compositor.sh stop

# Check status
./scripts/live-test-compositor.sh status

# Get environment variables to source
eval "$(./scripts/live-test-compositor.sh env)"

# Video recording
./scripts/live-test-compositor.sh record start
./scripts/live-test-compositor.sh record stop
./scripts/live-test-compositor.sh record status
```

### Test Location

Live tests are located at:

```
electron-app/src/main/browser-automation/adapters/__tests__/
├── live-chatgpt.test.ts
├── live-claude.test.ts
├── live-gemini.test.ts
├── live-grok.test.ts
└── live-test-utils.ts
```

## Linux M4 Login Cross-Read Verification

Milestone M4 adds a Linux-only Playwright verification that proves a real
Chromium login session written into an Agent Browser Profile can be read back by
the Electron automation host:

```bash
cd electron-app
node ../node_modules/playwright/cli.js test tests/session-crossread-linux.spec.ts --grep real_browser_session_readable_by_electron_linux
```

What this test checks:

- Launches a local mock login site.
- Signs in through a real system Chromium-family browser using
  `--password-store=basic`.
- Starts the Electron automation RPC host against the same managed profile.
- Verifies `verifyLoginStatus` reports the session as authenticated.

Prerequisites:

- Linux host only.
- A system Chromium-family browser available on `PATH` (`chromium`,
  `chromium-browser`, `google-chrome`, or `google-chrome-stable`), or set
  `CHROMIUM_PATH`.
- A built Electron app so the test can launch the automation host.
- Either a graphical display (`DISPLAY`/`WAYLAND_DISPLAY`) or both `Xvfb` and
  `xdpyinfo` on `PATH` so the test can boot and probe a temporary X display.

Failure diagnostics:

- The test writes a dedicated log file under a temporary
  `ah-session-crossread-linux-*` directory and includes the log path in timeout
  and assertion failures.
- If the test skips unexpectedly, first check the Chromium, Electron, and
  display/Xvfb/`xdpyinfo` prerequisites above.

## See Also

- [Headless GUI Testing Status](../../specs/Headless-GUI-Testing-Linux.status.org) - Implementation status and technical details
- [xvfb-run-test.sh](../../scripts/xvfb-run-test.sh) - X11 wrapper script
- [wayland-run-test.sh](../../scripts/wayland-run-test.sh) - Wayland wrapper script
- [live-test-compositor.sh](../../scripts/live-test-compositor.sh) - Persistent compositor for live tests

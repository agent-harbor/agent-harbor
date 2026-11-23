# Ask-Expert Command

The `ah agent ask-expert` command provides a CLI interface to query AI chat services (ChatGPT, Claude, Gemini, or Grok) via browser automation. This enables agents or users to get expert feedback on research questions without switching contexts.

## Table of Contents

- [Overview](#overview)
- [Prerequisites](#prerequisites)
- [Usage](#usage)
- [Configuration](#configuration)
- [Examples](#examples)
- [Troubleshooting](#troubleshooting)

## Overview

The ask-expert command:

1. Reads a research brief from stdin
2. Submits it to a cloud AI chat service via browser automation
3. Streams the response to stderr (optional)
4. Outputs the final response to stdout

This enables integration into scripts, pipelines, and agent workflows where expert knowledge is needed.

**Key Features:**

- Support for multiple chat services (ChatGPT, Claude, Gemini, Grok)
- Browser automation for authenticated access
- Streaming output for real-time feedback
- Configurable timeouts for long research queries
- Deep research support (where available)

## Prerequisites

### 1. The Agent Harbor App

The ask-expert command runs in the browser automation host of the Agent Harbor app (Electron), which
every Agent Harbor package carries: `agent-harbor` on Linux, `Agent Harbor.app` (the DMG or the
Homebrew cask) on macOS, and the MSI or NSIS installer on Windows. On a Linux host with neither
`WAYLAND_DISPLAY` nor `DISPLAY` the host runs in a headless `sway` session, so `sway` must be
installed (it is a recommended dependency of `agent-harbor`).

### 2. Browser Profile

You need an agent-owned browser profile. Create one with:

```bash
# Create a profile and log in to your preferred chat service
ah browser-profiles create default
ah browser-profiles login

# Or specify a profile name
ah browser-profiles create my-research-profile
ah browser-profiles login --profile my-research-profile
```

During profile setup, log in to the chat service you plan to use (e.g., claude.ai for Claude).
If a session later expires, `ah agent ask-expert` can attempt one managed
login-reacquisition pass automatically before the request fails. On Linux this
includes interactive login surfacing, and you can also open that flow directly
with `ah desktop login-session --profile <name> --service <chatgpt|claude|gemini|grok>`.
On macOS M8 the recovery path now includes browser survey plus best-effort
session import, but not yet the interactive `desktop login-session` surface.

## Usage

### Basic Syntax

```bash
echo "your question" | ah agent ask-expert [OPTIONS]
```

### Options

| Option                        | Description                                         | Default   |
| ----------------------------- | --------------------------------------------------- | --------- |
| `--service <SERVICE>`         | Chat service to use (chatgpt, claude, gemini, grok) | chatgpt   |
| `--browser-profile <PROFILE>` | Browser profile name                                | "default" |
| `--timeout <SECONDS>`         | Request timeout in seconds                          | 300       |
| `--stream`                    | Enable streaming output to stderr                   | false     |

### Output

- **Without `--stream`**: Response is written to stdout after completion
- **With `--stream`**: Response text streams to stderr as it arrives, final response to stdout

## Configuration

### Configuration File

Settings can be configured in `~/.config/agent-harbor/config.toml`:

```toml
[research]
# Default chat service (chatgpt, claude, gemini, grok)
service = "claude"

# Default browser profile name
browser-profile = "research-agent"

# Request timeout in seconds
timeout = 600

# Enable streaming by default
stream = true
```

### Environment Variables

Environment variables override config file settings:

| Variable                 | Description                          |
| ------------------------ | ------------------------------------ |
| `AGENT_RESEARCH_SERVICE` | Default chat service                 |
| `AGENT_RESEARCH_PROFILE` | Browser profile name                 |
| `AGENT_RESEARCH_TIMEOUT` | Request timeout in seconds           |
| `AGENT_RESEARCH_STREAM`  | Enable streaming ("true" or "false") |

### Configuration Precedence

1. **CLI arguments** (highest priority)
2. **Environment variables**
3. **Configuration file**
4. **Built-in defaults** (lowest priority)

## Examples

### Simple Query

```bash
echo "Explain the difference between async and parallel programming in Rust" | ah agent ask-expert
```

### Using Claude with Streaming

```bash
echo "What are the key considerations for designing a distributed cache?" | \
  ah agent ask-expert --service claude --stream
```

### Complex Research with Long Timeout

For deep research queries that may take longer:

```bash
cat research-brief.md | ah agent ask-expert \
  --service gemini \
  --timeout 900 \
  --stream
```

### Pipeline Integration

```bash
# Analyze code and ask for improvements
cat complex_function.rs | \
  ah agent ask-expert --service claude --stream << 'EOF'
Please analyze this Rust code and suggest performance improvements:

$(cat)
EOF
```

### Using Environment Variables

```bash
# Set defaults for your session
export AGENT_RESEARCH_SERVICE=claude
export AGENT_RESEARCH_STREAM=true

# Now use simpler commands
echo "How do I optimize this SQL query?" | ah agent ask-expert
```

### Using a Specific Profile

```bash
echo "What's the best approach for rate limiting in a REST API?" | \
  ah agent ask-expert --browser-profile work-account --service chatgpt
```

## Troubleshooting

### The Automation Host Cannot Start

**Error:** a message that names what is missing: the Agent Harbor app, a library the app links, or
`sway` on a host without a display.

**Solution:** Install or repair the `agent-harbor` package (on Linux, the missing library comes back
with `sudo apt install --reinstall agent-harbor` or `sudo dnf reinstall agent-harbor`), or install
`sway` on a headless host. `ah health` reports the same three checks.

### Profile Not Found

**Error:** `Browser profile 'xyz' not found`

**Solution:**

```bash
# Create the profile
ah browser-profiles create xyz
ah browser-profiles login --profile xyz

# Or on Linux M4, create the profile and open the managed login flow directly
ah browser-profiles create xyz
ah desktop login-session --profile xyz --service claude

# Or use the default profile
ah agent ask-expert  # Uses 'default' profile
```

### Authentication Failed

**Error:** authentication failed or the existing session expired

**Solution:**

1. Rerun the command once so Agent Harbor can attempt its managed recovery path.
2. On Linux M4, that recovery path is: status check, browser survey, best-effort session import, then interactive login if needed.
3. On macOS M8, that recovery path is: status check, browser survey, and best-effort session import. Interactive `ah desktop login-session` surfacing is still pending until M9, so a failed macOS recovery still requires manual reauthentication.
4. If you want to refresh the profile manually, open it with `ah browser-profiles login --profile <name>`.
5. Navigate to the chat service (e.g., `claude.ai`) and log in with your credentials.
6. Close the browser when done, then rerun `ah agent ask-expert`.

### macOS Safari / Full Disk Access

macOS M8 surveys Safari in addition to Chromium-family browsers and Firefox,
but Safari cookie import is permission-gated. If Agent Harbor cannot read
`~/Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies`,
it fails closed instead of assuming Safari is importable.

Use one of these recovery paths:

1. Grant Full Disk Access to the app or terminal invoking Agent Harbor, then rerun `ah agent ask-expert`.
2. If you do not want to change Full Disk Access, reauthenticate the managed profile manually with `ah browser-profiles login --profile <name>`.
3. If a Chromium-family or Firefox profile already has a valid session, rerunning the request may let Agent Harbor import from that browser instead.

### Request Timeout

**Error:** `Request timed out after 300 seconds`

**Solution:** Use a longer timeout for complex queries:

```bash
echo "..." | ah agent ask-expert --timeout 600
```

### Empty Input

**Error:** `Research brief cannot be empty`

**Solution:** Ensure you're providing input via stdin:

```bash
# Correct
echo "My question" | ah agent ask-expert

# Wrong (no input)
ah agent ask-expert
```

### Profile Not Authenticated for Service

**Warning:** `Profile may not be authenticated for claude`

This warning appears when the profile's saved login expectations don't match the requested service. The command will still attempt to run.

**Solution:** Ensure you've logged into the correct service during profile setup:

```bash
# Re-login to the needed service
ah desktop login-session --profile my-profile --service claude

# Or use the generic profile-login command
ah browser-profiles login --profile my-profile --services claude
```

On macOS M8, this warning can also appear after browser survey if Safari is the
best candidate but its cookie store is not readable. Safari session import
fails closed when Full Disk Access blocks
`~/Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies`.
In that case, either grant Full Disk Access to the invoking app/terminal and
rerun the request, or reauthenticate the managed profile manually with
`ah browser-profiles login`.

## Architecture

The ask-expert command flow:

```
CLI (ah agent ask-expert)
    |
    | stdin: research brief
    v
Electron App (--automation-mode)
    |
    | JSON-RPC 2.0 over stdio
    v
AutomationRpcServer.submitResearchBrief()
    |
    v
ChatServiceAdapter (e.g., ClaudeAdapter)
    |
    | Playwright automation
    v
Chat Service UI (e.g., claude.ai)
    |
    | response events
    v
Streaming output to stderr / Final response to stdout
```

## See Also

- [Browser Profile Setup](./Browser-Automation-Development-Guide.md)
- [Cloud Coding CLI](./Cloud-Coding-CLI.md)
- [Deep Research Implementation](./Deep-Research-Implementation.md)

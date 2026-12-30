# Playwright MCP Guide for Cloud Automation

This guide documents how to use the Microsoft Playwright MCP server with Claude Code for browser automation tasks in the cloud-automation project.

## Quick Start: `claude-with-playwright` Wrapper

The easiest way to use Playwright MCP with Claude Code is via the nix flake wrapper:

```bash
# Run directly (outside devshell)
nix run .#claude-with-playwright -- --dangerously-skip-permissions -p "Navigate to https://example.com and describe the page"

# Or within the devshell (after re-entering)
claude-with-playwright --dangerously-skip-permissions -p "Navigate to https://example.com and describe the page"
```

The wrapper automatically:

- Configures the Playwright MCP with nix-provided chromium
- Sets up persistent browser profiles at `~/.local/share/agent-browser-profiles/default/browsers/chromium`
- Sets the correct `PLAYWRIGHT_BROWSERS_PATH` environment variable

### Custom Profile Directory

Override the default profile directory with `PLAYWRIGHT_USER_DATA_DIR`:

```bash
PLAYWRIGHT_USER_DATA_DIR=~/.local/share/agent-browser-profiles/chatgpt-main/browsers/chromium \
  claude-with-playwright -p "Navigate to chatgpt.com and check login status"
```

Inside an agent session (`AH_AGENT_SANDBOX=1`) without
`PLAYWRIGHT_USER_DATA_DIR`, `scripts/playwright-mcp-server.sh` uses a
throw-away profile and says so in one line on stderr. A session drives a
signed-in profile through `ah browser`, which the daemon serves
([Browser-Command.md](../specs/Browser-Automation/Browser-Command.md)).

---

## Manual Configuration

If you need more control, you can configure the MCP manually.

### Prerequisites

- Claude Code available via nix devshell (`nix develop`)
- Chromium browser available via nix (check with `which chromium`)
- `PLAYWRIGHT_BROWSERS_PATH` environment variable set (automatic in devshell)

## Manual MCP Configuration

### Adding the Playwright MCP

The Playwright MCP must be configured with:

1. **Browser type**: `chromium` (not the default `chrome`)
2. **Executable path**: The nix chromium path
3. **User data directory**: Agent Browser Profiles path for session persistence
4. **Environment variables**: `PLAYWRIGHT_BROWSERS_PATH` for Playwright browser resolution

#### Command to Add MCP

```bash
# Get the chromium path
CHROMIUM_PATH=$(which chromium)

# Add the MCP with proper configuration
claude mcp add-json playwright "{
  \"command\": \"npx\",
  \"args\": [
    \"@playwright/mcp@latest\",
    \"--browser\", \"chromium\",
    \"--executable-path\", \"$CHROMIUM_PATH\",
    \"--user-data-dir\", \"$HOME/.local/share/agent-browser-profiles/default/browsers/chromium\"
  ],
  \"env\": {
    \"PLAYWRIGHT_BROWSERS_PATH\": \"$PLAYWRIGHT_BROWSERS_PATH\"
  }
}"
```

#### Resulting Configuration in `~/.claude.json`

```json
{
  "command": "npx",
  "args": [
    "@playwright/mcp@latest",
    "--browser",
    "chromium",
    "--executable-path",
    "/nix/store/.../bin/chromium",
    "--user-data-dir",
    "/home/user/.local/share/agent-browser-profiles/default/browsers/chromium"
  ],
  "env": {
    "PLAYWRIGHT_BROWSERS_PATH": "/nix/store/.../playwright-browsers"
  }
}
```

### Verifying the Configuration

```bash
# List configured MCP servers
claude mcp list

# Get details about the playwright server
claude mcp get playwright
```

Expected output should show `Status: ✓ Connected`.

## Available Tools

The Playwright MCP provides these tools:

| Tool                                       | Description                                     |
| ------------------------------------------ | ----------------------------------------------- |
| `mcp__playwright__browser_navigate`        | Navigate to a URL                               |
| `mcp__playwright__browser_snapshot`        | Get accessibility tree snapshot of current page |
| `mcp__playwright__browser_click`           | Click an element                                |
| `mcp__playwright__browser_fill_form`       | Fill form fields                                |
| `mcp__playwright__browser_type`            | Type text into an element                       |
| `mcp__playwright__browser_press_key`       | Press keyboard keys                             |
| `mcp__playwright__browser_take_screenshot` | Take a screenshot                               |
| `mcp__playwright__browser_evaluate`        | Execute JavaScript                              |
| `mcp__playwright__browser_wait_for`        | Wait for elements/conditions                    |
| `mcp__playwright__browser_tabs`            | Manage browser tabs                             |
| `mcp__playwright__browser_close`           | Close the browser                               |

## Usage Examples

### Basic Navigation

```bash
claude --dangerously-skip-permissions -p \
  "Use browser_navigate to go to https://example.com and use browser_snapshot to show the page content"
```

### Non-Interactive Mode (for automation)

```bash
claude --dangerously-skip-permissions -p \
  "Navigate to https://chatgpt.com and check if a login button is visible"
```

### With JSON Output (for programmatic use)

```bash
claude --dangerously-skip-permissions --output-format json -p \
  "Navigate to https://example.com and describe what you see"
```

## Profile Persistence

The `--user-data-dir` option ensures that:

- Cookies and session data persist between runs
- Login states are preserved
- Browser preferences are maintained

### Profile Directory Structure

```
~/.local/share/agent-browser-profiles/
└── default/
    └── browsers/
        └── chromium/
            ├── Default/          # Main profile data
            ├── Local State       # Browser state
            ├── first_party_sets.db
            └── ...
```

### Creating Profiles for Different Services

For cloud automation, create separate profiles for each service:

```bash
# Create profile directories
mkdir -p ~/.local/share/agent-browser-profiles/{chatgpt-main,claude-main,gemini-main}/browsers/chromium

# Add MCP for a specific profile
claude mcp add-json playwright-chatgpt "{
  \"command\": \"npx\",
  \"args\": [
    \"@playwright/mcp@latest\",
    \"--browser\", \"chromium\",
    \"--executable-path\", \"$(which chromium)\",
    \"--user-data-dir\", \"$HOME/.local/share/agent-browser-profiles/chatgpt-main/browsers/chromium\"
  ],
  \"env\": {
    \"PLAYWRIGHT_BROWSERS_PATH\": \"$PLAYWRIGHT_BROWSERS_PATH\"
  }
}"
```

## Troubleshooting

### "Chromium distribution 'chrome' is not found"

**Cause**: The MCP defaults to looking for Chrome at `/opt/google/chrome/chrome`.

**Solution**: Use `--browser chromium` and `--executable-path` options:

```bash
--browser chromium --executable-path $(which chromium)
```

### "Connection closed" error on browser_install

**Cause**: The MCP process exits when trying to install browsers.

**Solution**: In nix environments, browsers are provided by the flake. Don't use `browser_install` - instead use `--executable-path` to specify the nix-provided chromium.

### Permission denied for MCP tools

**Cause**: Claude Code requires explicit permission for MCP tools.

**Solution**: Use `--dangerously-skip-permissions` flag for non-interactive/automated use.

### MCP server not connecting

**Diagnosis**:

```bash
claude mcp list  # Check status
claude mcp get playwright  # Get details
```

**Solution**: Remove and re-add the MCP with correct configuration:

```bash
claude mcp remove playwright -s local
# Re-add with correct config
```

## Integration with Cloud Automation Milestones

This MCP configuration supports the M0.MCP, M0.L, and M0.V milestones:

1. **M0.MCP**: This guide documents the working MCP configuration
2. **M0.L**: Use headful mode (default) for manual login sessions
3. **M0.V**: Use headless mode (`--headless`) for automated verification

### Example: Login Verification Script

```bash
# Verify ChatGPT login status
claude --dangerously-skip-permissions -p "
Navigate to https://chatgpt.com using browser_navigate.
Use browser_snapshot to check the page.
Look for either:
- A user avatar/profile button (logged in)
- A login button (not logged in)
Report the login status.
"
```

## Additional Playwright MCP Options

| Option                  | Description                              |
| ----------------------- | ---------------------------------------- |
| `--headless`            | Run browser without visible window       |
| `--viewport-size <WxH>` | Set browser viewport (e.g., `1280x720`)  |
| `--no-sandbox`          | Disable browser sandbox (for containers) |
| `--proxy-server <url>`  | Use proxy server                         |
| `--save-trace`          | Save Playwright trace for debugging      |
| `--save-video <WxH>`    | Record video of session                  |

## References

- [Microsoft Playwright MCP](https://github.com/microsoft/playwright-mcp)
- [Cloud-Automation.status.md](archive/milestone-status/Cloud-Automation.md)
- [Agent-Browser-Profiles.md](../specs/Agent-Browsers/Agent-Browser-Profiles.md)
- [Claude Code MCP Docs](https://docs.anthropic.com/en/docs/agents-and-tools/claude-code/tutorials/set-up-model-context-protocol)

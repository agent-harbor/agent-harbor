# Cloud Coding CLI - Quick Reference

Quick reference for cloud coding agent commands.

## Command Overview

```
ah task cloud submit    # Submit a new cloud task
ah task cloud status    # Get task status
ah task cloud list      # List all tasks
ah task cloud pull      # Pull task results
ah agent follow-cloud-task  # Follow task with polling
```

## Submit Task

```bash
ah task cloud submit --agent <AGENT> --repo <REPO> "<PROMPT>"

# Required:
#   --agent    jules-cloud | cursor-cloud
#   --repo     owner/repo (e.g., zah/dotfiles)
#   PROMPT     Task description

# Optional:
#   --branch <NAME>      Custom branch name
#   --headless           Cursor: headless mode (default: true)
#   --show               Cursor: show browser
#   --parallel <N>       Jules: N sessions (max 5), one Session ID each
```

## Check Status

```bash
ah task cloud status --agent <AGENT> <SESSION_ID>

# Required:
#   --agent       jules-cloud | cursor-cloud
#   SESSION_ID    Task session ID
```

## List Tasks

```bash
ah task cloud list --agent <AGENT>

# Required:
#   --agent    jules-cloud | cursor-cloud
```

## Pull Results

```bash
ah task cloud pull --agent <AGENT> <SESSION_ID>

# Required:
#   --agent       jules-cloud | cursor-cloud
#   SESSION_ID    Task session ID
```

## Follow Task

```bash
ah agent follow-cloud-task <SESSION_ID> [OPTIONS]

# Required:
#   SESSION_ID    Task session ID to follow

# Optional:
#   --agent <AGENT>            Specify agent (auto-detected)
#   --poll-interval <SECONDS>  Poll interval (default: 5)
```

## Common Examples

### Submit and Follow

```bash
# Submit task
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "Add vim-plug"
# Output: Session ID: ses_abc123

# Follow progress
ah agent follow-cloud-task ses_abc123
```

### Check and Pull

```bash
# Check status
ah task cloud status --agent jules-cloud ses_abc123

# Pull when complete
ah task cloud pull --agent jules-cloud ses_abc123
```

### List All Tasks

```bash
# Jules tasks
ah task cloud list --agent jules-cloud

# Cursor tasks
ah task cloud list --agent cursor-cloud
```

### Cursor with Browser Visible

```bash
# First time (authenticate)
ah task cloud submit --agent cursor-cloud --show --repo user/repo "task"

# After authentication
ah task cloud submit --agent cursor-cloud --repo user/repo "task"
```

## Agent Names

Short and long forms are supported:

- `jules-cloud` or `jules`
- `cursor-cloud` or `cursor`

## Session ID Formats

- **Jules Cloud**: `ses_abc123` (starts with `ses_`)
- **Cursor Cloud**: Various formats (e.g., alphanumeric IDs)

## Status Values

- `queued` - Task waiting to start
- `running` - Task executing in cloud VM
- `completed` - Task finished successfully (PR created)
- `failed` - Task encountered error
- `cancelled` - Task was cancelled

## Error Messages

### "Invalid agent name"

Use: `jules-cloud` or `cursor-cloud`

### "Invalid repository format"

Use: `owner/repo` (e.g., `zah/dotfiles`)

### "Not authenticated"

- **Jules**: Run `jules auth login`
- **Cursor**: Run with `--show` and log in manually

### "CLI wrapper script not found"

Run from Agent Harbor workspace root

### "Node.js not installed"

Install Node.js: `brew install node` or `apt install nodejs`

## Configuration File

Location: `ah.toml`

```toml
[cloud_automation]
default_agent = "jules-cloud"

[cloud_automation.jules]
timeout = 60000

[cloud_automation.cursor]
headless = true
browser_profile = "~/.local/share/agent-browser-profiles/cursor/"
```

## See Also

- [Full Documentation](./Cloud-Coding-CLI.md)
- [Jules Cloud Spec](../specs/3rd-Party-Agents/Jules-Cloud.md)
- [Cursor Cloud Spec](../specs/3rd-Party-Agents/Cursor-Cloud.md)

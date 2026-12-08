# Cloud Coding Agent CLI

Agent Harbor provides CLI integration for cloud-based coding agents like Jules Cloud and Cursor Cloud. These agents run asynchronously in cloud infrastructure and create pull requests.

## Table of Contents

- [Overview](#overview)
- [Supported Agents](#supported-agents)
- [Installation](#installation)
- [Usage](#usage)
  - [Submit a Task](#submit-a-task)
  - [Check Task Status](#check-task-status)
  - [List Tasks](#list-tasks)
  - [Pull Results](#pull-results)
  - [Follow a Task](#follow-a-task)
- [Configuration](#configuration)
- [Examples](#examples)
- [Troubleshooting](#troubleshooting)

## Overview

Cloud coding agents provide asynchronous task execution:

1. Submit a task with a repository and prompt
2. Agent runs in cloud VM (separate from your machine)
3. Agent creates a branch and pull request
4. Monitor progress via CLI

Benefits:

- No local compute resources needed
- Work continues even if you close your laptop
- Multiple tasks can run in parallel
- Automatic PR creation

## Supported Agents

### Jules Cloud

Google's Jules coding agent with cloud execution support.

**Requirements:**

- Jules CLI installed (`jules`)
- Authenticated with Google account

**Features:**

- CLI-based interface
- Parallel task execution
- Structured output

### Cursor Cloud

Cursor's cloud coding agent accessed via browser automation.

**Requirements:**

- Node.js with Playwright
- Cursor account (logged in via browser)

**Features:**

- Browser automation via Playwright
- Persistent authentication
- Visual feedback in headed mode

## Installation

### Prerequisites

1. **Node.js and npm/npx**: Required for TypeScript adapters

   ```bash
   # Check if installed
   node --version
   npx --version
   ```

2. **Jules CLI** (for Jules Cloud):

   ```bash
   # Install Jules
   npm install -g @google/jules

   # Authenticate
   jules auth login
   ```

3. **Browser Authentication** (for Cursor Cloud):
   ```bash
   # First run with browser visible to log in
   ah task cloud submit --agent cursor-cloud --show --repo user/repo "task description"
   # After authentication, headless mode works automatically
   ```

### Verify Installation

```bash
# Check ah CLI is available
ah --version

# Test CLI wrapper (should output help)
npx tsx scripts/cloud-agents/cli-wrapper.ts
```

## Usage

### Submit a Task

Submit a new coding task to a cloud agent.

**Command:**

```bash
ah task cloud submit --agent <AGENT> --repo <REPO> "<PROMPT>"
```

**Arguments:**

- `--agent <AGENT>`: Cloud agent to use (`jules-cloud`, `cursor-cloud`)
- `--repo <REPO>`: Repository in `owner/repo` format
- `<PROMPT>`: Task description (what the agent should do)

**Optional Flags:**

- `--branch <NAME>`: Target branch name (auto-generated if not specified)
- `--headless`: Run cursor-cloud in headless mode (default: true)
- `--show`: Show cursor-cloud browser window
- `--parallel <N>`: jules-cloud only: start N sessions (at most 5) for the same task; one "Session ID" line is printed per session

**Examples:**

```bash
# Submit task to Jules Cloud
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "Add vim-plug plugin manager"

# Submit task to Cursor Cloud (headless)
ah task cloud submit --agent cursor-cloud --repo username/myrepo "Fix authentication bug"

# Submit with visible browser (for debugging)
ah task cloud submit --agent cursor-cloud --show --repo username/myrepo "Add dark mode"

# Submit with custom branch name
ah task cloud submit --agent jules-cloud --repo zah/dotfiles --branch feature/vim-plug "Add vim-plug"

# Jules with parallel sessions (prints three Session IDs)
ah task cloud submit --agent jules-cloud --repo zah/dotfiles --parallel 3 "Optimize build"
```

**Output:**

```
⚙️  Submitting task to jules-cloud...
    Repository: zah/dotfiles
    Prompt: Add vim-plug plugin manager

✓ Task submitted successfully!
  Session ID: ses_abc123
  Status: queued
  Branch: jules-ses_abc123

Monitor progress with:
  ah agent follow-cloud-task ses_abc123
```

#### When the outcome is unknown

Submitting creates a remote task, so it is not repeated blindly. Once the request may have
reached the provider (the provider's CLI was started, or the web form was sent), a failure to
read back a session ID does not mean the task was rejected. The adapter then reports
`SUBMISSION_UNKNOWN`, with the repository, the prompt's first line and the time of the
attempt, and does not retry the submission. Check [List Tasks](#list-tasks) for the task
before submitting it again. Only errors raised before the request left (not authenticated,
invalid repository, provider CLI not installed) may be retried automatically. An adapter
never invents a session ID: a submit that cannot name the remote session is
`SUBMISSION_UNKNOWN`, not a success.

### Check Task Status

Query the current status of a cloud task.

**Command:**

```bash
ah task cloud status --agent <AGENT> <SESSION_ID>
```

**Example:**

```bash
ah task cloud status --agent jules-cloud ses_abc123
```

**Output:**

```
Session: ses_abc123
Repository: zah/dotfiles
Status: running
Branch: jules-ses_abc123
Progress: Running tests in VM...
```

### List Tasks

List all active and recent tasks for an agent.

**Command:**

```bash
ah task cloud list --agent <AGENT>
```

**Example:**

```bash
ah task cloud list --agent jules-cloud
```

**Output:**

```
jules-cloud Tasks:

Session ID           Repository                     Status       Branch
------------------------------------------------------------------------------------------
ses_abc123           zah/dotfiles                   running      jules-ses_abc123
ses_def456           torvalds/linux                 completed    jules-ses_def456
  PR: https://github.com/torvalds/linux/pull/42
```

### Pull Results

Pull detailed results from a completed task.

**Command:**

```bash
ah task cloud pull --agent <AGENT> <SESSION_ID>
```

**Example:**

```bash
ah task cloud pull --agent jules-cloud ses_abc123
```

**Output:**

```
Session: ses_abc123
Repository: zah/dotfiles
Branch: jules-ses_abc123
Pull Request: https://github.com/zah/dotfiles/pull/42
Changes: Added vim-plug plugin manager
Commits:
  - Add vim-plug installation script
  - Update .vimrc with plugin configuration
Files Modified:
  - .vimrc
  - install.sh
```

### Follow a Task

Monitor a task in real-time with automatic polling.

**Command:**

```bash
ah agent follow-cloud-task <SESSION_ID> [--agent <AGENT>] [--poll-interval <SECONDS>]
```

**Arguments:**

- `<SESSION_ID>`: Session/task ID to follow
- `--agent <AGENT>`: Cloud agent (auto-detected if not specified)
- `--poll-interval <SECONDS>`: Poll interval in seconds (default: 5)

**Example:**

```bash
# Follow with auto-detection (Jules sessions start with "ses_")
ah agent follow-cloud-task ses_abc123

# Explicitly specify agent
ah agent follow-cloud-task session-xyz --agent cursor-cloud

# Custom poll interval
ah agent follow-cloud-task ses_abc123 --poll-interval 10
```

**Output:**

```
Following task: ses_abc123
Agent: jules-cloud
Poll interval: 5 seconds

Status: running      | Progress: Running tests in VM...
```

When task completes:

```
✓ Task completed successfully!
  PR: https://github.com/zah/dotfiles/pull/42
  Branch: jules-ses_abc123
```

## Configuration

Cloud coding agent settings can be configured in `ah.toml`:

```toml
[cloud_automation]
# Default cloud coding agent
default_agent = "jules-cloud"

[cloud_automation.jules]
# Jules-specific configuration
timeout = 60000  # CLI timeout in milliseconds

[cloud_automation.cursor]
# Cursor-specific configuration
headless = true
browser_profile = "~/.local/share/agent-browser-profiles/cursor/"
navigation_timeout = 30000
```

## Examples

### Basic Workflow

```bash
# 1. Submit a task
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "Add vim-plug plugin manager"
# Output: Session ID: ses_abc123

# 2. Follow task progress
ah agent follow-cloud-task ses_abc123

# 3. When complete, pull results
ah task cloud pull --agent jules-cloud ses_abc123
```

### Multiple Tasks in Parallel

```bash
# Submit multiple tasks
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "Add vim-plug"
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "Update README"
ah task cloud submit --agent cursor-cloud --repo username/webapp "Fix auth bug"

# List all tasks
ah task cloud list --agent jules-cloud
ah task cloud list --agent cursor-cloud
```

### Cursor Cloud with Browser Visible

Useful for debugging or first-time authentication:

```bash
# Show browser window
ah task cloud submit --agent cursor-cloud --show --repo username/repo "Add feature"

# This allows you to:
# - See what the agent is doing
# - Debug selector issues
# - Manually log in if needed
```

## Troubleshooting

### Node.js Not Found

**Error:** `Failed to execute npx tsx. Is Node.js installed?`

**Solution:**

```bash
# Install Node.js (Ubuntu/Debian)
curl -fsSL https://deb.nodesource.com/setup_20.x | sudo -E bash -
sudo apt-get install -y nodejs

# Install Node.js (macOS)
brew install node
```

### Jules CLI Not Installed

**Error:** `CLI tool not installed`

**Solution:**

```bash
# Install Jules globally
npm install -g @google/jules

# Verify installation
jules --version

# Authenticate
jules auth login
```

### Not Authenticated

**Error:** `Not authenticated with Jules/Cursor`

**Solution for Jules:**

```bash
jules auth login
```

**Solution for Cursor:**

```bash
# Run with visible browser first
ah task cloud submit --agent cursor-cloud --show --repo user/repo "task"
# Manually log in to cursor.com/agents
# Authentication is saved in browser profile
```

### Invalid Repository Format

**Error:** `Invalid repository format`

**Solution:**
Use `owner/repo` format:

```bash
# Correct
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "task"

# Wrong
ah task cloud submit --agent jules-cloud --repo dotfiles "task"
```

### Session Not Found

**Error:** `Session not found: ses_abc123`

**Possible causes:**

- Session ID is incorrect
- Session was deleted
- Using wrong agent (jules vs cursor)

**Solution:**

```bash
# List all tasks to find correct session ID
ah task cloud list --agent jules-cloud
```

### Workspace Root Not Found

**Error:** `Could not find workspace root`

**Solution:**
Run commands from within the Agent Harbor workspace:

```bash
cd /path/to/agent-harbor/cloud-automation
ah task cloud submit ...
```

### CLI Wrapper Script Not Found

**Error:** `CLI wrapper script not found`

**Solution:**
Ensure you're in the Agent Harbor workspace and the script exists:

```bash
ls scripts/cloud-agents/cli-wrapper.ts
```

## Architecture

The cloud coding CLI implementation consists of three layers:

1. **Rust CLI Layer** (`crates/ah-cli/src/cloud_coding.rs`):
   - Command-line argument parsing
   - Input validation
   - Output formatting
   - Error handling

2. **TypeScript Adapter Layer** (`scripts/cloud-agents/*.ts`):
   - `jules-cloud-adapter.ts`: Jules CLI wrapper
   - `cursor-cloud-adapter.ts`: Browser automation
   - `cloud-coding-interfaces.ts`: Shared type definitions

3. **CLI Wrapper** (`scripts/cloud-agents/cli-wrapper.ts`):
   - Bridge between Rust and TypeScript
   - JSON-based communication
   - Command routing

## See Also

- [Jules Cloud Spec](../specs/3rd-Party-Agents/Jules-Cloud.md)
- [Cursor Cloud Spec](../specs/3rd-Party-Agents/Cursor-Cloud.md)
- [Cloud Coding Interfaces](../scripts/cloud-coding-interfaces.ts)

# Cloud Coding Agent CLI

Agent Harbor provides CLI integration for Cursor Cloud, a cloud-based coding agent. It runs asynchronously in cloud infrastructure and creates pull requests.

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

2. **Browser Authentication** (for Cursor Cloud):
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

- `--agent <AGENT>`: Cloud agent to use (`cursor-cloud`, or its short form `cursor`)
- `--repo <REPO>`: Repository in `owner/repo` format
- `<PROMPT>`: Task description (what the agent should do)

**Optional Flags:**

- `--branch <NAME>`: Target branch name (auto-generated if not specified)
- `--headless`: Run cursor-cloud in headless mode (default: true)
- `--show`: Show cursor-cloud browser window

**Examples:**

```bash
# Submit task to Cursor Cloud (headless)
ah task cloud submit --agent cursor-cloud --repo username/myrepo "Fix authentication bug"

# Submit with visible browser (for debugging)
ah task cloud submit --agent cursor-cloud --show --repo username/myrepo "Add dark mode"

# Submit with custom branch name
ah task cloud submit --agent cursor-cloud --repo zah/dotfiles --branch feature/vim-plug "Add vim-plug"
```

**Output:**

```
⚙️  Submitting task to cursor-cloud...
    Repository: zah/dotfiles
    Prompt: Add vim-plug plugin manager

✓ Task submitted successfully!
  Session ID: abc123
  Status: queued
  Branch: feature/vim-plug

Monitor progress with:
  ah agent follow-cloud-task abc123
```

#### When the outcome is unknown

Submitting creates a remote task, so it is not repeated blindly. Once the request may have
reached the provider (the web form was sent), a failure to read back a session ID does not
mean the task was rejected. The adapter then reports `SUBMISSION_UNKNOWN`, with the
repository, the prompt's first line and the time of the attempt, and does not retry the
submission. Check [List Tasks](#list-tasks) for the task before submitting it again. Only
errors raised before the request left (not authenticated, invalid repository) may be
retried automatically. An adapter never invents a session ID: a submit that cannot name the
remote session is `SUBMISSION_UNKNOWN`, not a success.

### Check Task Status

Query the current status of a cloud task.

**Command:**

```bash
ah task cloud status --agent <AGENT> <SESSION_ID>
```

**Example:**

```bash
ah task cloud status --agent cursor-cloud abc123
```

**Output:**

```
Session: abc123
Repository: zah/dotfiles
Status: running
Branch: feature/vim-plug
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
ah task cloud list --agent cursor-cloud
```

**Output:**

```
cursor-cloud Tasks:

Session ID           Repository                     Status       Branch
------------------------------------------------------------------------------------------
abc123               zah/dotfiles                   running      feature/vim-plug
def456               torvalds/linux                 completed    fix-build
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
ah task cloud pull --agent cursor-cloud abc123
```

**Output:**

```
Session: abc123
Repository: zah/dotfiles
Branch: feature/vim-plug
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
- `--agent <AGENT>`: Cloud agent (`cursor-cloud`, the only one supported, when not specified)
- `--poll-interval <SECONDS>`: Poll interval in seconds (default: 5)

**Example:**

```bash
# Follow a task
ah agent follow-cloud-task abc123

# Explicitly specify agent
ah agent follow-cloud-task abc123 --agent cursor-cloud

# Custom poll interval
ah agent follow-cloud-task abc123 --poll-interval 10
```

**Output:**

```
Following task: abc123
Agent: cursor-cloud
Poll interval: 5 seconds

Status: running      | Progress: Running tests in VM...
```

When task completes:

```
✓ Task completed successfully!
  PR: https://github.com/zah/dotfiles/pull/42
  Branch: feature/vim-plug
```

## Configuration

Cloud coding agent settings can be configured in `ah.toml`:

```toml
[cloud_automation]
# Default cloud coding agent
default_agent = "cursor-cloud"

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
ah task cloud submit --agent cursor-cloud --repo zah/dotfiles "Add vim-plug plugin manager"
# Output: Session ID: abc123

# 2. Follow task progress
ah agent follow-cloud-task abc123

# 3. When complete, pull results
ah task cloud pull --agent cursor-cloud abc123
```

### Multiple Tasks in Parallel

```bash
# Submit multiple tasks
ah task cloud submit --agent cursor-cloud --repo zah/dotfiles "Add vim-plug"
ah task cloud submit --agent cursor-cloud --repo zah/dotfiles "Update README"
ah task cloud submit --agent cursor-cloud --repo username/webapp "Fix auth bug"

# List all tasks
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

### Not Authenticated

**Error:** `Not authenticated with Cursor`

**Solution:**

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
ah task cloud submit --agent cursor-cloud --repo zah/dotfiles "task"

# Wrong
ah task cloud submit --agent cursor-cloud --repo dotfiles "task"
```

### Session Not Found

**Error:** `Session not found: abc123`

**Possible causes:**

- Session ID is incorrect
- Session was deleted

**Solution:**

```bash
# List all tasks to find correct session ID
ah task cloud list --agent cursor-cloud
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
   - `cursor-cloud-adapter.ts`: Browser automation
   - `cloud-coding-interfaces.ts`: Shared type definitions

3. **CLI Wrapper** (`scripts/cloud-agents/cli-wrapper.ts`):
   - Bridge between Rust and TypeScript
   - JSON-based communication
   - Command routing

## See Also

- [Cursor Cloud Spec](../specs/3rd-Party-Agents/Cursor-Cloud.md)
- [Cloud Coding Interfaces](../scripts/cloud-coding-interfaces.ts)

# Cursor Cloud — Integration Notes

> This document describes Cursor's **cloud handoff and agent execution** capabilities. For the local CLI tool, see [Cursor-CLI.md](Cursor-CLI.md).

## Overview

Cursor Cloud Agents allow you to delegate tasks to run in Cursor's cloud infrastructure, enabling asynchronous background execution while you continue working locally or monitor progress via web/mobile at cursor.com/agents.

- **Website**: <https://cursor.com/agents>
- **Documentation**: <https://cursor.com/docs/agent/overview>
- **CLI Tool**: `cursor-agent` (same binary, different mode)
- **Release Date**: January 16, 2026
- **Short description**: Cloud-based async coding agent with CLI-to-cloud handoff

## Key Features

### Cloud Handoff

- Start task in CLI, send to cloud with `&` prefix
- Tasks continue running in Cursor's cloud infrastructure
- Monitor and interact via web (cursor.com/agents) or mobile
- Pick up conversations across devices

### Cloud Agent Modes

- **Plan mode**: Design approach before coding (`/plan` or `--mode=plan`)
- **Ask mode**: Explore code without making changes (`/ask` or `--mode=ask`)
- **Code mode**: Full coding agent execution

## Task Start-up Command

**Cloud handoff from CLI:**

```bash
# Start conversation and send to cloud
cursor-agent "& implement user authentication with JWT"

# Or prepend & to any message in interactive session
cursor-agent
> & add unit tests for auth module
```

**Cloud agent via web:**

- Navigate to <https://cursor.com/agents>
- Select repository
- Describe task
- Agent runs in cloud VM

## Cloud Handoff Syntax

**Prepend `&` to send message to cloud:**

```bash
# In CLI
cursor-agent "& fix all TypeScript errors"

# Interactive mode
cursor-agent
> & refactor database layer
```

**Response:**

- Task is sent to cloud
- Returns cloud session URL
- Access at cursor.com/agents to monitor

## Monitoring Cloud Tasks

**Via Web Interface:**

- Navigate to <https://cursor.com/agents>
- View running tasks
- Monitor progress
- Review diffs
- Create pull requests

**Via CLI:**

```bash
# List cloud agents (not yet documented)
cursor-agent list-cloud

# Resume cloud session in CLI (not yet documented)
cursor-agent resume-cloud <session-id>
```

## Agent Harbor Integration Strategy

For Cursor cloud tasks, Agent Harbor would:

1. **Submit Task**:

   ```bash
   ah task --agent cursor-cloud \
     --repo zah/dotfiles-vim \
     "& add fuzzy finder integration"
   ```

2. **Implementation**:
   - Spawns `cursor-agent "& <prompt>"`
   - Parses cloud session URL from output
   - Stores session ID/URL for monitoring

3. **Monitor Task**:

   ```bash
   ah agent follow-cloud-task <SESSION_ID>
   ```

4. **Implementation**:
   - Could poll web interface at cursor.com/agents
   - Or use CLI resume commands if available
   - Alert when task completes

## Authentication

Uses same authentication as local Cursor CLI:

```bash
# Login with Cursor account
cursor-agent login

# Check status
cursor-agent status

# Or use API key
export CURSOR_API_KEY=your-key
cursor-agent "& <task>"
```

## Pricing

Requires Cursor subscription (same as local CLI):

- Pro plan includes cloud agent access
- Concurrent task limits based on plan

## Output Format

Cloud handoff response (text parsing required):

```
Sending task to cloud...
Cloud session created: https://cursor.com/agents/session/abc123
Monitor at: cursor.com/agents
```

## Known Issues

- Cloud handoff commands not fully documented
- No programmatic API for monitoring cloud tasks
- Status polling requires web scraping or waiting for API

## Verification Status

✅ **Verified cloud execution**: Announced January 16, 2026, confirmed to run in Cursor's cloud infrastructure

## Recent Updates

**January 16, 2026**:

- Added cloud handoff with `&` prefix
- Introduced Plan mode and Ask mode
- Enabled web/mobile monitoring at cursor.com/agents

## References

- [Cursor CLI Changelog - Jan 16, 2026](https://cursor.com/changelog/cli-jan-16-2026)
- [Cursor Community Forum Announcement](https://forum.cursor.com/t/cursor-cli-jan-16-2026-cli-agent-modes-and-cloud-handoff/149171)
- [Cursor Agent Overview](https://cursor.com/docs/agent/overview)

## Related Documentation

- **Local CLI**: See [Cursor-CLI.md](Cursor-CLI.md) for local execution features
- **Web Interface**: <https://cursor.com/agents> for browser-based task management

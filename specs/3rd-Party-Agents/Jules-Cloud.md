# Jules Cloud — Integration Notes

> This document describes Jules' **cloud-based asynchronous coding agent** capabilities via `jules remote` commands. For the local CLI tool, see [Gemini-CLI.md](Gemini-CLI.md).

## Overview

Jules is Google's autonomous AI coding agent that runs tasks asynchronously in cloud-based VMs. Unlike local CLI tools that run on your machine, Jules remote sessions execute in Google's infrastructure, allowing you to delegate work and move on while Jules handles the task.

- **Website**: <https://jules.google.com>
- **Documentation**: <https://jules.google/docs/cli/reference/>
- **CLI Tool**: `jules` (installed via npm)
- **Version**: Latest stable (out of beta as of 2026)
- **Short description**: Cloud-based asynchronous coding agent with GitHub integration

## Key Features

### Cloud Execution

- Tasks run in Google's cloud VMs (not on your local machine)
- Asynchronous operation - delegate work and continue other tasks
- GitHub integration - clones repos, creates branches, submits PRs
- Multiple concurrent tasks (up to 15-60 depending on plan)

### Remote Commands

```bash
# List connected repositories
jules remote list --repo

# Create new remote session (cloud task)
jules remote new --repo <repo_name> --session "<prompt>"

# Start multiple parallel sessions for the same prompt
jules remote new --repo <repo_name> --session "<prompt>" --parallel 5

# Pull results from completed session
jules remote pull --session <session_id>
```

## Task Start-up Command

**Cloud task submission:**

```bash
# Submit async task to run in cloud VM
jules remote new --repo zah/dotfiles-vim --session "Add vim-plug plugin manager"

# Multiple parallel attempts
jules remote new --repo torvalds/linux --session "write unit tests" --parallel 3
```

**Response:**

- Returns session ID
- Task executes in cloud VM
- You can close terminal and check back later

## Session Monitoring

```bash
# List active sessions
jules remote list

# Check session status
jules remote status --session <session_id>

# Pull completed work
jules remote pull --session <session_id>
```

## GitHub Integration

Jules automatically:

1. Clones the repository to a cloud VM
2. Creates a new branch for changes
3. Executes the task (may take minutes to hours)
4. Runs tests in the VM
5. Creates a pull request when complete

## Pricing & Limits

**Free Plan** (during beta):

- 15 tasks per day
- 3 concurrent tasks
- Powered by Gemini 2.5 Pro

**Google AI Pro Plan** ($19.99/month):

- 100 tasks per day
- 15 concurrent tasks
- Higher access to latest models

**Ultra Plan**:

- 300 tasks per day
- 60 concurrent tasks
- Priority access to Gemini 3 Pro

## Authentication

```bash
# Authenticate with Google account
jules auth login

# Check auth status
jules auth status
```

## Agent Harbor Integration Strategy

For Jules cloud tasks, Agent Harbor would:

1. **Submit Task**:

   ```bash
   ah task --agent jules-cloud \
     --repo zah/dotfiles-vim \
     "Add vim-plug plugin manager"
   ```

2. **Implementation**:
   - Spawns `jules remote new --repo <repo> --session "<prompt>"`
   - Captures session ID from output
   - Stores session ID for monitoring

3. **Parallel attempts** (`ah task cloud submit --agent jules-cloud --parallel N`):
   - With `parallel: N` (at most 5), Jules starts N sessions for the same task.
     `submitTask` returns all of them: `TaskSubmitResult.sessionIds` lists every session id
     (one entry when N is 1), and `sessionId` stays as the first for compatibility.
   - Each session is an ordinary Agent Harbor cloud session: status, results and pull work
     per id, and the user picks the best one. `ah task cloud submit --parallel N` prints one
     "Session ID" line per session.
   - The ids come from the `jules remote new` output; when it prints fewer than N, the
     adapter lists the others with `jules remote list --session`, matching the repository,
     the prompt and a creation time after the submission.
   - ☐ Not implemented:
     [the adapter returns one session id](../../issues/2026-12-04-jules-parallel-submission-returns-one-session-id-of-the-n-sessions-it-starts.org).

4. **Monitor Task**:

   ```bash
   ah agent follow-cloud-task <SESSION_ID>
   ```

5. **Implementation**:
   - Polls `jules remote status --session <id>`
   - Streams progress updates
   - Alerts when PR is created

## Output Format

Jules remote commands output text (no JSON mode), typical format:

```
Session created: ses_abc123
Repository: zah/dotfiles-vim
Status: Running
Branch: jules-ses_abc123
VM: Running in cloud...
```

## Known Issues

- No structured JSON output from remote commands (text parsing required)
- Session status polling interval not documented
- Pull results format not fully specified

## Verification Status

✅ **Verified cloud execution**: Jules remote sessions confirmed to run in Google cloud VMs, not locally

## References

- [Jules CLI Reference](https://jules.google/docs/cli/reference/)
- [Jules Tools Announcement](https://developers.googleblog.com/en/meet-jules-tools-a-command-line-companion-for-googles-async-coding-agent/)
- [Agentic coding with Google Jules](https://www.infoworld.com/article/4086269/agentic-coding-with-google-jules.html)

## Related Documentation

- **Local CLI**: See [Gemini-CLI.md](Gemini-CLI.md) for local execution features
- **Web Interface**: <https://jules.google.com> for browser-based task management

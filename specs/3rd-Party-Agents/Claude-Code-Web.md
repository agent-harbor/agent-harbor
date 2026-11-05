# Claude Code for Web — Integration Notes

> This document describes Anthropic's **cloud-based asynchronous coding agent** accessible at claude.ai/code. For the local CLI tool, see [Claude-Code.md](Claude-Code.md).

## Overview

Claude Code for web is an asynchronous coding agent that runs tasks in Anthropic's secure cloud sandbox. It connects to GitHub repositories and can clone, edit, test, and propose fixes without requiring local setup.

- **Website**: <https://claude.ai/code>
- **Documentation**: <https://docs.anthropic.com/claude-code/>
- **Environment**: Anthropic cloud sandbox
- **Beta Release**: October 2025
- **Short description**: Cloud-based async coding agent with GitHub integration and mobile support

## Key Features

### Cloud Execution

- Tasks run in Anthropic's secure cloud containers
- Asynchronous operation with background task support
- GitHub integration (clone, branch, commit, PR)
- Mobile support via Claude iOS app
- "Teleport" feature to transfer sessions to local CLI

### Async Background Tasks

- Long-running tasks can be pushed to background with `Ctrl+B`
- Parallel task execution (queue multiple tasks)
- Continue other work while tasks run in cloud
- Resume sessions across devices (web, mobile, local CLI)

## GitHub Integration

**Setup:**

1. Navigate to <https://claude.ai/code/onboarding>
2. Click "Connect to GitHub"
3. Authorize Anthropic GitHub app
4. Select repositories (all or specific)
5. Start coding tasks

**Capabilities:**

- Clone repository to cloud container
- Create branches
- Edit files
- Run tests in sandboxed environment
- Create pull requests
- Multi-file changes with context awareness

## Task Start-up Methods

**Via Web Interface:**

```
1. Navigate to https://claude.ai/code
2. Select connected repository
3. Describe task in chat interface
4. Claude Code executes in cloud container
5. Review proposed changes
6. Create PR or download changes
```

**Background Task Workflow:**

```
1. Start task in web interface
2. Press Ctrl+B to background the task
3. Continue with other work
4. Claude Code runs task in background
5. Notification when task completes
```

**Teleport to Local CLI:**

```
1. Complete task in web interface
2. Use "teleport" feature
3. Downloads both:
   - Chat transcript
   - Edited files
4. Continue work locally in Claude Code CLI
```

## Authentication

**Requirements:**

- Claude Pro or Max subscription
- GitHub account for repository integration
- GitHub OAuth authorization

**Setup:**
No API keys needed - uses web-based OAuth flow.

## Agent Harbor Integration Strategy

### Environment bootstrap (implemented)

Like the other hosted providers, Claude Code cloud sessions can run the
Agent Harbor "go" / `start-work` protocol. The environment's setup script
runs `claude-code-setup`, which registers `claude-code-session-start` as a
SessionStart hook. See [docs/Claude-Code-Cloud-Setup.md](../../docs/Claude-Code-Cloud-Setup.md)
for setup steps and how the legacy `codex-setup` steps map to the cached
setup-script phase and the per-session hook phase.

### Task submission and monitoring (proposed)

For Claude Code web, Agent Harbor would need **browser automation** (not CLI):

1. **Submit Task via Browser**:

   ```bash
   ah task --agent claude-code-web \
     --repo zah/dotfiles-vim \
     "Add fuzzy finder integration"
   ```

2. **Implementation**:
   - Uses Playwright to navigate to claude.ai/code
   - Selects repository via DOM interaction
   - Types task description in chat
   - Captures task session ID
   - Triggers background mode (Ctrl+B)

3. **Monitor Task**:

   ```bash
   ah agent follow-cloud-task <SESSION_ID>
   ```

4. **Implementation**:
   - Polls web interface via Playwright
   - Checks for completion notifications
   - Extracts PR URL when created
   - Downloads changes if requested

## Monitoring Progress

**Web Interface:**

- Real-time chat updates showing progress
- File diff view as changes are made
- Test execution results
- Error messages and blockers

**Notifications:**

- Browser notifications when background tasks complete
- Email notifications (if configured)
- Mobile push notifications (iOS app)

## Pricing & Limits

**Subscription Requirements:**

- Claude Pro: $20/month (includes Claude Code web access)
- Claude Max: Higher tier with increased usage limits

**Resource Limits:**

- Task duration limits (specific limits not publicly documented)
- Concurrent task limits based on subscription
- API usage tied to Claude API quota

## Output Format

**Web Interface:**

- Real-time chat responses (text/markdown)
- Inline file diffs
- PR creation confirmation with link
- Download option for local application

**No Programmatic API:**

- Browser automation required for programmatic access
- No JSON/structured output mode
- Screen scraping or Playwright-based interaction needed

## Teleport Feature

**Sync to Local CLI:**

```
1. Complete task in web interface
2. Click "Teleport to local"
3. Receives download with:
   - .claude-session/ (chat history)
   - Modified files in proper structure
4. Open in local Claude Code CLI:
   claude-code --resume <session-id>
```

**Benefits:**

- Seamless transition from web to local
- Preserves full context
- Continue refining locally with full CLI capabilities

## Known Issues

- **Beta status**: Feature still evolving, may have limitations
- **Browser required**: No direct API/CLI for cloud tasks
- **Subscription required**: Requires paid Claude plan
- **GitHub dependency**: Must use GitHub (no GitLab/Bitbucket)
- **Mobile limitations**: iOS app has limited functionality vs web

## Verification Status

✅ **Verified cloud execution**: Confirmed to run in Anthropic's cloud containers as of October 2025

## Recent Updates

**October 2025:**

- Initial launch of Claude Code for web
- GitHub integration
- Background task support (Ctrl+B)
- Teleport feature for local sync

**January 2026:**

- iOS app integration
- Improved async task management
- Enhanced PR creation workflow

## References

- [Claude Code for web announcement](https://simonwillison.net/2025/Oct/20/claude-code-for-web/)
- [Claude Code arrives on the web](https://tessl.io/blog/anthropic-brings-claude-code-to-the-web-and-mobile/)
- [DataCamp Claude Code 2.1 guide](https://www.datacamp.com/tutorial/claude-code-2-1-guide)

## Related Documentation

- **Local CLI**: See [Claude-Code.md](Claude-Code.md) for local execution features
- **Claude Code Hooks**: See [Claude-Code-Hooks.md](Claude-Code-Hooks.md) for Time Travel integration

# OpenAI Codex Web — Integration Notes

> This document describes OpenAI's **cloud-based asynchronous coding agent** accessible at chatgpt.com/codex. For the local CLI tool, see [OpenAI-Codex-CLI.md](OpenAI-Codex-CLI.md).

## Overview

OpenAI Codex web is a cloud-based software engineering agent that runs coding tasks asynchronously in remote sandboxes. It integrates with GitHub to handle multi-file changes, run tests, and create pull requests.

- **Website**: <https://chatgpt.com/codex>
- **Documentation**: <https://developers.openai.com/codex/quickstart/>
- **Environment**: OpenAI cloud sandboxes
- **Availability**: ChatGPT Plus, Pro, Business, Enterprise, Edu
- **Short description**: Cloud-based async coding agent with GitHub integration and PR tagging

## Key Features

### Cloud Execution

- Tasks run in OpenAI's remote cloud sandboxes
- Asynchronous background operation
- GitHub integration (clone, test, PR creation)
- Real-time log monitoring or background execution
- Multi-file changes with repository-wide context

### Background Task Support

- Delegate long-running tasks to cloud sandboxes
- Let tasks run in background while you continue other work
- Monitor progress via real-time logs (optional)
- Receive notifications when tasks complete
- Review changes in diff view

## GitHub Integration

**Setup:**

1. Navigate to <https://chatgpt.com/codex>
2. Click "Get Started" (requires ChatGPT Plus/Pro)
3. Connect GitHub repository:
   - OAuth authorization
   - Repository selection
   - Environment configuration
4. Ready to submit tasks

**PR Comment Tagging:**

- Tag `@codex` in GitHub PR comments
- Codex analyzes PR and performs requested tasks
- Posts results as PR comment
- Can create follow-up commits

## Task Start-up Methods

**Via Web Interface:**

```
1. Navigate to https://chatgpt.com/codex
2. Select environment/workspace from dropdown
3. Type task description in input
4. Click "Code" button (or "Ask" for questions)
5. Task runs in cloud sandbox
6. Review results in diff view
7. Create pull request or apply locally
```

**Via GitHub PR Comment:**

```
1. Open pull request on GitHub
2. Comment: @codex add unit tests for new auth methods
3. Codex responds and executes task
4. Reviews results in PR thread
```

**Task Types:**

- **Code**: Autonomous coding task (creates changes)
- **Ask**: Question about codebase (no changes)

## Environment Management

**Workspace Selection:**

- Dropdown selector shows connected repos
- Organization > Repository hierarchy
- Branch selection (optional)
- Internet access toggle
- Setup scripts (optional)

**Configuration Options:**

- Repository selection
- Branch selection
- Internet access toggle for dependencies
- Data controls and privacy settings

## Monitoring Progress

**Real-time Logs:**

- View logs as task executes
- See file modifications in progress
- Monitor test execution
- Track errors and blockers

**Background Mode:**

- Let task run without monitoring
- Typical duration: 1-30 minutes
- Notification when complete
- Diff view ready for review

**Task States:**

| State     | Indicator               | Notes                      |
| --------- | ----------------------- | -------------------------- |
| Queued    | "Starting..." + spinner | Task accepted, pending     |
| Running   | Log output streaming    | Task actively executing    |
| Completed | Diff view shown         | Task finished successfully |
| Failed    | Error message displayed | Task encountered error     |

## Output & Results

**Diff View:**

- File-by-file changes
- Syntax highlighting
- Inline comments explaining changes
- Test results summary

**Pull Request Creation:**

- Click "Create Pull Request" button
- Auto-generated PR description from task
- Branch name auto-generated
- Commit message from task description
- Links to Codex session

**Alternative Actions:**

- Apply changes locally (download)
- Discard changes
- Refine and re-run

## Authentication

**Requirements:**

- ChatGPT Plus ($20/mo), Pro ($200/mo), Team, or Enterprise
- GitHub account for repository integration
- GitHub OAuth authorization

**Free Plan Limitation:**
Shows "Upgrade to try it" message - Codex requires paid plan.

## Agent Harbor Integration Strategy

For OpenAI Codex web, Agent Harbor would need **browser automation**:

1. **Submit Task via Browser**:

   ```bash
   ah task --agent codex-web \
     --workspace my-repo \
     --branch feature/auth \
     "Implement JWT authentication middleware"
   ```

2. **Implementation**:
   - Uses Playwright to navigate to chatgpt.com/codex
   - Selects workspace from dropdown
   - Types task description
   - Clicks "Code" button
   - Captures task ID/session

3. **Monitor Task**:

   ```bash
   ah agent follow-cloud-task <TASK_ID>
   ```

4. **Implementation**:
   - Polls web interface via Playwright
   - Extracts log output or waits for completion
   - Detects diff view appearance
   - Captures PR URL when created

## Pricing & Limits

**Subscription Requirements:**

- ChatGPT Plus: $20/month
- ChatGPT Pro: $200/month (higher limits)
- ChatGPT Business/Enterprise: Team pricing
- ChatGPT Edu: Educational pricing

**Resource Limits:**

- Task duration: typically 1-30 minutes
- Concurrent tasks: based on plan
- API usage tied to ChatGPT subscription

## Output Format

**Web Interface:**

- Real-time log streaming (text)
- Diff view (HTML/visual)
- PR creation confirmation
- No structured JSON output

**GitHub PR:**

- PR description in markdown
- Code changes as GitHub diff
- Comments explaining rationale
- Test results summary

## Known Issues

- **Subscription required**: Free ChatGPT users cannot access Codex
- **Browser automation required**: No programmatic API for task submission
- **UI changes**: Web interface may change, breaking selectors
- **Timeout handling**: Very long tasks may timeout
- **No JSON mode**: Structured output requires screen scraping

## Verification Status

✅ **Verified cloud execution**: Confirmed to run in OpenAI cloud sandboxes, supports background task execution

## Recent Updates

**January 2026 - GPT-5.2-Codex:**

- Most advanced agentic coding model
- Available in all Codex surfaces
- Improved multi-file reasoning
- Better test generation

## References

- [Codex Quickstart](https://developers.openai.com/codex/quickstart/)
- [Using Codex with ChatGPT plan](https://help.openai.com/en/articles/11369540-using-codex-with-your-chatgpt-plan)
- [OpenAI Codex overview](https://openai.com/codex/)
- [GPT-5 Codex guide](https://medium.com/@evolutionaihub/gpt-5-codex-how-to-use-codex-in-ide-cli-or-cloud-the-complete-guide-dcad151523aa)

## Related Documentation

- **Local CLI**: See [OpenAI-Codex-CLI.md](OpenAI-Codex-CLI.md) for local execution features
- **Milestones**: See [Codex Cloud Environments](../../milestones/2026-12-14-Codex-Cloud-Environments.milestones.org) for environment creation and editing, and [Cloud Sessions](../../milestones/2026-11-19-Cloud-Sessions.milestones.org) for provider workflow follow-ups. The [archived Codex tracker](../../docs/archive/milestone-status/Cloud-Providers/Codex.md) preserves the original workflow and pending states.

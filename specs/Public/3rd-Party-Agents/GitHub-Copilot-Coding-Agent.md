# GitHub Copilot Coding Agent — Integration Notes

> This document describes GitHub's **cloud-based asynchronous coding agent** that runs in GitHub Actions. For the local CLI tool, see [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md).

## Overview

GitHub Copilot coding agent is an autonomous SWE agent that runs in GitHub Actions-powered ephemeral environments to complete development tasks assigned through GitHub issues or Copilot Chat, then creates pull requests for review.

- **Website**: <https://github.com/features/copilot/agents>
- **Documentation**: <https://docs.github.com/en/copilot/concepts/agents/coding-agent/about-coding-agent>
- **Environment**: GitHub Actions (cloud-based)
- **Public Preview**: May 19, 2025
- **Short description**: Cloud-based autonomous coding agent triggered by issue assignment

## Key Features

### Cloud Execution

- Runs in ephemeral GitHub Actions environments (not local)
- Asynchronous operation - works like a teammate
- GitHub-native integration - assign issues to Copilot
- Automated PR creation with test results

### Issue Assignment Workflow

1. Create or select a GitHub issue
2. Assign issue to `@copilot`
3. Copilot automatically analyzes the issue
4. Runs in GitHub Actions environment
5. Explores repository for context
6. Writes code and runs tests
7. Creates pull request for review

## Task Start-up Methods

**Via GitHub Issues:**

```
1. Navigate to github.com/owner/repo/issues
2. Create new issue or select existing
3. Assign to: @copilot
4. Copilot coding agent starts automatically
```

**Via GitHub Copilot Chat:**

```
1. Open Copilot Chat in VS Code or GitHub
2. Delegate task: "/delegate fix bug in auth.ts"
3. Copilot creates issue and assigns to itself
4. Task runs in GitHub Actions
```

**Via CLI (delegate command):**

```bash
# From local Copilot CLI session, hand off to cloud agent
copilot
> /delegate complete the TODO comments in src/
```

## GitHub Actions Environment

**Ephemeral Development Environment:**

- Each task gets isolated GitHub Actions runner
- Full repository access (read/write)
- Can execute tests and linters
- Network access for dependencies
- Terminated after task completion

**Capabilities:**

- Clone repository
- Create branches
- Make commits
- Run tests/linters
- Open pull requests
- Add PR comments

## Monitoring Progress

**GitHub Issue Comments:**

- Copilot posts updates as issue comments
- Shows progress, blockers, questions
- Links to running workflow

**GitHub Actions Tab:**

- View workflow runs
- See logs and outputs
- Monitor resource usage

**Pull Requests:**

- Copilot creates draft PR when ready
- Includes test results
- Requests review from assignees

## Authentication & Permissions

**Requirements:**

- GitHub Copilot Pro, Pro+, Business, or Enterprise subscription
- Repository write access for Copilot
- GitHub Actions enabled on repository

**Setup:**
No authentication needed - uses GitHub's built-in permissions via issue assignment.

## Agent Harbor Integration Strategy

For GitHub Copilot coding agent, Agent Harbor would:

1. **Submit Task via Issue Creation**:

   ```bash
   ah task --agent github-copilot-cloud \
     --repo zah/dotfiles-vim \
     "Add plugin manager integration"
   ```

2. **Implementation**:
   - Uses GitHub API to create issue
   - Assigns issue to `@copilot`
   - Captures issue number and workflow ID

3. **Monitor Task**:

   ```bash
   ah agent follow-cloud-task <ISSUE_NUMBER>
   ```

4. **Implementation**:
   - Polls GitHub issue comments
   - Monitors GitHub Actions workflow status
   - Alerts when PR is created
   - Shows test results

## GitHub API Integration

**Create Issue and Assign:**

```bash
# Create issue via GitHub API
curl -X POST \
  -H "Authorization: Bearer $GITHUB_TOKEN" \
  -H "Accept: application/vnd.github+json" \
  https://api.github.com/repos/owner/repo/issues \
  -d '{
    "title": "Task: Add plugin manager",
    "body": "Please add vim-plug plugin manager integration",
    "assignees": ["copilot"]
  }'
```

**Monitor Workflow:**

```bash
# List workflow runs for issue
curl -H "Authorization: Bearer $GITHUB_TOKEN" \
  https://api.github.com/repos/owner/repo/actions/runs
```

**Get Issue Comments:**

```bash
# Get Copilot's progress updates
curl -H "Authorization: Bearer $GITHUB_TOKEN" \
  https://api.github.com/repos/owner/repo/issues/123/comments
```

## Output Format

GitHub Copilot coding agent communicates via:

1. **Issue comments**: Progress updates, questions, blockers
2. **Workflow logs**: Detailed execution logs in Actions tab
3. **Pull request**: Final deliverable with code changes
4. **PR comments**: Test results, rationale, review requests

## Pricing & Limits

**Plan Requirements:**

- GitHub Copilot Pro: $10/month per user
- GitHub Copilot Pro+: $19/month per user
- GitHub Copilot Business: $19/month per user
- GitHub Copilot Enterprise: $39/month per user

**Resource Limits:**

- Constrained by GitHub Actions minutes quota
- Typical task: 5-30 minutes of runner time
- Complex tasks may timeout after extended periods

## Known Issues

- **GitHub Actions requirement**: Repository must have Actions enabled
- **Public preview limitations**: Feature still evolving, may have bugs
- **Timeout handling**: Long-running tasks may hit workflow timeouts
- **No direct CLI**: Must use GitHub API or web UI for task submission
- **Enterprise features**: Some capabilities require Enterprise plan

## Verification Status

✅ **Verified cloud execution**: Confirmed to run in GitHub Actions environments, not locally

## References

- [GitHub Copilot coding agent docs](https://docs.github.com/en/copilot/concepts/agents/coding-agent/about-coding-agent)
- [Getting started with agentic workflows](https://github.blog/ai-and-ml/github-copilot/github-copilot-coding-agent-101-getting-started-with-agentic-workflows-on-github/)
- [VS Code Copilot coding agent](https://code.visualstudio.com/docs/copilot/copilot-coding-agent)

## Related Documentation

- **Local CLI**: See [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md) for local execution features
- **Copilot Chat**: Integrated in VS Code and github.com for task delegation

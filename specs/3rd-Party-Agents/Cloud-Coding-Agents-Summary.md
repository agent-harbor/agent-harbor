# Cloud Coding Agents — Research Summary

**Date**: 2026-01-26
**Research Question**: Which coding agent services support cloud-based async task execution?

## Executive Summary

All five major coding agent services offer **cloud-based asynchronous task execution**, allowing users to delegate coding work that runs in remote environments. However, they differ significantly in their interfaces and integration approaches:

- **Jules** has the best CLI support for cloud tasks
- **GitHub Copilot** uses native GitHub integration (issue assignment)
- **Cursor, Claude Code, and Codex** require browser automation for cloud task submission

## Comparison Matrix

| Service            | Cloud Async | CLI for Cloud Tasks     | Browser Automation | GitHub Integration | Notes                        |
| ------------------ | ----------- | ----------------------- | ------------------ | ------------------ | ---------------------------- |
| **Jules**          | ✅ Yes      | ✅ Yes (`jules remote`) | ❌ No              | ✅ OAuth           | **Best CLI support**         |
| **GitHub Copilot** | ✅ Yes      | ⚠️ Delegate only        | ✅ Yes (API)       | ✅ Native (issues) | **Best GitHub integration**  |
| **Cursor**         | ✅ Yes      | ⚠️ Handoff (`&`)        | ✅ Yes             | ✅ OAuth           | Cloud handoff via `&` prefix |
| **Claude Code**    | ✅ Yes      | ❌ No                   | ✅ Yes             | ✅ OAuth           | Web-only cloud tasks         |
| **Codex**          | ✅ Yes      | ❌ No                   | ✅ Yes             | ✅ OAuth + PR tags | Web UI + PR comments         |

**Legend:**

- ✅ Yes: Full support
- ⚠️ Partial: Limited support (handoff only, not full management)
- ❌ No: Not supported

## Detailed Service Breakdown

### 1. Jules (Google) - CLI Recommended

**Cloud Interface**: <https://jules.google.com>
**Cloud CLI**: `jules remote` commands
**Documentation**: [Jules-Cloud.md](Jules-Cloud.md)

**Why Jules is Best for CLI Integration:**

- Dedicated `jules remote new` command for cloud task submission
- `jules remote list` to view active tasks
- `jules remote pull` to retrieve results
- `--parallel` flag for concurrent tasks
- Text output (structured parsing needed)

**Example:**

```bash
jules remote new --repo zah/dotfiles-vim --session "Add plugin manager"
```

**Agent Harbor Strategy**: ✅ **Use CLI wrapper**

- Spawn `jules remote` commands
- Parse text output for session IDs
- Poll for status and results
- Most reliable integration path

---

### 2. GitHub Copilot - GitHub API Recommended

**Cloud Interface**: <https://github.com/features/copilot/agents>
**Cloud Method**: GitHub issue assignment
**Documentation**: [GitHub-Copilot-Coding-Agent.md](GitHub-Copilot-Coding-Agent.md)

**Why GitHub API is Best:**

- Native GitHub integration via issue assignment
- No browser automation needed
- Programmatic API (GitHub REST/GraphQL)
- Runs in GitHub Actions (transparent execution)
- Progress via issue comments and workflow logs

**Example:**

```bash
# Via GitHub API
gh api repos/owner/repo/issues -f title="Task" -f assignees[]=copilot
```

**Agent Harbor Strategy**: ✅ **Use GitHub API**

- Create issue via GitHub API
- Assign to `@copilot`
- Monitor via issue comments and Actions API
- Most GitHub-native approach

---

### 3. Cursor - Browser Automation Required

**Cloud Interface**: <https://cursor.com/agents>
**Cloud Method**: CLI handoff with `&` prefix or web UI
**Documentation**: [Cursor-Cloud.md](Cursor-Cloud.md)

**Why Browser Automation Needed:**

- CLI `&` prefix hands off to cloud but doesn't provide full task management
- No programmatic API for monitoring cloud tasks
- Web interface required for status and results
- Cloud sessions managed via web UI

**Example:**

```bash
# CLI handoff (sends to cloud but requires web for monitoring)
cursor-agent "& implement auth middleware"

# Returns: Cloud session: https://cursor.com/agents/session/abc123
# Must visit web UI to monitor progress
```

**Agent Harbor Strategy**: ⚠️ **Use browser automation**

- Playwright to navigate cursor.com/agents
- Submit task via DOM interaction
- Poll for completion status
- Extract PR URLs and results

---

### 4. Claude Code - Browser Automation Required

**Cloud Interface**: <https://claude.ai/code>
**Cloud Method**: Web UI only
**Documentation**: [Claude-Code-Web.md](Claude-Code-Web.md)

**Why Browser Automation Needed:**

- No CLI support for cloud task submission
- Cloud tasks only via web interface
- Async background mode with Ctrl+B
- "Teleport" feature to sync with local CLI (but doesn't help with submission)

**Example:**

```
# Web interface only
1. Navigate to claude.ai/code
2. Select repository
3. Type task in chat
4. Press Ctrl+B for background mode
```

**Agent Harbor Strategy**: ⚠️ **Use browser automation**

- Playwright to navigate claude.ai/code
- Select repository via dropdown
- Type task in chat interface
- Trigger background mode (Ctrl+B)
- Poll for completion notifications

---

### 5. OpenAI Codex - Browser Automation Required

**Cloud Interface**: <https://chatgpt.com/codex>
**Cloud Method**: Web UI or GitHub PR comments
**Documentation**: [OpenAI-Codex-Web.md](OpenAI-Codex-Web.md)

**Why Browser Automation Needed:**

- No CLI support for cloud task submission
- Web UI primary interface
- PR comment tagging (`@codex`) is GitHub-only
- Real-time logs or background execution modes

**Example:**

```
# Web interface
1. Navigate to chatgpt.com/codex
2. Select workspace/environment
3. Type task description
4. Click "Code" button

# GitHub PR comment (alternative)
Comment: @codex add unit tests for auth
```

**Agent Harbor Strategy**: ⚠️ **Use browser automation** (or GitHub API for PR tagging)

- Playwright to navigate chatgpt.com/codex
- Select workspace dropdown
- Type task and click "Code"
- Monitor via log streaming or wait for diff view
- Alternative: Use GitHub API for PR comment tagging

---

## Implementation Recommendations

### Phase 1: CLI-Based Integration (Fastest to Implement)

**Implement:**

1. ✅ **Jules via CLI** (`jules remote` commands)
   - Wrapper around `jules remote new/list/pull`
   - Text parsing for session IDs
   - Polling for status

2. ✅ **GitHub Copilot via GitHub API**
   - Issue creation via API
   - Assignment to `@copilot`
   - Monitor via issue comments and Actions

**Timeline**: 2-4 days per service
**Reliability**: High (stable CLIs and APIs)
**Maintenance**: Low (versioned APIs, less prone to breaking)

### Phase 2: Browser Automation (More Complex)

**Implement:** 3. ⚠️ **Cursor via Browser** (Playwright) 4. ⚠️ **Claude Code via Browser** (Playwright) 5. ⚠️ **Codex via Browser** (Playwright)

**Timeline**: 4-8 days per service
**Reliability**: Medium (UI changes can break selectors)
**Maintenance**: High (requires selector updates)

### Phase 3: Hardening (Production Readiness)

**Apply to all services:**

- Retry logic for transient failures
- Anti-detection for browser automation
- Error recovery and auth handling
- Performance monitoring
- Rate limit handling

## Key Findings

1. **Jules has the best CLI support** for cloud coding agents
   - Dedicated `jules remote` commands
   - No browser automation needed
   - Recommended for initial implementation

2. **GitHub Copilot has native integration** via GitHub
   - Issue-based task assignment
   - GitHub API for everything
   - No browser automation needed
   - Recommended for GitHub-heavy workflows

3. **Cursor, Claude Code, and Codex require browser automation**
   - No programmatic APIs for cloud tasks
   - Web UIs as primary interface
   - Higher implementation complexity
   - More maintenance overhead

4. **All services support async cloud execution**
   - Tasks run in remote VMs/containers
   - Background operation while you continue work
   - GitHub integration (OAuth or native)
   - PR creation as deliverable

## Next Steps

Based on user's request to start with **Jules and Cursor** (already configured):

1. **Jules**: Implement via CLI wrapper
   - `jules remote new/list/pull` commands
   - Text parsing for session management
   - Estimated: 2-3 days

2. **Cursor**: Implement via browser automation
   - Playwright navigation to cursor.com/agents
   - DOM interaction for task submission
   - Polling for completion
   - Estimated: 4-6 days

## Related Documentation

### Cloud Service Docs

- [Jules-Cloud.md](Jules-Cloud.md) - Jules cloud async tasks
- [GitHub-Copilot-Coding-Agent.md](GitHub-Copilot-Coding-Agent.md) - GitHub Copilot cloud agent
- [Cursor-Cloud.md](Cursor-Cloud.md) - Cursor cloud handoff
- [Claude-Code-Web.md](Claude-Code-Web.md) - Claude Code web interface
- [OpenAI-Codex-Web.md](OpenAI-Codex-Web.md) - Codex web interface

### Local CLI Docs

- [Gemini-CLI.md](Gemini-CLI.md) - Jules local CLI
- [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md) - Copilot local CLI
- [Cursor-CLI.md](Cursor-CLI.md) - Cursor local CLI
- [Claude-Code.md](Claude-Code.md) - Claude Code local CLI
- [OpenAI-Codex-CLI.md](OpenAI-Codex-CLI.md) - Codex local CLI

### Parent Specs

- [milestones/Cloud-Providers/](../../milestones/Cloud-Providers/) - Original milestone specs

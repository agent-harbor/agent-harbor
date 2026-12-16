<!-- cSpell:ignore myorg myrepo vimrc CENV -->

# Jules Cloud Adapter

**Status**: Initial Implementation
**Version**: 1.0.0
**Last Updated**: 2026-01-26

## Overview

The Jules Cloud Adapter provides integration with Google's Jules coding agent for cloud-based asynchronous task execution. Jules runs coding tasks in Google's cloud infrastructure, creates branches, runs tests, and submits pull requests without requiring local execution.

### Key Features

- **Cloud Execution**: Tasks run in Google's cloud VMs, not locally
- **Asynchronous Operation**: Submit tasks and check back later
- **GitHub Integration**: Automatic branch creation and PR submission
- **Parallel Execution**: Run multiple attempts of the same task
- **No Local Resources**: No disk space or CPU usage on your machine

### Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                    Agent Harbor                              │
│  ┌─────────────────────────────────────────────────────┐   │
│  │         Jules Cloud Adapter                         │   │
│  │  - ICloudCodingAgent interface                      │   │
│  │  - CLI wrapper (jules remote commands)              │   │
│  │  - Output parsing                                    │   │
│  │  - Error handling                                    │   │
│  └───────────────────┬─────────────────────────────────┘   │
└────────────────────────┼───────────────────────────────────┘
                         │
                         │ jules CLI
                         ↓
            ┌────────────────────────┐
            │   Jules Cloud Service  │
            │  (Google Infrastructure)│
            │  - Task queuing         │
            │  - VM provisioning      │
            │  - GitHub integration   │
            │  - Test execution       │
            │  - PR creation          │
            └────────────────────────┘
```

## Installation Requirements

### 1. Install Jules CLI

```bash
# Install via npm (recommended)
npm install -g @google/jules

# Or install via yarn
yarn global add @google/jules
```

### 2. Verify Installation

```bash
# Check version
jules --version

# Should output something like: jules/1.x.x
```

### 3. Authenticate

```bash
# Login with Google account
jules auth login

# Follow browser authentication flow

# Verify authentication
jules auth status
# Should show: Authenticated as <your-email>
```

### 4. Connect Repository

```bash
# List connected repositories
jules remote list --repo

# Connect a new repository (via GitHub OAuth)
jules remote connect --repo username/repo-name
```

## Usage

### Basic Usage

```typescript
import { JulesCloudAdapter } from './scripts/cloud-agents/jules-cloud-adapter.js';

// Create adapter instance
const jules = new JulesCloudAdapter();

// Check if CLI is installed
const isInstalled = await jules.isInstalled();
if (!isInstalled) {
  throw new Error('Jules CLI not installed');
}

// Check authentication
const isAuthenticated = await jules.isAuthenticated();
if (!isAuthenticated) {
  throw new Error('Not authenticated. Run: jules auth login');
}

// Submit a task
const result = await jules.submitTask({
  repo: 'zah/dotfiles-vim',
  prompt: 'Add vim-plug plugin manager and configure basic plugins',
});

console.log('Task submitted:', result.sessionId);
console.log('Status:', result.status);

// Check task status
const status = await jules.getTaskStatus(result.sessionId);
console.log('Current status:', status.status);
console.log('Progress:', status.progress);

// List all tasks
const tasks = await jules.listTasks();
for (const task of tasks) {
  console.log(`${task.sessionId}: ${task.repo} - ${task.status}`);
}

// Pull results when completed
if (status.status === 'completed') {
  const results = await jules.pullResults(result.sessionId);
  console.log('PR URL:', results.prUrl);
  console.log('Branch:', results.branch);
  console.log('Changes:', results.changes);
}
```

### Custom Configuration

```typescript
// Create adapter with custom configuration
const jules = new JulesCloudAdapter({
  cliCommand: 'jules', // CLI command name
  defaultTimeout: 60000, // 60 second timeout
  defaultRepo: 'myorg/myrepo', // Default repository
});
```

### Parallel Execution

```typescript
// Submit multiple parallel attempts
const result = await jules.submitTask({
  repo: 'torvalds/linux',
  prompt: 'Write unit tests for the scheduler subsystem',
  parallel: 5, // Run 5 parallel attempts
});

// Jules starts 5 sessions; result.sessionIds lists all of them, and
// status, results and pull work per session id. Pick the best one.
```

### Error Handling

```typescript
import { CloudCodingAgentError, ErrorCode } from './scripts/cloud-coding-interfaces.js';

try {
  const result = await jules.submitTask({
    repo: 'myorg/myrepo',
    prompt: 'Implement feature X',
  });
} catch (error) {
  if (error instanceof CloudCodingAgentError) {
    switch (error.code) {
      case ErrorCode.CLI_NOT_INSTALLED:
        console.error('Jules CLI not installed. Run: npm install -g @google/jules');
        break;
      case ErrorCode.NOT_AUTHENTICATED:
        console.error('Not authenticated. Run: jules auth login');
        break;
      case ErrorCode.NETWORK_ERROR:
        console.error('Network error. Check your connection.');
        break;
      case ErrorCode.SUBMIT_FAILED:
        console.error('Task submission failed:', error.message);
        break;
      default:
        console.error('Unknown error:', error.message);
    }
  }
}
```

## API Reference

### ICloudCodingAgent Interface

The adapter implements the `ICloudCodingAgent` interface defined in `scripts/cloud-coding-interfaces.ts`.

#### `name: string`

Service name (always "Jules").

#### `isInstalled(): Promise<boolean>`

Check if Jules CLI is installed.

**Returns**: `true` if installed, `false` otherwise

**Example**:

```typescript
const installed = await jules.isInstalled();
```

#### `isAuthenticated(): Promise<boolean>`

Check if user is authenticated with Jules.

**Returns**: `true` if authenticated, `false` otherwise

**Example**:

```typescript
const authenticated = await jules.isAuthenticated();
```

#### `submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult>`

Submit a new coding task to Jules cloud.

**Parameters**:

- `options.repo` (string, required): Repository identifier (e.g., "username/repo")
- `options.prompt` (string, required): Task description/prompt
- `options.branch` (string, optional): Branch name (auto-generated if not specified)
- `options.parallel` (number, optional): Number of parallel sessions, at most 5 (default: 1)

**Returns**: `TaskSubmitResult` with the session ids and initial status. With `parallel: N`,
Jules starts N sessions for the same task: `sessionIds` lists every one (one entry when N is
1), and `sessionId` is the first. Each is an ordinary cloud session; the user picks the best
one. The rule is in
[Cloud-Environments.md § CENV-AREQ6](../specs/Cloud-Environments.md#cenv-areq6-non-goal-jules-and-devin-statusapproved).

**Throws**: `CloudCodingAgentError` if submission fails

**Example**:

```typescript
const result = await jules.submitTask({
  repo: 'zah/dotfiles-vim',
  prompt: 'Add vim-plug plugin manager',
  parallel: 3,
});
```

#### `getTaskStatus(sessionId: string): Promise<TaskStatusInfo>`

Get current status of a task.

**Parameters**:

- `sessionId` (string, required): Unique session/task ID

**Returns**: `TaskStatusInfo` with current status and progress

**Throws**: `CloudCodingAgentError` if session not found

**Example**:

```typescript
const status = await jules.getTaskStatus('ses_abc123');
console.log(status.status); // 'queued' | 'running' | 'completed' | 'failed'
```

#### `listTasks(): Promise<TaskListEntry[]>`

List all active and recent tasks.

**Returns**: Array of `TaskListEntry` objects

**Throws**: `CloudCodingAgentError` if listing fails

**Example**:

```typescript
const tasks = await jules.listTasks();
for (const task of tasks) {
  console.log(`${task.sessionId}: ${task.status}`);
}
```

#### `pullResults(sessionId: string): Promise<TaskResults>`

Pull results from a completed task.

**Parameters**:

- `sessionId` (string, required): Unique session/task ID

**Returns**: `TaskResults` with PR URL, changes, commits, etc.

**Throws**: `CloudCodingAgentError` if session not found or pull fails

**Example**:

```typescript
const results = await jules.pullResults('ses_abc123');
console.log('PR:', results.prUrl);
console.log('Changes:', results.changes);
```

### Task Status Values

The `TaskStatus` enum defines possible task states:

- `queued`: Task is queued, waiting to start
- `running`: Task is currently executing in cloud VM
- `completed`: Task completed successfully (PR created)
- `failed`: Task failed (error occurred)
- `cancelled`: Task was cancelled

### Error Codes

The `ErrorCode` enum defines error types:

- `CLI_NOT_INSTALLED`: Jules CLI not installed
- `NOT_AUTHENTICATED`: User not authenticated
- `NETWORK_ERROR`: Network connectivity issue
- `INVALID_SESSION`: Invalid or unknown session ID
- `SUBMIT_FAILED`: Task submission failed
- `STATUS_FAILED`: Status query failed
- `LIST_FAILED`: Task listing failed
- `PULL_FAILED`: Results pull failed
- `PARSE_ERROR`: Output parsing error
- `UNKNOWN`: Unknown error

## CLI Command Reference

The adapter wraps these Jules CLI commands:

### `jules remote new`

Submit new task to cloud.

```bash
jules remote new --repo <repo> --session "<prompt>" [--parallel N]
```

**Options**:

- `--repo`: Repository name (e.g., "username/repo")
- `--session`: Task prompt/description
- `--parallel`: Number of parallel sessions, at most 5 (optional)

**Output**:

```
Session created: ses_abc123
Repository: zah/dotfiles-vim
Status: Queued
Branch: jules-ses_abc123
```

### `jules remote status`

Get task status.

```bash
jules remote status --session <session_id>
```

**Output**:

```
Session: ses_abc123
Repository: zah/dotfiles-vim
Status: Running
Branch: jules-ses_abc123
Progress: Running tests in VM...
```

### `jules remote list`

List all tasks.

```bash
jules remote list
```

**Output**:

```
Session          Repository           Status      Branch
ses_abc123       zah/dotfiles-vim     Running     jules-ses_abc123
ses_def456       torvalds/linux       Completed   jules-ses_def456
```

### `jules remote pull`

Pull completed task results.

```bash
jules remote pull --session <session_id>
```

**Output**:

```
Session: ses_abc123
Repository: zah/dotfiles-vim
Branch: jules-ses_abc123
Pull Request: https://github.com/zah/dotfiles-vim/pull/42
Changes: Added vim-plug plugin manager
Files modified: .vimrc, plugins.vim
```

## Output Parsing

Jules CLI outputs text (not JSON). The adapter implements robust parsing:

### Session ID Extraction

Looks for patterns:

- `Session created: ses_abc123`
- `Session: ses_abc123`
- `Session ID: ses_abc123`
- Standalone pattern: `ses_XXXXX`

### Status Detection

Searches for keywords:

- "Queued", "Pending" → `queued`
- "Running", "In progress" → `running`
- "Completed", "Done" → `completed`
- "Failed", "Error" → `failed`
- "Cancelled", "Canceled" → `cancelled`

### URL Extraction

Finds GitHub/GitLab URLs:

- `https://github.com/user/repo/pull/123`
- `https://gitlab.com/user/repo/-/merge_requests/123`

## Pricing & Limits

### Free Plan (Beta)

- 15 tasks per day
- 3 concurrent tasks
- Powered by Gemini 2.5 Pro

### Google AI Pro Plan ($19.99/month)

- 100 tasks per day
- 15 concurrent tasks
- Higher access to latest models

### Ultra Plan

- 300 tasks per day
- 60 concurrent tasks
- Priority access to Gemini 3 Pro

## Known Limitations

### 1. Text-Only Output

Jules CLI does not support JSON output. The adapter must parse text output, which may be fragile to format changes.

**Mitigation**: Multiple parsing strategies with fallbacks.

### 2. No Real-Time Progress

Status polling is required to check progress. No push notifications or webhooks.

**Mitigation**: Implement polling with exponential backoff.

### 3. Limited Error Details

Error messages may be vague or incomplete.

**Mitigation**: Capture full stdout/stderr for debugging.

### 4. Repository Connection

Repositories must be connected via `jules remote connect` before use.

**Mitigation**: Check connected repos with `jules remote list --repo`.

### 5. CLI Dependency

Requires Jules CLI to be installed and authenticated.

**Mitigation**: Check installation and authentication before operations.

## Testing

### Run Interface Tests

```bash
# Run interface compliance tests
node scripts/test-jules-cloud-adapter.js

# Or with TypeScript
tsx scripts/test-jules-cloud-adapter.ts
```

### Test Coverage

The test suite covers:

1. ✅ Interface compliance (all methods exist)
2. ✅ CLI detection (installation and authentication)
3. ✅ Error handling (missing params, invalid sessions)
4. ✅ Output parsing (session IDs, status, URLs, etc.)
5. ✅ Configuration (default and custom settings)

### What Tests Don't Cover

The tests do NOT make actual cloud API calls:

- ❌ Real task submission
- ❌ Live session management
- ❌ Network calls to Jules service
- ❌ Authentication flow

**Rationale**: Tests should run without authentication and not consume cloud resources.

## Troubleshooting

### CLI Not Found

**Error**: `CLI_NOT_INSTALLED`

**Solution**:

```bash
npm install -g @google/jules
```

### Not Authenticated

**Error**: `NOT_AUTHENTICATED`

**Solution**:

```bash
jules auth login
# Follow browser authentication flow
```

### Repository Not Connected

**Error**: `Repository not found` or `Access denied`

**Solution**:

```bash
# List connected repositories
jules remote list --repo

# Connect repository
jules remote connect --repo username/repo-name
```

### Task Timeout

**Error**: `SUBMISSION_UNKNOWN` for `jules remote new` (the session may exist; see
[Cloud-Coding-CLI.md § When the outcome is unknown](Cloud-Coding-CLI.md#when-the-outcome-is-unknown)),
`Jules CLI command timed out` for other commands

**Solution**: for a submit, look for the session before submitting again. To give slow
commands more time:

```typescript
// Increase timeout
const jules = new JulesCloudAdapter({
  defaultTimeout: 120000, // 2 minutes
});
```

### Parsing Errors

**Error**: `PARSE_ERROR: Failed to parse session ID`. After `jules remote new` exited
successfully the session was probably created, so a submit reports this as
`SUBMISSION_UNKNOWN`.

**Solution**:

1. Check Jules CLI version: `jules --version`
2. Update to latest version: `npm update -g @google/jules`
3. Report issue with output sample

## Development

### Adding New Parsing Patterns

If Jules CLI output format changes, update parsing methods in `jules-cloud-adapter.ts`:

```typescript
private parseSessionId(output: string): string | null {
  // Add new pattern
  const newPattern = /Your pattern here/;
  const match = output.match(newPattern);
  if (match && match[1]) {
    return match[1];
  }

  // Existing patterns...
}
```

### Debugging

Enable verbose logging:

```typescript
// Before executeCli call
console.log('Executing:', args);

// After executeCli call
console.log('stdout:', result.stdout);
console.log('stderr:', result.stderr);
```

## Future Enhancements

### Planned Features

1. **Webhook Support**: Real-time status updates (when Jules adds support)
2. **Progress Streaming**: Stream progress instead of polling
3. **Task Cancellation**: Cancel running tasks
4. **Result Caching**: Cache task results locally
5. **Batch Operations**: Submit multiple tasks at once

### Integration Opportunities

1. **GitHub Actions**: Trigger Jules tasks from CI/CD
2. **VS Code Extension**: Submit tasks from editor
3. **Agent Harbor UI**: Web interface for task management
4. **Notification System**: Email/Slack alerts on completion

## References

- **Jules Documentation**: <https://jules.google/docs/cli/reference/>
- **Jules Announcement**: <https://developers.googleblog.com/en/meet-jules-tools-a-command-line-companion-for-googles-async-coding-agent/>
- **Spec Document**: none. Jules is not supported ([Cloud-Environments.md](../specs/Cloud-Environments.md), CENV-AREQ6); CENV-M10 removes this adapter.
- **Interface Definition**: `scripts/cloud-coding-interfaces.ts`
- **Adapter Implementation**: `scripts/cloud-agents/jules-cloud-adapter.ts`

## License

Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

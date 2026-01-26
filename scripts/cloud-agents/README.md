<!-- cSpell:ignore myorg myrepo -->

# Cloud Coding Agents

This directory contains adapters for cloud-based coding agents that run asynchronously in cloud infrastructure.

## Overview

Cloud coding agents are services that execute coding tasks in remote VMs, create branches, run tests, and submit pull requests. Unlike local CLI tools, these agents run asynchronously, allowing you to delegate work and check back later.

## Available Adapters

### Jules Cloud Adapter

**Status**: Implemented
**File**: `jules-cloud-adapter.ts`
**Service**: Google Jules (<https://jules.google.com>)

Jules is Google's autonomous AI coding agent that runs tasks in Google's cloud VMs. It integrates with GitHub to clone repos, create branches, and submit PRs.

**Key Features**:

- Cloud execution (no local resources used)
- Asynchronous operation (submit and check back later)
- GitHub integration (automatic PR creation)
- Parallel execution (run multiple attempts)
- Powered by Gemini models

**Documentation**: See `docs/JULES_CLOUD_ADAPTER.md`

**Example Usage**:

```typescript
import { JulesCloudAdapter } from './jules-cloud-adapter.js';

const jules = new JulesCloudAdapter();

// Submit task
const result = await jules.submitTask({
  repo: 'username/repo',
  prompt: 'Add unit tests for authentication module',
});

// Check status
const status = await jules.getTaskStatus(result.sessionId);

// Pull results when completed
if (status.status === 'completed') {
  const results = await jules.pullResults(result.sessionId);
  console.log('PR:', results.prUrl);
}
```

### Cursor Cloud Adapter

**Status**: Implemented
**File**: `cursor-cloud-adapter.ts`
**Service**: Cursor Cloud (<https://cursor.com/agents>)

Cursor's cloud-based coding agent with browser automation for task management. Unlike Jules which provides a CLI, Cursor cloud tasks are managed through the web UI, requiring Playwright for programmatic access.

**Key Features**:

- Cloud execution (no local resources used)
- Browser automation via Playwright
- Asynchronous operation (submit and check back later)
- GitHub integration (automatic PR creation)
- Persistent authentication (browser profile saves login)
- Flexible selectors with fallback strategies

**Authentication**: Requires manual login to cursor.com/agents (one-time setup per machine)

**Documentation**: See `docs/CURSOR_CLOUD_ADAPTER.md`

**Example Usage**:

```typescript
import { CursorCloudAdapter } from './cursor-cloud-adapter.js';

const cursor = new CursorCloudAdapter({
  headless: true, // Run in background
});

// Submit task
const result = await cursor.submitTask({
  repo: 'username/repo',
  prompt: 'Add fuzzy finder integration',
});

// Check status
const status = await cursor.getTaskStatus(result.sessionId);

// Pull results when completed
if (status.status === 'completed') {
  const results = await cursor.pullResults(result.sessionId);
  console.log('PR:', results.prUrl);
}

// Cleanup
await cursor.cleanup();
```

### Future Adapters

#### Other Cloud Agents (Potential)

- **OpenAI Code Interpreter**: Python execution in sandbox
- **Replit Agent**: Cloud-based coding agent
- **GitHub Copilot Workspace**: GitHub's cloud coding environment

## Architecture

All cloud coding agents implement the `ICloudCodingAgent` interface defined in `scripts/cloud-coding-interfaces.ts`.

### Interface Methods

```typescript
interface ICloudCodingAgent {
  // Service identification
  readonly name: string;

  // CLI availability checks
  isInstalled(): Promise<boolean>;
  isAuthenticated(): Promise<boolean>;

  // Task management
  submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult>;
  getTaskStatus(sessionId: string): Promise<TaskStatusInfo>;
  listTasks(): Promise<TaskListEntry[]>;
  pullResults(sessionId: string): Promise<TaskResults>;

  // Optional operations
  cancelTask?(sessionId: string): Promise<boolean>;
}
```

### Task Lifecycle

```
┌─────────────┐
│   SUBMIT    │ → jules.submitTask({ repo, prompt })
└──────┬──────┘
       │
       ↓
┌─────────────┐
│   QUEUED    │ → Task waiting in queue
└──────┬──────┘
       │
       ↓
┌─────────────┐
│   RUNNING   │ → VM executing task
└──────┬──────┘
       │
       ↓
┌─────────────┐
│  COMPLETED  │ → PR created
└──────┬──────┘
       │
       ↓
┌─────────────┐
│  PULL       │ → jules.pullResults(sessionId)
└─────────────┘
```

## Usage Patterns

### 1. Submit and Monitor

```typescript
// Submit task
const result = await adapter.submitTask({
  repo: 'myorg/myrepo',
  prompt: 'Implement feature X',
});

// Poll for completion
while (true) {
  const status = await adapter.getTaskStatus(result.sessionId);
  console.log('Status:', status.status);

  if (status.status === 'completed' || status.status === 'failed') {
    break;
  }

  await new Promise(resolve => setTimeout(resolve, 30000)); // Wait 30s
}

// Pull results
if (status.status === 'completed') {
  const results = await adapter.pullResults(result.sessionId);
  console.log('PR:', results.prUrl);
}
```

### 2. Batch Submission

```typescript
// Submit multiple tasks
const tasks = [
  { repo: 'myorg/repo1', prompt: 'Add tests' },
  { repo: 'myorg/repo2', prompt: 'Fix bug #123' },
  { repo: 'myorg/repo3', prompt: 'Update docs' },
];

const sessions = await Promise.all(tasks.map(task => adapter.submitTask(task)));

// Monitor all tasks
const statuses = await Promise.all(sessions.map(s => adapter.getTaskStatus(s.sessionId)));
```

### 3. Error Handling

```typescript
import { CloudCodingAgentError, ErrorCode } from '../cloud-coding-interfaces.js';

try {
  const result = await adapter.submitTask({ repo, prompt });
} catch (error) {
  if (error instanceof CloudCodingAgentError) {
    switch (error.code) {
      case ErrorCode.CLI_NOT_INSTALLED:
        console.error('CLI not installed');
        break;
      case ErrorCode.NOT_AUTHENTICATED:
        console.error('Not authenticated');
        break;
      case ErrorCode.SUBMIT_FAILED:
        console.error('Submission failed:', error.message);
        break;
    }
  }
}
```

## Testing

### Interface Compliance Tests

Each adapter has a test file that verifies interface compliance without making actual API calls.

**Run Jules tests**:

```bash
node scripts/test-jules-cloud-adapter.js
# or
tsx scripts/test-jules-cloud-adapter.ts
```

**Run Cursor tests**:

```bash
node scripts/test-cursor-cloud-adapter.js
# or
tsx scripts/test-cursor-cloud-adapter.ts
```

**Test coverage**:

- ✅ Interface compliance (all methods exist)
- ✅ CLI detection (installation and authentication)
- ✅ Error handling (validation and error cases)
- ✅ Output parsing (session IDs, status, URLs)
- ✅ Configuration (default and custom settings)

### Integration Tests

Integration tests require actual authentication and make real API calls. These are not included in the standard test suite to avoid consuming cloud resources.

To test manually:

1. Install and authenticate with the CLI
2. Connect a test repository
3. Use the example script: `node scripts/cloud-agents/example-jules-usage.js`

## Development

### Adding a New Adapter

1. **Create adapter file**: `scripts/cloud-agents/my-agent-adapter.ts`

2. **Implement interface**:

```typescript
import type { ICloudCodingAgent } from '../cloud-coding-interfaces.js';

export class MyAgentAdapter implements ICloudCodingAgent {
  readonly name = 'MyAgent';

  async isInstalled(): Promise<boolean> {
    // Check if CLI is installed
  }

  async isAuthenticated(): Promise<boolean> {
    // Check if authenticated
  }

  async submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult> {
    // Submit task to cloud
  }

  // Implement remaining methods...
}
```

3. **Create test file**: `scripts/test-my-agent-adapter.ts`

4. **Write documentation**: `docs/MY_AGENT_ADAPTER.md`

5. **Add example**: `scripts/cloud-agents/example-my-agent-usage.ts`

### Design Principles

1. **CLI Wrapping**: Wrap existing CLI tools rather than implementing APIs directly
2. **Text Parsing**: Parse text output robustly with multiple fallback strategies
3. **Error Handling**: Return descriptive errors with error codes
4. **No State**: Adapters are stateless; state is in the cloud service
5. **Testability**: Design for testing without authentication

## References

- **Interface Definition**: `scripts/cloud-coding-interfaces.ts`
- **Jules Documentation**: `docs/JULES_CLOUD_ADAPTER.md`
- **Jules Spec**: `specs/Public/3rd-Party-Agents/Jules-Cloud.md`

## License

Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

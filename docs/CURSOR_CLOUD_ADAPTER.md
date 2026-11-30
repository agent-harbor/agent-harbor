# Cursor Cloud Adapter

**Browser automation adapter for Cursor's cloud coding agent**

## Overview

The Cursor Cloud Adapter provides programmatic access to Cursor's cloud coding agent through browser automation. Unlike other cloud coding services that provide CLI APIs, Cursor cloud tasks are managed through the web interface at `cursor.com/agents`, requiring browser automation via Playwright for programmatic interaction.

### Why Browser Automation?

Cursor provides a CLI tool (`cursor-agent`) with cloud handoff capability using the `&` prefix, but:

- The `&` prefix only submits tasks to the cloud, it doesn't provide task management
- No CLI commands exist for listing, monitoring, or retrieving cloud task results
- All cloud task management happens through the web UI at cursor.com/agents
- No public API is exposed for programmatic access

Therefore, this adapter uses Playwright to automate browser interactions with the web UI.

## Features

- **Task Submission**: Submit coding tasks to Cursor cloud infrastructure
- **Status Monitoring**: Check task progress (queued/running/completed/failed)
- **Task Listing**: View all active and recent cloud tasks
- **Result Retrieval**: Extract PR URLs, branch names, and changes from completed tasks
- **Persistent Authentication**: Browser profile preserves login state across sessions
- **Flexible Selectors**: Multiple selector strategies with fallbacks for UI robustness
- **Headless & Headed Modes**: Run in background or show browser for debugging

## Installation

### Prerequisites

The Cursor Cloud Adapter requires:

1. **Node.js 18+** with TypeScript support
2. **Playwright** for browser automation
3. **Chromium browser** (installed via Playwright)

### Setup

```bash
# Install dependencies (from project root)
cd cloud-automation
yarn install

# Install Playwright browsers
npx playwright install chromium

# Or use Nix development environment (includes Playwright)
nix develop
```

### Verify Installation

```bash
# Run interface compliance tests (no browser needed)
node --loader tsx scripts/test-cursor-cloud-adapter.ts
```

## Authentication

### Initial Setup

The Cursor Cloud Adapter requires manual authentication:

1. **Create adapter instance with headed mode**:

   ```typescript
   const adapter = new CursorCloudAdapter({
     headless: false, // Show browser window
   });
   ```

2. **Check authentication** (opens browser):

   ```typescript
   const isAuth = await adapter.isAuthenticated();
   // Browser window appears if not headless
   ```

3. **Log in manually**:
   - Browser navigates to cursor.com/agents
   - Log in with your Cursor account
   - Complete authentication flow

4. **Browser profile saves credentials**:
   - Authentication is stored in `~/.local/share/agent-browser-profiles/cursor/`
   - Future calls reuse this authentication
   - No need to log in again

### Authentication Verification

```typescript
import { CursorCloudAdapter } from './cloud-agents/cursor-cloud-adapter.js';

const adapter = new CursorCloudAdapter();

// Check if already authenticated
const isAuth = await adapter.isAuthenticated();
if (!isAuth) {
  console.log('Not authenticated. Please run with headless=false to log in.');
} else {
  console.log('Already authenticated!');
}
```

## Usage

### Basic Task Submission

```typescript
import { CursorCloudAdapter } from './cloud-agents/cursor-cloud-adapter.js';

const adapter = new CursorCloudAdapter();

// Submit a task
const result = await adapter.submitTask({
  repo: 'zah/dotfiles-vim',
  prompt: 'Add fuzzy finder integration with fzf',
});

console.log('Session ID:', result.sessionId);
console.log('Status:', result.status);
console.log('Repo:', result.repo);
```

### Check Task Status

```typescript
// Get status of running task
const status = await adapter.getTaskStatus(result.sessionId);

console.log('Status:', status.status);
console.log('Progress:', status.progress);
if (status.prUrl) {
  console.log('PR URL:', status.prUrl);
}
```

### List All Tasks

```typescript
// Get all active and recent tasks
const tasks = await adapter.listTasks();

for (const task of tasks) {
  console.log(`${task.sessionId}: ${task.repo} - ${task.status}`);
  if (task.prUrl) {
    console.log(`  PR: ${task.prUrl}`);
  }
}
```

### Pull Results

```typescript
// Get detailed results from completed task
const results = await adapter.pullResults(sessionId);

console.log('Repository:', results.repo);
console.log('Branch:', results.branch);
console.log('PR URL:', results.prUrl);
console.log('Changes:', results.changes);
console.log('Files modified:', results.filesModified);
```

### Cleanup

```typescript
// Close browser and free resources
await adapter.cleanup();
```

## Configuration

### Configuration Options

```typescript
interface CursorCloudConfig {
  /** Path to browser profile directory */
  browserProfile?: string; // Default: ~/.local/share/agent-browser-profiles/cursor/

  /** Run browser in headless mode */
  headless?: boolean; // Default: true

  /** Browser navigation timeout (ms) */
  navigationTimeout?: number; // Default: 30000

  /** Base URL for Cursor agents */
  baseUrl?: string; // Default: https://cursor.com/agents

  /** Reuse browser context for performance */
  reuseBrowserContext?: boolean; // Default: true

  /** Default timeout for operations (ms) */
  defaultTimeout?: number; // Default: 60000
}
```

### Example Configurations

**Debugging Configuration** (show browser, slower timeouts):

```typescript
const adapter = new CursorCloudAdapter({
  headless: false,
  navigationTimeout: 60000,
  defaultTimeout: 120000,
  reuseBrowserContext: false, // Start fresh each time
});
```

**Production Configuration** (headless, fast, persistent):

```typescript
const adapter = new CursorCloudAdapter({
  headless: true,
  navigationTimeout: 30000,
  defaultTimeout: 60000,
  reuseBrowserContext: true,
});
```

**Custom Profile Configuration**:

```typescript
const adapter = new CursorCloudAdapter({
  browserProfile: '/custom/path/to/profile',
  headless: true,
});
```

## Selector Discovery

### Why Selectors Need Updates

Browser automation relies on CSS selectors to find UI elements. Since Cursor's web UI is not under our control:

- Selectors may break when Cursor updates their UI
- Data attributes (data-testid) may not exist
- Element IDs and classes may change

### Selector Update Process

When selectors fail (common after UI updates):

1. **Enable headed mode** to see the browser:

   ```typescript
   const adapter = new CursorCloudAdapter({ headless: false });
   ```

2. **Open browser dev tools**:
   - Navigate to cursor.com/agents
   - Right-click on UI elements
   - Select "Inspect"

3. **Find reliable selectors**:
   - Look for `data-testid` attributes (most stable)
   - Use `aria-label` attributes (accessibility, stable)
   - Check for unique class names
   - Use text content as fallback

4. **Update selector arrays** in `cursor-cloud-adapter.ts`:
   - Find the relevant method (submitTask, getTaskStatus, etc.)
   - Locate the selector array (e.g., `repoSelectors`, `inputSelectors`)
   - Add new selectors at the beginning of array (tried first)

### Example Selector Update

**Before** (selector stops working):

```typescript
const inputSelectors = ['[data-testid="task-input"]', 'textarea[placeholder*="task"]'];
```

**After manual inspection**, you find the input has `data-testid="prompt-field"`:

```typescript
const inputSelectors = [
  '[data-testid="prompt-field"]', // New selector (try first)
  '[data-testid="task-input"]', // Old selector (fallback)
  'textarea[placeholder*="task"]', // Generic fallback
];
```

### Selector Locations

| Feature              | Method                  | Selector Array                        |
| -------------------- | ----------------------- | ------------------------------------- |
| Authentication check | `checkAuthentication()` | `userMenuSelectors`, `loginSelectors` |
| Repository selection | `submitTask()`          | `repoSelectors`                       |
| Task input           | `submitTask()`          | `inputSelectors`                      |
| Submit button        | `submitTask()`          | `submitSelectors`                     |
| Session status       | `getTaskStatus()`       | Inline selectors                      |
| Task list            | `listTasks()`           | `listSelectors`, `itemSelectors`      |
| Results              | `pullResults()`         | `changesSelectors`, `fileSelectors`   |

## API Reference

### ICloudCodingAgent Interface

```typescript
interface ICloudCodingAgent {
  readonly name: string;

  isInstalled(): Promise<boolean>;
  isAuthenticated(): Promise<boolean>;
  submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult>;
  getTaskStatus(sessionId: string): Promise<TaskStatusInfo>;
  listTasks(): Promise<TaskListEntry[]>;
  pullResults(sessionId: string): Promise<TaskResults>;
}
```

### TaskSubmitOptions

```typescript
interface TaskSubmitOptions {
  repo: string; // Repository (e.g., "zah/dotfiles-vim")
  prompt: string; // Task description
  branch?: string; // Optional branch name
  parallel?: number; // Not supported by Cursor
}
```

### TaskSubmitResult

```typescript
interface TaskSubmitResult {
  sessionId: string; // Unique session ID
  status: TaskStatus; // Initial status (usually 'queued')
  repo: string; // Repository name
  branch?: string; // Branch name if available
  message?: string; // Success message
  submittedAt?: string; // ISO timestamp
}
```

### TaskStatus

```typescript
type TaskStatus = 'queued' | 'running' | 'completed' | 'failed' | 'cancelled';
```

### TaskStatusInfo

```typescript
interface TaskStatusInfo {
  sessionId: string;
  status: TaskStatus;
  repo: string;
  branch?: string;
  prUrl?: string; // PR URL if completed
  progress?: string; // Progress message
  error?: string; // Error message if failed
  updatedAt?: string; // ISO timestamp
  submittedAt?: string;
  completedAt?: string;
}
```

### TaskListEntry

```typescript
interface TaskListEntry {
  sessionId: string;
  repo: string;
  status: TaskStatus;
  branch?: string;
  prUrl?: string;
  submittedAt?: string;
}
```

### TaskResults

```typescript
interface TaskResults {
  sessionId: string;
  repo: string;
  branch?: string;
  prUrl?: string;
  changes?: string; // Summary of changes
  commits?: string[]; // Commit messages
  filesModified?: string[]; // List of modified files
  testResults?: string; // Test output
  completedAt?: string;
}
```

## Error Handling

### Error Types

All errors are thrown as `CloudCodingAgentError`:

```typescript
class CloudCodingAgentError extends Error {
  code: string; // Error code (e.g., 'NOT_AUTHENTICATED')
  details?: any; // Additional error context
}
```

### Common Error Codes

| Code                 | Description                   | Solution                                                                                 |
| -------------------- | ----------------------------- | ---------------------------------------------------------------------------------------- |
| `NOT_AUTHENTICATED`  | User not logged in            | Run with headless=false and log in manually                                              |
| `NETWORK_ERROR`      | Browser/network failure       | Check internet connection, retry                                                         |
| `SUBMIT_FAILED`      | Task submission failed        | Check selectors, verify repo exists                                                      |
| `SUBMISSION_UNKNOWN` | Sent, no session ID read back | List tasks before resubmitting ([rule](Cloud-Coding-CLI.md#when-the-outcome-is-unknown)) |
| `STATUS_FAILED`      | Status query failed           | Check session ID, verify still exists                                                    |
| `LIST_FAILED`        | Task listing failed           | Check authentication, retry                                                              |
| `PULL_FAILED`        | Results retrieval failed      | Verify task is completed                                                                 |
| `INVALID_SESSION`    | Session ID not found          | Check session ID, may have expired                                                       |

### Error Handling Example

```typescript
import { CloudCodingAgentError, ErrorCode } from './cloud-coding-interfaces.js';

try {
  const result = await adapter.submitTask({
    repo: 'user/repo',
    prompt: 'Add feature X',
  });
} catch (error) {
  if (error instanceof CloudCodingAgentError) {
    switch (error.code) {
      case ErrorCode.NOT_AUTHENTICATED:
        console.error('Please authenticate first');
        console.error('Run with headless=false to log in');
        break;
      case ErrorCode.SUBMIT_FAILED:
        console.error('Task submission failed:', error.message);
        console.error('Details:', error.details);
        break;
      default:
        console.error('Error:', error.message);
    }
  } else {
    console.error('Unexpected error:', error);
  }
}
```

## Troubleshooting

### Browser Won't Launch

**Problem**: `Failed to initialize browser` error

**Solutions**:

1. Install Playwright browsers: `npx playwright install chromium`
2. Check Nix environment: `nix develop` (includes Playwright)
3. Verify Chromium is available: `which chromium`

### Authentication Fails

**Problem**: `Not authenticated` error even after logging in

**Solutions**:

1. Delete browser profile: `rm -rf ~/.local/share/agent-browser-profiles/cursor/`
2. Run with `headless: false` to see login page
3. Manually log in again
4. Check for CAPTCHA or 2FA requirements

### Selectors Not Working

**Problem**: `Failed to find <element>` error

**Solutions**:

1. Run with `headless: false` to see UI
2. Inspect elements with browser dev tools
3. Update selectors in adapter code (see Selector Discovery)
4. Add new selectors to arrays
5. Keep old selectors as fallbacks

### Task Status Unknown

**Problem**: Can't determine task status from page

**Solutions**:

1. Check if task is visible in web UI
2. Try navigating directly to session URL
3. Update status extraction selectors
4. Check for UI redesign (may need major update)

### Browser Hangs/Timeouts

**Problem**: Operations timeout waiting for page load

**Solutions**:

1. Increase `navigationTimeout`: `{ navigationTimeout: 60000 }`
2. Increase `defaultTimeout`: `{ defaultTimeout: 120000 }`
3. Check internet connection
4. Verify cursor.com is accessible

### Memory/Resource Issues

**Problem**: Browser uses too much memory over time

**Solutions**:

1. Set `reuseBrowserContext: false` to start fresh each time
2. Call `adapter.cleanup()` after operations
3. Create new adapter instance periodically
4. Use headless mode to reduce resource usage

## Testing

### Interface Compliance Test

Tests adapter implementation without browser:

```bash
# Run compliance test
node --loader tsx scripts/test-cursor-cloud-adapter.ts

# Expected output:
# ✓ Adapter has name method/property
# ✓ Adapter has isInstalled method/property
# ✓ Adapter has isAuthenticated method/property
# ... (more tests)
# Tests passed: 35
# Tests failed: 0
```

### Manual Testing

Test with actual browser automation:

```typescript
import { CursorCloudAdapter } from './cloud-agents/cursor-cloud-adapter.js';

async function manualTest() {
  const adapter = new CursorCloudAdapter({
    headless: false, // Show browser
  });

  try {
    // 1. Check authentication
    console.log('Checking authentication...');
    const isAuth = await adapter.isAuthenticated();
    console.log('Authenticated:', isAuth);

    if (!isAuth) {
      console.log('Please log in manually in the browser window');
      return;
    }

    // 2. Submit test task
    console.log('\nSubmitting test task...');
    const result = await adapter.submitTask({
      repo: 'your-user/your-repo',
      prompt: 'Add README with project overview',
    });
    console.log('Session ID:', result.sessionId);

    // 3. Check status
    console.log('\nChecking status...');
    const status = await adapter.getTaskStatus(result.sessionId);
    console.log('Status:', status.status);

    // 4. List tasks
    console.log('\nListing tasks...');
    const tasks = await adapter.listTasks();
    console.log('Found', tasks.length, 'tasks');
  } finally {
    await adapter.cleanup();
  }
}

manualTest();
```

## Known Limitations

### UI Dependency

- **Selector Brittleness**: UI changes break selectors
  - Solution: Flexible multi-strategy selectors
  - Requires periodic maintenance after Cursor updates

### Authentication

- **Manual Login Required**: No programmatic auth
  - Solution: Persistent browser profile
  - One-time setup per machine

### Performance

- **Slower Than CLI**: Browser automation overhead
  - Solution: Reuse browser context
  - Typical latency: 2-5 seconds per operation

### Feature Gaps

- **No Cancel Task**: No UI for task cancellation
  - Would need to be added if Cursor adds this feature

- **Limited Status Details**: Less info than CLI would provide
  - Depends on what's visible in web UI

### Reliability

- **Network Dependent**: Requires stable internet
  - Operations timeout if cursor.com unreachable

- **Browser State**: Can get into bad state
  - Solution: Call cleanup() and recreate adapter

## Comparison with Jules Adapter

| Feature            | Cursor Cloud              | Jules Cloud         |
| ------------------ | ------------------------- | ------------------- |
| **Method**         | Browser automation        | CLI commands        |
| **Reliability**    | Moderate (UI dependent)   | High (stable CLI)   |
| **Speed**          | Slower (browser overhead) | Faster (direct CLI) |
| **Maintenance**    | Requires selector updates | Minimal maintenance |
| **Authentication** | Manual + persistent       | CLI auth flow       |
| **Setup**          | Browser + manual login    | CLI installation    |
| **Parallel Tasks** | Not supported             | Supported           |

## Contributing

### Updating Selectors

When Cursor updates their UI:

1. Open issue documenting broken selectors
2. Update selectors in `cursor-cloud-adapter.ts`
3. Test with both headless and headed modes
4. Update this documentation if UI flow changed
5. Submit PR with selector updates

### Adding Features

When Cursor adds new features (e.g., task cancellation):

1. Identify new UI elements and flows
2. Add new method to adapter
3. Add comprehensive comments with selector discovery notes
4. Update interface compliance test
5. Update this documentation

## References

- **Spec**: [specs/3rd-Party-Agents/Cursor-Cloud.md](../specs/3rd-Party-Agents/Cursor-Cloud.md)
- **Interface**: [scripts/cloud-coding-interfaces.ts](../scripts/cloud-coding-interfaces.ts)
- **Cursor Docs**: <https://cursor.com/docs/agent/overview>
- **Playwright Docs**: <https://playwright.dev/docs/intro>
- **Web UI**: <https://cursor.com/agents>

## License

Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

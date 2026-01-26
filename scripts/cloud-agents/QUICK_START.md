# Jules Cloud Adapter - Quick Start

## Installation

```bash
# Install Jules CLI
npm install -g @google/jules

# Authenticate
jules auth login

# Connect repository
jules remote connect --repo username/repo-name
```

## Basic Usage

```typescript
import { JulesCloudAdapter } from './jules-cloud-adapter.js';

const jules = new JulesCloudAdapter();

// Submit task
const result = await jules.submitTask({
  repo: 'username/repo',
  prompt: 'Add unit tests for authentication',
});

console.log('Session ID:', result.sessionId);

// Check status
const status = await jules.getTaskStatus(result.sessionId);
console.log('Status:', status.status); // queued | running | completed | failed

// Pull results (when completed)
if (status.status === 'completed') {
  const results = await jules.pullResults(result.sessionId);
  console.log('PR URL:', results.prUrl);
}
```

## CLI Commands

```bash
# Submit task
jules remote new --repo user/repo --session "task description"

# Check status
jules remote status --session ses_abc123

# List tasks
jules remote list

# Pull results
jules remote pull --session ses_abc123
```

## Error Handling

```typescript
import { CloudCodingAgentError, ErrorCode } from '../cloud-coding-interfaces.js';

try {
  await jules.submitTask({ repo, prompt });
} catch (error) {
  if (error instanceof CloudCodingAgentError) {
    console.error(`Error: ${error.message} (${error.code})`);
  }
}
```

## Task Status Flow

```
SUBMIT → QUEUED → RUNNING → COMPLETED
                     ↓
                   FAILED
```

## Full Documentation

See `docs/JULES_CLOUD_ADAPTER.md` for complete documentation.

## License

Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

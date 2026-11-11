# @agent-harbor/sse-client

Shared SSE (Server-Sent Events) client for Agent Harbor.

## Installation

```bash
yarn add @agent-harbor/sse-client
```

## Usage

### Basic Usage

```typescript
import { createSSEClient } from '@agent-harbor/sse-client';

const client = createSSEClient('http://localhost:8080/api/v1/sessions/abc123/events');

// Register event handlers
client.onEvent(event => {
  console.log('Received event:', event);
});

client.onOpen(() => {
  console.log('Connected to SSE');
});

client.onClose(() => {
  console.log('SSE connection closed');
});

client.onError(error => {
  console.error('SSE error:', error);
});

// Connect
client.connect();

// Later: close the connection
client.close();
```

### With Authentication

```typescript
import { SSEClient } from '@agent-harbor/sse-client';

const client = new SSEClient('http://localhost:8080/api/v1/sessions/abc123/events', {
  headers: {
    Authorization: 'Bearer your-token',
  },
  autoReconnect: true,
  reconnectDelayMs: 3000,
  maxReconnectAttempts: 10,
});
```

### Event Type Handling

```typescript
import { createSSEClient, SessionEvent } from '@agent-harbor/sse-client';

const client = createSSEClient(eventsUrl);

client.onEvent((event: SessionEvent) => {
  switch (event.type) {
    case 'status':
      console.log('Status changed:', event.status);
      break;
    case 'thinking':
      console.log('Agent thinking:', event.thought);
      break;
    case 'tool_execution':
      console.log('Tool executed:', event.tool_name, event.tool_args);
      if (event.tool_output) {
        console.log('Output:', event.tool_output);
      }
      break;
    case 'file_edit':
      console.log('File edited:', event.file_path);
      console.log(`Lines: +${event.lines_added ?? 0} -${event.lines_removed ?? 0}`);
      break;
    case 'log':
      console.log(`[${event.level}] ${event.message}`);
      break;
    case 'progress':
      console.log(`Progress: ${event.progress}% - ${event.stage}`);
      break;
  }
});

client.connect();
```

### Wait for Session Completion

```typescript
import { waitForSessionCompletion } from '@agent-harbor/sse-client';

// With no second argument, wait without a wall-clock deadline.
const finalStatus = await waitForSessionCompletion(
  'http://localhost:8080/api/v1/sessions/abc123/events',
);

// Operators may supply an explicit deadline when one is required:
// await waitForSessionCompletion(eventsUrl, 300000);

console.log('Session finished with status:', finalStatus);
// finalStatus will be one of: 'completed', 'failed', 'cancelled', 'stopped',
// 'interrupted' (a lost execution),
// 'finished' (work ended, resources still held) or 'reclaimed' (resources released)
```

### Collect All Events

```typescript
import { collectSessionEvents } from '@agent-harbor/sse-client';

// Collect all events until the session completes, with no deadline timer.
const events = await collectSessionEvents('http://localhost:8080/api/v1/sessions/abc123/events');

// Operators may supply an explicit deadline when one is required:
// await collectSessionEvents(eventsUrl, 300000);

console.log('Collected', events.length, 'events');

// Analyze events
const toolEvents = events.filter(e => e.type === 'tool_execution');
console.log('Tool executions:', toolEvents.length);
```

### Integration with REST Client

```typescript
import { createApiClient } from '@agent-harbor/rest-client';
import { createSSEClient } from '@agent-harbor/sse-client';

const api = createApiClient('http://localhost:8080/api/v1');

// Create a task
const response = await api.createTask({
  prompt: 'Fix the bug',
  repo: { mode: 'git', url: 'https://github.com/example/repo' },
  runtime: { type: 'devcontainer' },
  agent: { type: 'claude-code', version: 'latest' },
  output: { format: 'stream-json', flavor: 'ah' },
});

// Subscribe to events
const eventsUrl = api.getSessionEventsUrl(response.session_ids[0]);
const sse = createSSEClient(eventsUrl);

sse.onEvent(event => {
  console.log(event);
});

sse.connect();
```

## API Reference

### SSEClient

The main client class for SSE connections.

#### Constructor Options

| Option                 | Type                     | Default | Description                       |
| ---------------------- | ------------------------ | ------- | --------------------------------- |
| `headers`              | `Record<string, string>` | `{}`    | Custom headers for the connection |
| `autoReconnect`        | `boolean`                | `true`  | Auto-reconnect on connection loss |
| `reconnectDelayMs`     | `number`                 | `3000`  | Base delay for reconnection       |
| `maxReconnectAttempts` | `number`                 | `10`    | Max reconnection attempts         |

#### Methods

| Method                | Description                                           |
| --------------------- | ----------------------------------------------------- |
| `connect()`           | Connect to the SSE endpoint                           |
| `close()`             | Close the connection                                  |
| `onEvent(handler)`    | Register event handler (returns unsubscribe function) |
| `onOpen(handler)`     | Register connection open handler                      |
| `onClose(handler)`    | Register connection close handler                     |
| `onError(handler)`    | Register error handler                                |
| `removeAllHandlers()` | Remove all registered handlers                        |

#### Properties

| Property       | Type      | Description                  |
| -------------- | --------- | ---------------------------- |
| `isConnected`  | `boolean` | Whether currently connected  |
| `isConnecting` | `boolean` | Whether currently connecting |
| `isClosed`     | `boolean` | Whether connection is closed |

### Event Types

| Type             | Description              |
| ---------------- | ------------------------ |
| `status`         | Session status change    |
| `thinking`       | Agent reasoning/thinking |
| `tool_execution` | Tool being executed      |
| `file_edit`      | File modification        |
| `log`            | Log message              |
| `progress`       | Progress update          |

### Utility Functions

| Function                                           | Description                                                   |
| -------------------------------------------------- | ------------------------------------------------------------- |
| `createSSEClient(url, options?)`                   | Create a new SSE client                                       |
| `waitForSessionCompletion(url, timeout?, signal?)` | Wait for session to finish; no deadline when omitted          |
| `collectSessionEvents(url, timeout?, signal?)`     | Collect all events until completion; no deadline when omitted |
| `isTerminalStatus(status)`                         | Check if status is terminal                                   |

## License

AGPL-3.0-only

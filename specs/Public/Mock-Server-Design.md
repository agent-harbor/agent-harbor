# Programmable Mock Server Design

## Overview

A programmable REST API mock server for WebUI E2E testing that follows best practices from WireMock, MSW, and test doubles patterns. Each test can independently configure mock responses with tenant/project isolation for parallel execution.

## Design Principles

1. **Test Isolation**: Each test uses unique `tenant_id` and `project_id` to isolate state
2. **AAA Pattern**: Tests follow Arrange (setup mocks), Act (execute), Assert (verify)
3. **Request Matching**: Flexible matching by URL, method, headers, body
4. **Response Types**: Static, dynamic, one-shot, persistent, stateful
5. **Parallel Safety**: Multiple tests run concurrently without interference

## Architecture

### Mock Control API

New endpoints under `/__mock__/*` for test setup:

```
POST   /__mock__/expect        Set up request/response mapping
POST   /__mock__/state         Initialize stateful resources
DELETE /__mock__/reset         Clear all mocks for a tenant
GET    /__mock__/requests      Retrieve captured requests (verification)
```

### Request Matcher

```rust
pub struct RequestMatcher {
    /// HTTP method (GET, POST, etc.)
    pub method: Option<HttpMethod>,

    /// URL pattern matching
    pub url_pattern: UrlPattern,

    /// Header matchers (e.g., tenant_id, x-test-id)
    pub headers: HashMap<String, HeaderMatcher>,

    /// Body matcher (exact, partial, regex)
    pub body: Option<BodyMatcher>,

    /// Priority (higher priority matched first)
    pub priority: i32,
}

pub enum UrlPattern {
    Exact(String),           // /api/v1/sessions
    Prefix(String),          // /api/v1/sessions/*
    Regex(Regex),            // /api/v1/sessions/[a-f0-9-]+
    Template(String),        // /api/v1/sessions/{id}
}

pub enum HeaderMatcher {
    Exact(String),
    Regex(Regex),
    Present,                 // Header exists (any value)
}

pub enum BodyMatcher {
    Exact(String),
    JsonPartial(serde_json::Value),  // Partial object match
    Regex(Regex),
}
```

### Response Configuration

```rust
pub struct MockResponse {
    /// Response type
    pub response_type: ResponseType,

    /// HTTP status code
    pub status: u16,

    /// Response headers
    pub headers: HashMap<String, String>,

    /// Response body (JSON or text)
    pub body: ResponseBody,

    /// Simulated delay (ms)
    pub delay_ms: Option<u64>,

    /// Lifecycle
    pub lifecycle: ResponseLifecycle,
}

pub enum ResponseType {
    /// Static response (returns same data always)
    Static,

    /// One-shot response (removed after first use)
    OneShot,

    /// Stateful response (references live state)
    Stateful(StateRef),

    /// Dynamic response (computed from request)
    Dynamic(Box<dyn Fn(&Request) -> ResponseBody>),
}

pub enum ResponseLifecycle {
    /// Removed after first match
    Ephemeral,

    /// Remains until explicitly deleted or tenant reset
    Persistent,

    /// Removed after N uses
    Limited(usize),
}

pub enum StateRef {
    Sessions,        // Returns current sessions for tenant
    Drafts,          // Returns current drafts for tenant
    Agents,          // Returns agent catalog
}
```

### Tenant Isolation

```rust
pub struct MockStore {
    /// Per-tenant mock configurations
    tenants: RwLock<HashMap<TenantKey, TenantMockState>>,
}

pub struct TenantKey {
    pub tenant_id: String,
    pub project_id: Option<String>,
}

pub struct TenantMockState {
    /// Request/response mappings
    pub expectations: Vec<Expectation>,

    /// Stateful resources (sessions, drafts)
    pub sessions: Vec<Session>,
    pub drafts: Vec<DraftTask>,

    /// Captured requests (for verification)
    pub captured_requests: Vec<CapturedRequest>,

    /// Creation timestamp
    pub created_at: Instant,
}

pub struct Expectation {
    pub id: String,
    pub matcher: RequestMatcher,
    pub response: MockResponse,
    pub times_matched: usize,
}
```

## API Endpoints

### POST `/__mock__/expect`

Set up a request/response expectation.

**Request Body:**

```json
{
  "tenant_id": "test-tenant-123",
  "project_id": "test-project-456",
  "matcher": {
    "method": "GET",
    "url_pattern": {
      "type": "exact",
      "value": "/api/v1/sessions"
    },
    "headers": {
      "x-test-id": { "type": "exact", "value": "test-123" }
    }
  },
  "response": {
    "status": 200,
    "headers": {
      "content-type": "application/json"
    },
    "body": {
      "items": [
        {
          "id": "session-1",
          "prompt": "Test task",
          "status": "running"
        }
      ]
    },
    "lifecycle": "persistent"
  }
}
```

**Response:**

```json
{
  "expectation_id": "exp-uuid",
  "status": "created"
}
```

### POST `/__mock__/state`

Initialize stateful resources (sessions, drafts).

**Request Body:**

```json
{
  "tenant_id": "test-tenant-123",
  "project_id": "test-project-456",
  "sessions": [
    {
      "id": "session-1",
      "status": "running",
      "prompt": "Implement auth",
      "vcs": {
        "repo_url": "https://github.com/test/repo",
        "branch": "main"
      },
      "agent": {
        "type": "opencode-local",
        "version": "latest",
        "count": 1
      },
      "recent_events": [
        {
          "type": "thinking",
          "thought": "Analyzing code",
          "ts": 1706400000000
        }
      ]
    }
  ],
  "drafts": [
    {
      "id": "draft-1",
      "prompt": "Fix bug",
      "agents": ["opencode-local"]
    }
  ]
}
```

**Response:**

```json
{
  "sessions_created": 1,
  "drafts_created": 1
}
```

### DELETE `/__mock__/reset`

Clear all mocks and state for a tenant.

**Query Parameters:**

- `tenant_id`: Required
- `project_id`: Optional

**Response:**

```json
{
  "expectations_removed": 5,
  "sessions_removed": 2,
  "drafts_removed": 1
}
```

### GET `/__mock__/requests`

Retrieve captured requests for verification.

**Query Parameters:**

- `tenant_id`: Required
- `url_pattern`: Optional filter
- `method`: Optional filter

**Response:**

```json
{
  "requests": [
    {
      "method": "POST",
      "url": "/api/v1/sessions",
      "headers": {
        "content-type": "application/json"
      },
      "body": "...",
      "timestamp": "2025-01-27T12:00:00Z"
    }
  ]
}
```

## TypeScript Test Helper API

```typescript
// test-helpers/mock-server.ts

export class MockServerClient {
  constructor(baseUrl: string = 'http://localhost:3001');

  /**
   * Create isolated test context with unique tenant/project IDs
   */
  createTestContext(testName: string): TestContext;

  /**
   * Reset all mocks and state for a test context
   */
  async reset(context: TestContext): Promise<void>;
}

export class TestContext {
  readonly tenantId: string;
  readonly projectId: string;

  /**
   * Set up mock response for a request
   */
  async expectRequest(config: RequestExpectation): Promise<string>;

  /**
   * Initialize sessions for this test
   */
  async setSessionsState(sessions: Partial<Session>[]): Promise<void>;

  /**
   * Initialize drafts for this test
   */
  async setDraftsState(drafts: Partial<DraftTask>[]): Promise<void>;

  /**
   * Verify request was made
   */
  async verifyRequest(matcher: RequestMatcher): Promise<CapturedRequest[]>;

  /**
   * Clean up after test
   */
  async cleanup(): Promise<void>;
}

interface RequestExpectation {
  method?: 'GET' | 'POST' | 'PUT' | 'DELETE' | 'PATCH';
  urlPattern: string | { type: 'regex' | 'prefix' | 'exact'; value: string };
  headers?: Record<string, string>;
  response: {
    status: number;
    body: any;
    headers?: Record<string, string>;
    delay?: number;
  };
  lifecycle?: 'ephemeral' | 'persistent' | 'limited';
  times?: number; // For limited lifecycle
}
```

## Usage Examples

### Example 1: Simple Session List Test

```typescript
import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test('displays running sessions in task feed', async ({ page }) => {
  // Arrange
  const mockServer = new MockServerClient();
  const context = mockServer.createTestContext('running-sessions');

  await context.setSessionsState([
    {
      id: 'session-1',
      status: 'running',
      prompt: 'Implement user authentication',
      vcs: {
        repo_url: 'https://github.com/test/repo',
        branch: 'feature/auth',
      },
      agent: {
        type: 'opencode-local',
        version: 'latest',
        count: 1,
      },
      recent_events: [
        { type: 'thinking', thought: 'Analyzing code', ts: Date.now() },
        { type: 'tool_execution', tool_name: 'edit', last_line: 'Editing file...', ts: Date.now() },
      ],
    },
  ]);

  // Act
  await page.goto(`/?tenant_id=${context.tenantId}&project_id=${context.projectId}`);

  // Assert
  const sessionCard = page.locator('[data-testid="task-card"]').first();
  await expect(sessionCard).toBeVisible();
  await expect(sessionCard).toContainText('Implement user authentication');
  await expect(sessionCard).toContainText('running');

  // Cleanup
  await context.cleanup();
});
```

### Example 2: SSE Event Streaming Test

```typescript
test('displays live SSE updates', async ({ page }) => {
  const mockServer = new MockServerClient();
  const context = mockServer.createTestContext('sse-updates');

  // Arrange: Initial session
  await context.setSessionsState([
    {
      id: 'session-1',
      status: 'running',
      prompt: 'Test task',
    },
  ]);

  // Mock SSE endpoint with events
  await context.expectRequest({
    method: 'GET',
    urlPattern: { type: 'regex', value: '/api/v1/sessions/session-1/events' },
    response: {
      status: 200,
      headers: { 'content-type': 'text/event-stream' },
      body: 'event: thinking\ndata: {"thought":"Analyzing code"}\n\n',
    },
    lifecycle: 'persistent',
  });

  await page.goto(`/?tenant_id=${context.tenantId}`);

  // Assert: Activity should appear
  await expect(page.locator('.activity-row')).toContainText('Analyzing code');

  await context.cleanup();
});
```

### Example 3: Visual Regression Test

```typescript
test('test_visual_active_session_card', async ({ page }) => {
  const mockServer = new MockServerClient();
  const context = mockServer.createTestContext('visual-active-card');

  // Arrange: Session with full metadata
  await context.setSessionsState([
    {
      id: 'visual-session',
      status: 'running',
      prompt: 'Implement dark mode theme',
      vcs: {
        repo_url: 'https://github.com/acme/app',
        branch: 'feature/dark-mode',
      },
      agent: {
        type: 'opencode-local',
        version: 'latest',
        count: 1,
      },
      recent_events: [
        { type: 'thinking', thought: 'Planning implementation', ts: Date.now() - 3000 },
        {
          type: 'tool_execution',
          tool_name: 'write',
          last_line: 'Writing theme.css',
          ts: Date.now() - 2000,
        },
        { type: 'tool_output', tool_name: 'write', output: 'File written', ts: Date.now() - 1000 },
      ],
    },
  ]);

  await page.goto(`/?tenant_id=${context.tenantId}`);

  const card = page.locator('[data-testid="task-card"]').first();
  await expect(card).toBeVisible();

  // Visual regression check
  await expect(card).toHaveScreenshot('active-session-card.png');

  await context.cleanup();
});
```

### Example 4: Parallel Test Execution

```typescript
test.describe.parallel('Session Management', () => {
  test('test A', async ({ page }) => {
    const context = mockServer.createTestContext('test-a');
    await context.setSessionsState([{ id: 'a-session', prompt: 'Task A' }]);
    // Tests run isolated - no interference
  });

  test('test B', async ({ page }) => {
    const context = mockServer.createTestContext('test-b');
    await context.setSessionsState([{ id: 'b-session', prompt: 'Task B' }]);
    // Different tenant_id - completely isolated
  });
});
```

## Implementation Phases

### Phase 1: Rust Mock Control API

- [ ] Create `mock_control.rs` module
- [ ] Implement `MockStore` with tenant isolation
- [ ] Add `/__mock__/expect` endpoint
- [ ] Add `/__mock__/state` endpoint
- [ ] Add `/__mock__/reset` endpoint
- [ ] Add `/__mock__/requests` endpoint
- [ ] Integrate with `SessionStore` and `DraftStore`

### Phase 2: TypeScript Test Helpers

- [ ] Create `test-helpers/mock-server.ts`
- [ ] Implement `MockServerClient` class
- [ ] Implement `TestContext` class
- [ ] Add request matching helpers
- [ ] Add response configuration builders

### Phase 3: Test Migration

- [ ] Update `global-setup.ts` (no longer needed)
- [ ] Migrate failing session card tests
- [ ] Migrate accessibility tests
- [ ] Migrate visual regression tests
- [ ] Migrate SSE tests

### Phase 4: Documentation

- [ ] Document API in this file
- [ ] Create `WebUI-Testing-Architecture.md`
- [ ] Add example tests to README
- [ ] Document best practices

## Benefits

1. **True Test Isolation**: Each test has independent state
2. **Parallel Execution**: No test interference
3. **Clear Test Structure**: AAA pattern is obvious
4. **Flexible Mocking**: Support for any test scenario
5. **Verification**: Can assert on requests made
6. **Realistic**: Full control over server behavior
7. **Performance**: No scenario playback overhead

## Trade-offs

- **More Setup Code**: Each test needs explicit arrangement
- **Rust Changes Required**: Mock control API in backend
- **Learning Curve**: New API for test authors

Benefits far outweigh trade-offs for maintainable, reliable E2E tests.

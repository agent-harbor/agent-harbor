# Agent Harbor WebUI Application

SolidJS-based web interface for Agent Harbor with comprehensive testing architecture.

## Overview

This is the main SolidJS application for Agent Harbor WebUI, implementing:

- **MVVM Architecture**: Class-based stores with Effect.ts services
- **SSR + Client Hydration**: Server-side rendering with progressive enhancement
- **Real-time Updates**: SSE streaming for live session activity
- **Draft Autosave**: 500ms debounced saves with request invalidation
- **Keyboard Navigation**: Full keyboard-only navigation support
- **Accessibility**: WCAG AA compliant

## Project Structure

```
src/
├── services/              # Effect.ts services (injectable dependencies)
│   ├── clock.ts           # Clock service (Live/Test implementations)
│   ├── api-client.ts      # ApiClient service (wraps REST client)
│   ├── sse-manager.ts     # SSEManager service (Effect Streams)
│   ├── storage.ts         # Storage service (localStorage abstraction)
│   └── runtime.ts         # Runtime composition (Live/Test)
│
├── state/                 # State management (stores)
│   ├── live-store.ts      # Main application store
│   ├── types/             # Pure functions and types
│   │   └── index.ts       # Activity row formatting, state types
│   └── __tests__/         # Store unit tests
│
├── components/            # SolidJS components
│   ├── SessionCard.tsx
│   ├── DraftCard.tsx
│   ├── ActivityRow.tsx
│   ├── Toast.tsx
│   └── Footer.tsx
│
├── routes/                # SolidStart routes
│   ├── index.tsx          # Task feed (home page)
│   └── sessions/[id].tsx  # Session details
│
└── test/                  # Test infrastructure
    ├── scenario-loader.ts     # YAML scenario loader
    ├── scenario-runner.ts     # Scenario execution engine
    ├── ssr-rendering.test.ts  # SSR tests
    └── __tests__/
        ├── scenario-infrastructure.test.ts
        └── e2e-scenario-tests.test.ts
```

## Testing

The application has comprehensive test coverage with 300+ tests across 7 layers:

### Quick Start

```bash
# Run all unit tests (~10s, 192 tests)
just webui-test-unit

# Run scenario tests (~30s, 30 tests)
just webui-test-scenario

# Run all tests
just webui-test-all
```

### Testing Guides

Comprehensive documentation for testing:

- **[Testing Architecture](../../docs/testing/README.md)** - Overview of testing strategy
- **[How to Write Tests](../../docs/testing/How-To-Write-Tests.md)** - Guide for writing new tests
- **[How to Run Tests](../../docs/testing/How-To-Run-Tests.md)** - Running and debugging tests
- **[Troubleshooting](../../docs/testing/Troubleshooting-Guide.md)** - Common issues and fixes
- **[Best Practices](../../docs/testing/Best-Practices.md)** - Test quality guidelines

### Test Layers

1. **Service Unit Tests** (M0) - 48 tests
   - Clock, ApiClient, SSEManager, Storage services
   - Location: `src/services/*.test.ts`

2. **Store Unit Tests** (M1-M3) - 98 tests
   - LiveStore, activity rows, draft autosave
   - Location: `src/state/__tests__/*.test.ts`

3. **Integration Tests** (M4-M6) - 46 tests
   - SSE streaming, keyboard navigation, footer shortcuts
   - Location: `src/state/__tests__/*.test.ts`

4. **SSR Tests** (M10) - 18 tests
   - Server-side rendering, hydration
   - Location: `src/test/ssr-rendering.test.ts`

5. **Scenario Tests** (M11-M12) - 30 tests
   - Complex E2E flows with YAML scenarios
   - Location: `src/test/__tests__/*.test.ts`

### Running Specific Tests

```bash
# Single test file
just webui-test-unit src/state/__tests__/draft-autosave-comprehensive.test.ts

# Tests matching pattern
yarn test --grep "autosave"

# Watch mode for development
yarn test:watch

# Generate coverage report
yarn test:coverage
```

## Development

### Prerequisites

```bash
# Enter Nix development environment
nix develop

# Install dependencies
yarn install
```

### Dev Server

```bash
# Start development server
yarn dev

# Build for production
yarn build

# Start production server
yarn start
```

### Architecture Patterns

#### Class-Based Stores with Effect Services

The application uses class-based stores that receive Effect services for testability:

```typescript
// src/state/live-store.ts
export class LiveStore {
  constructor(
    private services: {
      clock: Clock;
      apiClient: ApiClient;
      sseManager: SSEManager;
      storage: Storage;
    },
  ) {}

  async updateDraftLocal(id: string, updates: DraftUpdate) {
    const now = await this.services.clock.now();
    // ... rest of logic
  }
}
```

#### Effect Services for Dependency Injection

All external dependencies are abstracted as Effect services:

```typescript
// src/services/clock.ts
export interface Clock {
  readonly now: Effect.Effect<number>;
  readonly setTimeout: (cb: () => void, ms: number) => Effect.Effect<TimeoutHandle>;
}

// Live implementation (production)
export const LiveClock: Clock = {
  now: Effect.sync(() => Date.now()),
  setTimeout: (cb, ms) => Effect.sync(() => setTimeout(cb, ms)),
};

// Test implementation (tests)
export class TestClock implements Clock {
  private currentTime = 0;

  advance(ms: number) {
    this.currentTime += ms;
  }

  now = Effect.sync(() => this.currentTime);
  // ... rest of implementation
}
```

#### Pure Functions for Testability

Complex logic is extracted into pure functions:

```typescript
// src/state/types/index.ts
export function applyEventToActivity(activity: ActivityState, event: SSEEvent): ActivityState {
  // Pure function - no side effects
  // Easy to test
}

export function formatActivityRow(row: ActivityRow): string {
  // Pure function
}
```

### Writing Tests

#### Unit Test Example

```typescript
import { describe, it, expect, beforeEach } from 'vitest';
import { LiveStore } from '../live-store';
import { TestClock } from '../../services/clock';
import { MockApiClient } from '../../services/api-client.test';

describe('LiveStore', () => {
  let store: LiveStore;
  let clock: TestClock;

  beforeEach(() => {
    clock = new TestClock();
    store = new LiveStore({
      clock,
      apiClient: new MockApiClient(),
      sseManager: new MockSSEManager(),
      storage: new MockStorage(),
    });
  });

  it('saves draft after debounce', async () => {
    store.updateDraftLocal('draft1', { prompt: 'Hello' });

    // Advance past 500ms debounce
    clock.advance(600);
    await clock.flush();

    expect(store.getDraft('draft1')?.saveState).toBe('saved');
  });
});
```

#### Key Principles

1. **Always use mock services** - Never make real HTTP calls or use real time
2. **Use TestClock** - Control time deterministically
3. **Test isolation** - Each test should be independent
4. **Test behavior, not implementation** - Focus on what, not how

### Code Quality

#### Linting

```bash
# Run ESLint
yarn lint

# Fix auto-fixable issues
yarn lint:fix
```

#### Type Checking

```bash
# Check types
yarn typecheck
```

#### Formatting

```bash
# Format with Prettier
yarn format
```

### Performance Targets

The application meets strict performance targets:

- **TTI < 2s** on 3G Fast (1.6 Mbps, 150ms RTT)
- **SSE Latency < 300ms** from event to DOM update
- **Bundle Size** < 500KB initial JavaScript
- **Memory Leak** < 10MB over 10s of SSE streaming

Verified by performance tests in `../e2e-tests/tests/performance-tests.spec.ts`.

### Accessibility

The application is WCAG AA compliant:

- Full keyboard navigation
- Screen reader support with ARIA landmarks
- Focus management
- High contrast mode support
- Color contrast ratios meet standards

Verified by accessibility tests using axe-core.

## Dependencies

### Core Framework

- **SolidJS** - Reactive UI framework
- **SolidStart** - SSR and routing
- **Effect.ts** - Dependency injection and testability

### HTTP & Real-time

- **@agent-harbor/rest-client** - REST API client
- **EventSource** - SSE streaming (native browser API)

### Testing

- **Vitest** - Unit test runner
- **@testing-library/solid** - Component testing utilities
- **happy-dom** - Lightweight DOM for tests

### Development

- **TypeScript** - Type safety
- **ESLint** - Linting
- **Prettier** - Code formatting

## Environment Variables

```bash
# API base URL (defaults to /api)
VITE_API_BASE_URL=http://localhost:8080/api

# SSE endpoint (defaults to /api/v1/sessions/{id}/events)
VITE_SSE_BASE_URL=http://localhost:8080/api
```

## Build Configuration

### Development Build

```bash
yarn build:dev
```

Optimized for fast iteration:

- Source maps enabled
- No minification
- Fast rebuild times

### Production Build

```bash
yarn build
```

Optimized for performance:

- Minification enabled
- Tree shaking
- Code splitting
- Source maps for production debugging

## Troubleshooting

### Tests Failing

See [Troubleshooting Guide](../../docs/testing/Troubleshooting-Guide.md) for detailed help.

Common issues:

1. **Not in Nix shell** - Run `nix develop`
2. **Port conflicts** - Kill processes on ports 3001-3002
3. **Stale dependencies** - Run `yarn install`

### Development Server Issues

```bash
# Clear build cache
rm -rf .solid .vinxi node_modules/.vite

# Reinstall dependencies
yarn install

# Restart dev server
yarn dev
```

## Contributing

### Before Submitting PR

1. Run all tests: `just webui-test-all`
2. Check linting: `yarn lint`
3. Check types: `yarn typecheck`
4. Format code: `yarn format`
5. Update tests for new features
6. Document breaking changes

### Test Requirements

All PRs must include tests:

- **New features** → Unit tests + E2E tests
- **Bug fixes** → Regression test
- **Refactoring** → Verify existing tests pass

See [How to Write Tests](../../docs/testing/How-To-Write-Tests.md) for guidance.

## Documentation

### Testing Documentation

Complete testing guides in `../../docs/testing/`:

- [How to Write Tests](../../docs/testing/How-To-Write-Tests.md)
- [How to Run Tests](../../docs/testing/How-To-Run-Tests.md)
- [Troubleshooting Guide](../../docs/testing/Troubleshooting-Guide.md)
- [Best Practices](../../docs/testing/Best-Practices.md)

### Architecture Documentation

- [WebUI Testing Architecture](../../specs/Public/WebUI-Testing-Architecture.md)
- [WebUI PRD](../../specs/Public/WebUI-PRD.md)
- [E2E Tests Design](../../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md)

## License

See [LICENSE](../../LICENSE) in repository root.

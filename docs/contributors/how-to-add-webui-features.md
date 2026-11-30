# How to Add WebUI Features

This guide describes the end-to-end process for adding a new user-facing feature to
the Agent Harbor WebUI. Follow these steps in order — each layer builds on the previous
one, and skipping layers leads to gaps that are expensive to backfill.

## Core vs Platform Features

The WebUI codebase is split between two repositories:

| Repository                 | Visibility                      | Purpose                                                                                                                                |
| -------------------------- | ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-harbor` (this repo) | Will be open-sourced            | Core dashboard — powers a locally running Agent Harbor server for end users                                                            |
| `platform` (git submodule) | Private, Agent Harbor team only | Commercial features — auth, billing, team management, managed executors ([Platform-Commercial.md](../../specs/Platform-Commercial.md)) |

The `platform/` directory is a **git submodule** (`git@github.com:agent-harbor/platform.git`).
For Agent Harbor team members, `git submodule update --init` fetches it. For open-source
users, the directory is empty and the dashboard works standalone.

### Where does your code go?

| If your feature is...                          | Code location           | Examples                                                           |
| ---------------------------------------------- | ----------------------- | ------------------------------------------------------------------ |
| Available in local mode (no auth, single-user) | `webui/app/src/`        | Task feed, session detail, executor summary, settings              |
| A commercial platform feature                  | `platform/src/`         | Auth pages, billing, team management, subscription                 |
| A route shell for a platform feature           | `webui/app/src/routes/` | Thin ~15-line files that lazy-import from `@agent-harbor/platform` |

### How platform features integrate

**Capability detection**: `PlatformContext` (`contexts/PlatformContext.tsx`) fetches
`GET /api/v1/platform/capabilities` at startup. In local mode the endpoint doesn't
exist, so all capabilities default to `false`.

**Route shells**: Platform routes live in the open-source repo as thin wrappers.
They import the real page statically from the `@agent-harbor/platform-contract/<feature>`
seam and wrap it with `<PlatformOnly>`, which renders the children when the capability is
present or an `<UpgradeCTA>` when it isn't. Which implementation the seam names is settled
when the bundle is built: `webui/app/platform-contract-aliases.ts` points each entry of
`PLATFORM_CONTRACT_COMPONENTS` at the platform submodule's file when that file exists, and
otherwise the always-present open-source contract package (`js-libs/platform-contract`)
supplies its fallback. A missing
platform feature is therefore a build-time choice, and a page that fails to load at run time
is an error, never an empty page:

```typescript
// webui/app/src/pages/portal/TeamPageView.tsx — stays in open-source repo
import { TeamPage } from '@agent-harbor/platform-contract/team';
import { PlatformOnly } from '../../components/platform/PlatformOnly';

export function TeamPageView(props: { vm: TeamPageVM }) {
  return (
    <PlatformOnly feature="teams" featureLabel="Team Management">
      <TeamPage api={props.vm.api} orgId={props.vm.orgId()} /* … */ />
    </PlatformOnly>
  );
}
```

A new platform feature adds its row to `PLATFORM_CONTRACT_COMPONENTS` and its fallback to
`js-libs/platform-contract`.

**Navigation**: The portal sidebar reads from `lib/nav-registry.ts`. Core items
(Dashboard, API Keys, Usage) are always shown. Platform items (Team, Subscription,
Billing) appear only when the corresponding capability is detected. Each `NavItem`
and `NavSection` has an optional `requires` field gating it on a capability.

**ViewModels**: Platform ViewModels live in `platform/src/viewmodel/`. Route shells
import helpers and types from them (e.g., `formatCurrency` from `billing-vm.ts`).

**Storybook**: Platform stories live in `platform/src/stories/`. The Storybook config
(`webui/app/.storybook/main.ts`) conditionally includes them when the submodule is
checked out — this means platform stories only appear for Agent Harbor team members.

### Adding a platform feature

Follow the same 8-step process below, but:

1. Put ViewModels in `platform/src/viewmodel/`, not `webui/app/src/viewmodel/`
2. Put ViewModel tests in `platform/src/viewmodel/__tests__/`
3. Put Storybook stories in `platform/src/stories/`
4. The route shell stays in `webui/app/src/routes/` (thin wrapper with `<PlatformOnly>`)
5. Register navigation items in `platform/src/nav/platform-nav-items.ts` and mirror
   them in `webui/app/src/lib/nav-registry.ts` with a `requires` gate

## Overview

Adding a WebUI feature touches up to seven layers:

```
1. Spec           → Document what the feature does (WebUI-PRD.md)
2. REST API       → Ensure the server exposes the data/actions needed
3. REST Client    → Add TypeScript types and client methods
4. ViewModel      → Pure presentation logic (framework-free)
5. ViewModel Tests→ Verify state transitions with Vitest
6. View Component → SolidJS component that renders the ViewModel
7. Storybook      → Visual stories for every state/variant
8. E2E Tests      → Playwright tests with the mock REST server
```

The goal is to push logic **down** to the lowest testable layer. ViewModels are
fast and deterministic. Storybook stories catch visual regressions. E2E tests
cover the browser-specific glue. Each layer has a distinct job.

## Step 1: Spec — Document the Feature

**Where**: `specs/WebUI-PRD.md`

Add a section describing:

- What the user sees and can do
- Which REST API endpoints are involved
- How the feature appears in the task card, task detail page, navbar, or portal

If the feature requires a new REST endpoint, document it in the relevant handler
spec or in the OpenAPI contract at `crates/ah-rest-api-contract/`.

**Tip**: Describe the feature from the user's perspective first ("The user sees a
progress bar on each session card"), then from the data perspective ("The progress
bar reads from `GET /api/v1/tasks/{id}/milestones`").

## Step 2: REST API — Ensure the Backend Exists

**Where**: `crates/ah-rest-server/src/handlers/`, `crates/ah-rest-api-contract/src/`

Check whether the REST endpoint already exists. If not:

1. Define the request/response types in `ah-rest-api-contract` (`src/types.rs`)
2. Implement the handler in `ah-rest-server` (`src/handlers/`)
3. Register the route in `src/server.rs`
4. Add Rust unit tests for the handler

The WebUI should never need to compute data that the server could provide. If you
find yourself writing complex data transformations in the frontend, consider adding
a server endpoint instead.

## Step 3: REST Client — Add TypeScript Types and Methods

**Where**: `js-libs/rest-client/src/types.ts`, `js-libs/rest-client/src/client.ts`

### Types

Add TypeScript interfaces matching the server's JSON response shapes. Use camelCase
properties (the Rust server uses `#[serde(rename_all = "camelCase")]`).

```typescript
// js-libs/rest-client/src/types.ts

/** Response from GET /api/v1/executors/summary */
export interface ExecutorSummaryResponse {
  total: number;
  available: number;
  byOs: Record<string, OsExecutorCount>;
}
```

### Client Methods

Add methods to the `ApiClient` class using the private `this.request<T>()` helper:

```typescript
// js-libs/rest-client/src/client.ts

async getExecutorSummary(): Promise<ExecutorSummaryResponse> {
  return this.request('/executors/summary');
}
```

### Re-exports

Add re-exports in:

- `js-libs/rest-client/src/index.ts` (package entry point)
- `webui/app/src/lib/api.ts` (WebUI re-export barrel)

### Effect-Wrapped Methods (Optional)

If the feature uses the Effect-based service layer, add wrapped methods in
`webui/app/src/services/api-client.ts`. Most components use the raw `apiClient`
directly via `createResource`, so this is only needed for state management code
that uses Effect.

### Tests

Add type-level and method-signature tests in `js-libs/rest-client/tests/`, and a drift
guard that holds each new hand-written type in `src/types.ts` equal to its schema in
`public-repo/api/openapi.json`, which is generated from `ah-rest-api-contract`, the types
the server serializes. `js-libs/rest-client/tests/usage-summary.test.ts` is the pattern:
it parses the real `types.ts` and the real `openapi.json` and mocks nothing. A field the
server renames then fails this test even when the client, its mocks and the E2E fixtures
still agree with each other.

## Step 4: ViewModel — Pure Presentation Logic

**Where**: `webui/app/src/viewmodel/<feature>-vm.ts`

The ViewModel is a **pure TypeScript class** with zero framework dependencies. It
takes API response data as input and exposes computed getters for the view to bind to.

### What a ViewModel stores (state)

| Store this            | Not this                    |
| --------------------- | --------------------------- |
| `status: 'completed'` | `color: 'text-green-400'`   |
| `progressPercent: 75` | `width: '75%'`              |
| `availabilityLevel`   | `badgeClass: 'bg-cyan-...'` |
| `isExpanded: boolean` | `icon: '▼'`                 |

**Key rules**:

- No imports from `solid-js`, `@solidjs/router`, or any browser API
- No CSS class names, display text, or icon characters
- Export helper functions alongside the class for direct unit testing
- Use `get` accessors for computed values

### Example

```typescript
// webui/app/src/viewmodel/executor-summary-vm.ts

import type { ExecutorSummaryResponse } from '~/lib/api';

export type AvailabilityStatus = 'all_available' | 'partial' | 'none_available' | 'no_executors';

export function getAvailabilityStatus(total: number, available: number): AvailabilityStatus {
  if (total === 0) return 'no_executors';
  if (available === total) return 'all_available';
  if (available === 0) return 'none_available';
  return 'partial';
}

export function formatExecutorCount(available: number, total: number): string {
  return `${available}/${total}`;
}

export class ExecutorSummaryVM {
  private data: ExecutorSummaryResponse | null;

  constructor(data: ExecutorSummaryResponse | null) {
    this.data = data;
  }

  get countText(): string {
    if (!this.data) return '—';
    return formatExecutorCount(this.data.available, this.data.total);
  }

  get availabilityStatus(): AvailabilityStatus {
    if (!this.data) return 'no_executors';
    return getAvailabilityStatus(this.data.total, this.data.available);
  }
}
```

## Step 5: ViewModel Tests

**Where**: `webui/app/src/viewmodel/__tests__/<feature>-vm.test.ts`

Test every exported helper function and every VM getter. Use the AAA pattern.
Create fixture factories for sample data.

### What to test

- **Helper functions**: Each pure function with representative inputs + edge cases
- **VM construction**: With valid data, null data, empty collections
- **Computed getters**: Verify the correct output for each meaningful input state
- **State transitions**: If the VM has mutators (`setQuery()`, `update()`), test before/after
- **Edge cases**: Zero values, very large values, empty strings, undefined optional fields

### What NOT to test

- CSS classes, display text, or icon characters (those belong in the View layer)
- Framework-specific behavior (signals, reactivity)

### Example

```typescript
// webui/app/src/viewmodel/__tests__/executor-summary-vm.test.ts

import { describe, it, expect } from 'vitest';
import {
  ExecutorSummaryVM,
  formatExecutorCount,
  getAvailabilityStatus,
} from '../executor-summary-vm';

describe('formatExecutorCount', () => {
  it('formats available/total', () => {
    expect(formatExecutorCount(3, 4)).toBe('3/4');
  });

  it('handles zeros', () => {
    expect(formatExecutorCount(0, 0)).toBe('0/0');
  });
});

describe('ExecutorSummaryVM', () => {
  it('returns dash for null data', () => {
    const vm = new ExecutorSummaryVM(null);
    expect(vm.countText).toBe('—');
    expect(vm.availabilityStatus).toBe('no_executors');
  });

  it('computes count text from response data', () => {
    const vm = new ExecutorSummaryVM({ total: 4, available: 3, byOs: {} });
    expect(vm.countText).toBe('3/4');
    expect(vm.availabilityStatus).toBe('partial');
  });
});
```

### Running tests

```bash
cd webui/app && npx vitest run src/viewmodel/__tests__/<feature>-vm.test.ts
```

## Step 6: View Component — SolidJS Rendering

**Where**: `webui/app/src/components/<area>/<Feature>.tsx`

The View component is a thin SolidJS wrapper that:

1. Fetches data from the API using `createResource`
2. Creates a ViewModel instance from the data
3. Maps ViewModel state to Tailwind classes, text, and icons
4. Delegates user interactions back to callbacks or API calls

### Key patterns

```typescript
// webui/app/src/components/layout/ExecutorSummary.tsx

import { Show, createResource, createMemo } from 'solid-js';
import { apiClient, type ExecutorSummaryResponse } from '~/lib/api';
import { ExecutorSummaryVM } from '~/viewmodel/executor-summary-vm';

const EMPTY_EXECUTOR_SUMMARY: ExecutorSummaryResponse = { total: 0, available: 0, byOs: {} };

// A rejected resource rethrows on every read, so the fetcher settles every
// outcome: a failed request renders the empty summary, never a crash.
async function fetchExecutorSummary(): Promise<ExecutorSummaryResponse> {
  try {
    return await apiClient.getExecutorSummary();
  } catch (error) {
    console.error('[ExecutorSummary] Failed to fetch executor summary:', error);
    return EMPTY_EXECUTOR_SUMMARY;
  }
}

export const ExecutorSummary = () => {
  const [data] = createResource(fetchExecutorSummary);

  const vm = createMemo(() => new ExecutorSummaryVM(data() ?? null));

  // Map VM state to presentation in the JSX
  const statusColor = () => {
    switch (vm().availabilityStatus) {
      case 'all_available': return 'text-green-400';
      case 'partial': return 'text-yellow-400';
      case 'none_available': return 'text-red-400';
      default: return 'text-gray-500';
    }
  };

  return (
    <Show when={data()}>
      <span class={`text-xs ${statusColor()}`}>
        {vm().countText} executors
      </span>
    </Show>
  );
};
```

A resource whose fetcher can reject must not be read before its `.error` is checked:
`data() ?? null` and `<Show when={data()}>` throw on a rejected resource
([Resource-backed stories and Solid's rethrow](how-to-run-all-test-suites-to-fix-issues.md#resource-backed-stories-and-solids-rethrow)).
Either settle every outcome in the fetcher, as above, or test `data.error` and
`data.loading` first and render distinct error and loading states.

### Design system

- **Background**: `bg-gray-950` (page), `bg-[#0d1117]` (cards/panels), `bg-gray-900` (dropdowns)
- **Text**: `text-gray-200` (primary), `text-gray-400` (secondary), `text-gray-500` (muted)
- **Brand accent**: `text-cyan-400` / `bg-cyan-400` / `border-cyan-400`
- **Font**: `font-mono text-[11px]` for cards, `text-xs`/`text-sm` for UI
- **Borders**: `border-gray-800` (standard), `border-cyan-400/50` (selected)
- **Focus**: `focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400`
- **Buttons**: Always `cursor-pointer`, `disabled:opacity-50 disabled:cursor-not-allowed`

### Integration points

| Feature location      | File to modify                                         |
| --------------------- | ------------------------------------------------------ |
| Navbar badge/status   | `components/layout/Navbar.tsx`                         |
| Session card metadata | `viewmodel/session-card-vm.ts` + `SessionCardView.tsx` |
| Task detail sidebar   | `routes/(app)/tasks/[id].tsx` (left panel)             |
| Task detail main area | `routes/(app)/tasks/[id].tsx` (right panel)            |
| Portal dashboard      | `components/portal/PortalDashboard.tsx`                |

## Step 7: Storybook Stories

**Where**: Co-located with the component as `<Component>.stories.tsx`

Every new View component needs Storybook stories covering **all visual states**.
Stories use hardcoded data — no API calls, no SSE, no real backend.

### Story structure

```typescript
// webui/app/src/components/layout/ExecutorSummary.stories.tsx

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

// A standalone story component that wraps the real component with mock data
const ExecutorSummaryStory = (props: { data: ExecutorSummaryResponse }) => {
  // Render with pre-loaded data, bypassing API calls
  return <ExecutorSummaryView data={props.data} />;
};

export default {
  title: 'Components/Layout/ExecutorSummary',
  component: ExecutorSummaryStory,
  decorators: [
    (Story: () => any) => (
      <div class="bg-gray-950 p-4">
        <Story />
      </div>
    ),
  ],
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ExecutorSummaryStory>;

type Story = StoryObj<typeof ExecutorSummaryStory>;

export const MultiOs: Story = {
  args: {
    data: { total: 4, available: 4, byOs: { linux: { total: 2, available: 2 }, macos: { total: 1, available: 1 }, windows: { total: 1, available: 1 } } },
  },
};

export const Empty: Story = {
  args: { data: { total: 0, available: 0, byOs: {} } },
};
```

### Required story variants

Every component should have stories for:

| Category         | Examples                                              |
| ---------------- | ----------------------------------------------------- |
| **Empty state**  | No data, zero counts, no items                        |
| **Loaded state** | Typical data, a few items                             |
| **Full state**   | Maximum reasonable data, many items, long text        |
| **Error state**  | API failure, invalid data                             |
| **Edge cases**   | Single item, boundary values, very long strings       |
| **Interactive**  | Expanded/collapsed, selected/unselected, hover states |

### Full-page stories

For features that affect the overall page layout (task detail page, dashboard),
create a **full-page story** that composes multiple components together:

```typescript
export default {
  title: 'Pages/TaskDetail',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export const WithMilestoneProgressAndFeedback: Story = {
  /* ... */
};
export const WithSemanticSearchOpen: Story = {
  /* ... */
};
```

### Running Storybook

```bash
cd webui/app && yarn storybook        # Dev server at localhost:6006
cd webui/app && yarn test:storybook   # Visual snapshot tests
```

## Step 8: E2E Tests — Playwright with Mock Server

**Where**: `webui/e2e-tests/tests/<feature>.spec.ts`

E2E tests verify browser-specific behavior that can't be tested at lower layers:
navigation, CSS layout, real DOM interactions, accessibility with screen readers.

### When to write E2E tests

| Write an E2E test for                        | Don't write an E2E test for           |
| -------------------------------------------- | ------------------------------------- |
| CSS layout verification (heights, widths)    | State transition logic (use VM tests) |
| Browser navigation (URL changes, back/fwd)   | Data formatting (use VM tests)        |
| Keyboard navigation across components        | API response parsing (use unit tests) |
| Screen reader accessibility                  | Visual appearance (use Storybook)     |
| Integration across multiple components/pages | Single component rendering            |

### E2E test pattern

```typescript
// webui/e2e-tests/tests/executor-dashboard.spec.ts

import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test.describe('Executor Dashboard', () => {
  test('displays executor count in navbar', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('executor-navbar');

    // Set up mock executor summary endpoint
    await context.expectRequest({
      method: 'GET',
      path: '/api/v1/executors/summary',
      response: {
        status: 200,
        body: {
          total: 4,
          available: 3,
          byOs: { linux: { total: 2, available: 2 }, macos: { total: 2, available: 1 } },
        },
      },
    });

    // ========== ACT ==========
    await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);
    await page.waitForSelector('[data-testid="executor-summary"]', { timeout: 5000 });

    // ========== ASSERT ==========
    const badge = page.locator('[data-testid="executor-summary"]');
    await expect(badge).toBeVisible();
    await expect(badge).toContainText('3/4');

    // ========== CLEANUP ==========
    await context.cleanup();
  });
});
```

### Mock server features

The mock server (`MockServerClient`) supports:

- `createTestContext(name)` — isolated tenant context per test
- `setSessionsState([...])` — pre-populate sessions
- `expectRequest({ method, path, response })` — mock any endpoint
- `getQueryParams()` — tenant/project params for URL
- `cleanup()` — remove test data

### Running E2E tests

```bash
# Start servers first
cd webui/e2e-tests && ./start-servers.sh

# Run tests
cd webui/e2e-tests && npx playwright test

# Run specific test
npx playwright test tests/executor-dashboard.spec.ts
```

## Putting It All Together: Checklist

When adding a new feature, use this checklist:

- [ ] **Spec**: Feature documented in `specs/WebUI-PRD.md`
- [ ] **REST API**: Backend endpoint exists (or created) with Rust tests
- [ ] **REST Client**: TypeScript types + client method + re-exports, with an `openapi.json` drift guard
- [ ] **ViewModel**: Pure TypeScript class with exported helpers
- [ ] **ViewModel Tests**: All getters, helpers, and edge cases covered
- [ ] **View Component**: SolidJS component using Tailwind dark theme
- [ ] **Integration**: Component wired into the correct page/layout
- [ ] **Storybook**: Stories for every visual state (empty, loaded, error, edge cases)
- [ ] **E2E Tests**: Playwright tests for browser-specific behavior
- [ ] **Type Check**: `cd webui/app && npx tsc --noEmit` passes
- [ ] **Full Suite**: `cd webui/app && npx vitest run` — no regressions

## Example: Adding a Feature End-to-End

Here's how the Executor Dashboard (M1 of WebUI Backend Integration) was added:

1. **Spec**: Executor badge in navbar described in WebUI-PRD.md
2. **REST API**: `GET /api/v1/executors/summary` already existed in `handlers/executors.rs`
3. **REST Client**: Added `ExecutorSummaryResponse` type and `getExecutorSummary()` method
4. **ViewModel**: Created `executor-summary-vm.ts` with `ExecutorSummaryVM` class + helpers
5. **ViewModel Tests**: 45 tests in `executor-summary-vm.test.ts`
6. **View Component**: Created `ExecutorSummary.tsx` with dropdown
7. **Integration**: Added `<ExecutorSummary />` to `Navbar.tsx`
8. **Storybook**: 5 stories (Empty, SingleOs, MultiOs, PartialAvailability, AllUnavailable)
9. **Type Check**: Clean
10. **Full Suite**: 4694 tests pass, 0 regressions

## References

- [WebUI PRD](../../specs/WebUI-PRD.md) — Product requirements
- [Platform-Commercial](../../specs/Platform-Commercial.md) — Commercial platform features (auth, billing, teams)
- [WebUI Testing Architecture](../../specs/WebUI-Testing-Architecture.md) — Test layers and patterns
- [Mock Server Design](../../specs/Mock-Server-Design.md) — Programmable mock server API
- [WebUI Testing Docs](../webui-testing/) — How to run and write tests
- [Milestone Files Spec](../../ah-lib/specs/Milestones-Files.md) — Tracking implementation progress

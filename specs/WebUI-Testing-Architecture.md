# WebUI Testing Architecture

<!-- cspell:words pallete throught asciicast -->

<!-- cspell:words lightbox -->

## Overview

The Agent Harbor WebUI uses a multi-layered testing strategy with MVVM architecture, Effect.ts for side effects, a programmable mock server for E2E tests, and Storybook for component-level visual snapshot testing. This document describes the testing architecture, best practices, and how to write effective tests.

## Architecture Layers

```
┌──────────────────────────────────────────────────────────┐
│                    E2E Tests                             │
│  (Playwright + Programmable Mock Server)                 │
│  - Browser-specific behavior (scrolling, focus, CSS)     │
│  - Visual regression (full-page screenshots)             │
│  - Accessibility (screen reader, keyboard nav)           │
│  - Integration flows requiring real navigation           │
└────────────────┬─────────────────────────────────────────┘
                 │
┌────────────────▼─────────────────────────────────────────┐
│          Storybook Visual Snapshot Tests                 │
│  (Storybook + Chromatic / snapshot runner)               │
│  - Component rendering from hardcoded ViewModel state    │
│  - All visual variants of each component                 │
│  - Responsive layout verification                        │
│  - Theme / dark mode variants                            │
│  - No SSE, no API, no navigation — pure props→pixels    │
└────────────────┬─────────────────────────────────────────┘
                 │
┌────────────────▼─────────────────────────────────────────┐
│              Integration Tests                           │
│  (jsdom + Mock APIs)                                     │
│  - Component integration                                 │
│  - State management flows                                │
│  - API interactions                                      │
└────────────────┬─────────────────────────────────────────┘
                 │
┌────────────────▼─────────────────────────────────────────┐
│               Unit Tests                                 │
│  (Vitest + Pure Functions)                               │
│  - ViewModels (pure state + transitions)                 │
│  - Models (pure state transitions)                       │
│  - Services (Effect.ts)                                  │
│  - Scenario-driven state transition tests (YAML)         │
└──────────────────────────────────────────────────────────┘
```

### Layer Responsibilities

| Layer                   | What it tests                                           | Speed     | Needs browser?    |
| ----------------------- | ------------------------------------------------------- | --------- | ----------------- |
| **Unit (ViewModel)**    | State transitions, async ops (fake time), service calls | <1s       | No                |
| **Storybook Snapshots** | Visual rendering from hardcoded state                   | ~5s/story | Headless Chromium |
| **Integration**         | Multi-component flows                                   | ~2s       | No (jsdom)        |
| **E2E (Playwright)**    | Full browser behavior, CSS, navigation                  | ~10s      | Yes               |

## State Management Architecture

The WebUI uses a **server-first** architecture:

- **Server** is the source of truth (SQLite database per State-Persistence.md)
- **Client** uses REST API for state mutations (per REST-Service/API.md)
- **SSE** provides real-time updates for session events
- **LiveStore class** (`state/live-store.ts`) manages client-side state

### LiveStore Class

The `LiveStore` class is a custom state management class (NOT a third-party library). It:

- Stores sessions, drafts, and focus state in JavaScript Maps
- Uses REST API (`ApiClient`) for server communication
- Subscribes to SSE for live session activity updates
- Uses Effect.ts for async operations (testable with fake time)
- Provides a singleton via `getLiveStore()` for production

### Context Providers

Three SolidJS context providers delegate to LiveStore:

| Context          | Responsibility                         |
| ---------------- | -------------------------------------- |
| `SessionContext` | Session list, refresh, stop, cancel    |
| `DraftContext`   | Draft CRUD, auto-save, task creation   |
| `FocusContext`   | Keyboard focus state, footer shortcuts |

### Testing LiveStore

LiveStore is fully testable with fake time:

```typescript
import { createTestRuntime } from '~/test/TestRuntime';
import { LiveStore } from '~/state/live-store';

const services = await createTestRuntime({
  mockApiClient: { updateDraft: vi.fn().mockResolvedValue({ id: 'draft-1' }) },
});
const store = new LiveStore(services);
```

## Testing Principles

1. **Test Pyramid**: Many unit tests, Storybook snapshots for visual variants, few E2E tests
2. **AAA Pattern**: Arrange-Act-Assert in every test
3. **Test Isolation**: Each test has independent state (no shared mocks)
4. **Parallel Execution**: Tests run concurrently without interference
5. **Deterministic**: Tests produce same results every time
6. **Fast Feedback**: Unit tests <10s, Storybook snapshots <30s, E2E tests <2min
7. **ViewModel/View Separation**: Business logic lives in pure ViewModels; View components are thin renderers that map ViewModel state to JSX

## ViewModel / View Architecture

### Design Pattern (Mirroring the TUI)

The TUI crate (`ah-tui`) implements a clean ViewModel/View separation:

- **`view_model/`** — Pure types representing what should appear on screen (e.g., `DashboardFocusState`, `AgentActivityRow`, `TaskCardType`). State transitions are defined as methods on these types. They can be instantiated with hardcoded values and tested without any rendering.
- **`view/`** — Pure rendering functions that map ViewModel types to Ratatui widgets. Given a ViewModel instance, the view function produces deterministic output.
- **`tests/`** — Golden snapshot tests create a ViewModel with specific state, render it, and compare the output to a stored reference image.

The WebUI follows the same pattern:

```
┌──────────────────────────────┐     ┌──────────────────────────┐
│     ViewModel                 │────▶│   View Component (JSX)   │
│  - Reactive stores (SolidJS)  │     │  - Binds to VM state     │
│  - State transitions          │     │  - No business logic     │
│  - Async ops (with services)  │     │  - Delegates to VM       │
│  - Testable with fake time    │     │                          │
└──────────────────────────────┘     └──────────────────────────┘
        │                                  │
        ▼                                  ▼
  Unit tests (Vitest)              Storybook stories
  State transition tests           Visual snapshot tests
  (with TestClock for async)       (VM over stand-in services)
```

The ViewModel reaches the world only through services it is given, sync or
async; the four places that give them are fixed by WTA-AREQ10 below.

### WebUI ViewModel Guidelines

**A ViewModel stores state, not presentation**:

ViewModels represent the _logical state_ of the UI, not how that state is visually rendered.
This separation enables:

- **i18n support**: Display text lives in the View layer where it can be translated
- **Theme flexibility**: Colors and CSS classes can change without touching business logic
- **Testability**: ViewModel tests verify state transitions, not visual output strings

| ViewModel stores (state)             | View handles (presentation)                 |
| ------------------------------------ | ------------------------------------------- |
| `saveStatus: 'saved' \| 'saving'`    | Text: "Saved", "Saving..." (i18n)           |
| `usageLevel: 'low' \| 'medium'`      | Colors: `text-green-600`, `text-yellow-600` |
| `isExpanded: boolean`                | CSS classes, icon rotation                  |
| `errorCode: string \| null`          | Error message text (i18n), error styling    |
| `activityType: 'thinking' \| 'tool'` | Icons, row styling                          |

**A ViewModel can**:

- Be a TypeScript class or module with state management logic
- Create and manage SolidJS reactive stores (`createStore`, `createSignal`) — this is the natural way to manage state that Views subscribe to
- Have async methods for operations like API calls or delayed transitions
- Depend on services (e.g., API clients, SSE managers) as long as those services are:
  - Purely computational, OR
  - Mockable with simulated delays using fake time (Effect.ts TestClock)
- Expose state as reactive stores or computed properties that Views bind to
- Store state as **enums or semantic values** (e.g., `'saved'`, `'error'`, `75` percent)

**A ViewModel must NOT store**:

- CSS class names (e.g., `'text-green-600'`, `'bg-red-50'`)
- Display text that should be translated (e.g., `'Saved'`, `'Save failed'`)
- Icon characters or icon component references
- Theme-specific values

**ViewModel Testing with Fake Time**:

ViewModels with async operations are fully testable using Effect.ts TestClock:

- Async operations execute instantly with simulated time advancement
- Failures can be injected to test error handling paths
- All state transitions are verified without actual delays or browser rendering
- Tests remain fast (<1ms per test) and deterministic

```typescript
// Example: Testing async state transitions with fake time
test('save status transitions through saving → saved', async () => {
  await Effect.runPromise(resetTestTime(0));

  const vm = new DraftCardVM({ saveDelay: 1000 });
  vm.startSave(); // triggers async save

  expect(vm.saveStatus).toBe('saving');

  await Effect.runPromise(TestClockImpl.advanceTime(1000));

  expect(vm.saveStatus).toBe('saved');
});
```

**A View component must**:

- Subscribe to ViewModel's reactive state (stores, signals)
- Contain no business logic beyond JSX conditional rendering
- Delegate all user interactions to ViewModel methods
- **Map enum states to presentation**: colors, CSS classes, i18n text, icons
- Use presentation helper functions (co-located with View or in `view/presentation/`)

**View-layer presentation helpers**:

Views may use helper functions to map ViewModel state to presentation. These helpers
belong in the View layer (not ViewModel) and should be co-located with the View component
or in a shared `view/presentation/` directory:

```typescript
// view/presentation/save-status-display.ts
import type { SaveStatusType } from '~/viewmodel/types';
import { t } from '~/i18n'; // hypothetical i18n function

export interface SaveStatusDisplay {
  text: string; // Localized text
  icon: string; // Icon character or component
  colorClass: string; // Tailwind CSS class
  bgClass: string; // Tailwind CSS class
}

export const getSaveStatusDisplay = (status: SaveStatusType): SaveStatusDisplay => {
  switch (status) {
    case 'saved':
      return {
        text: t('status.saved'),
        icon: '✓',
        colorClass: 'text-green-600',
        bgClass: 'bg-green-50',
      };
    case 'saving':
      return {
        text: t('status.saving'),
        icon: '⟳',
        colorClass: 'text-orange-600',
        bgClass: 'bg-orange-50',
      };
    case 'unsaved':
      return {
        text: t('status.unsaved'),
        icon: '○',
        colorClass: 'text-gray-500',
        bgClass: 'bg-gray-50',
      };
    case 'error':
      return {
        text: t('status.saveFailed'),
        icon: '✗',
        colorClass: 'text-red-600',
        bgClass: 'bg-red-50',
      };
  }
};
```

### Existing ViewModels

The `viewmodel/` directory already contains pure ViewModels following this pattern:

| ViewModel               | File                                    | Purpose                                          |
| ----------------------- | --------------------------------------- | ------------------------------------------------ |
| `AutocompleteVM`        | `viewmodel/autocomplete-vm.ts`          | The composer's completion by mode (WAC-AREQ1..8) |
| `FileContextSelectorVM` | `viewmodel/file-context-selector-vm.ts` | File attachment selection state                  |
| `ToolConfigurationVM`   | `viewmodel/tool-configuration-vm.ts`    | Tool panel configuration state                   |
| `DraftCardVM`           | `viewmodel/draft-card-vm.ts`            | Draft save status enum, validation, prompt state |

Each has unit tests in `viewmodel/__tests__/` that verify state transitions with no browser or DOM.
(`ContextWindowIndicatorVM` and `ResponseStreamingVM` were removed on
2026-11-24 with the components they served: the card's context pie and the
activity feed replaced them.)

The page ViewModels live with their page under `pages/`: the task details
page (`createTaskDetailsPageVM`), home and conversation
(`createHomePageVM`), dashboard (`createDashboardPageVM`), workspace index
(`createWorkspaceIndexPageVM`), LLM traffic, arena (`createArenaPageVM`),
leaderboard (`createLeaderboardPageVM`), Settings (`createSettingsPageVM`),
`/changes` (`createChangesPageVM`), sign-out (`createSignOutPageVM`) and
the hosted auth pages (`createDeviceVerificationPageVM`,
`createInviteAcceptPageVM`, `createVerifyEmailPageVM`) and the admin
dashboard (`createAdminDashboardPageVM`) and the global Analytics page
(`createAnalyticsPageVM`, whose plugin panels take a stand-in plugin-host
transport in stories, `stand-ins/plugins.ts`), the org chart (`OrgChartVM`,
given its services through `useOrgChartPageServices`), Marketplace
(`createMarketplacePageVM`, `stand-ins/marketplace.ts`), Plan
(`createPlanPageVM`; its one service, task creation, comes through
`usePlanTaskCreation`), Scheduled Tasks (`createScheduledTasksPageVM` for
the list, `createScheduledTaskPageVM` for one task, over
`stand-ins/scheduled-tasks.ts`), Session Analytics
(`createSessionAnalyticsPageVM`, the scope tiers over
`createStandInSessionAnalyticsServices` in `stand-ins/analytics.ts`), the
data-source audit (`createDataSourceAuditPageVM`, over
`stand-ins/data-source-audit.ts`), onboarding (`createOnboardingPageVM`:
what the platform's wizard is handed, over `stand-ins/onboarding.ts`) and
the read-only shared-session page
(`createSharedSessionPageVM`: the session stream and the recording boundary,
over `stand-ins/shared-session.ts`); each has a `services.ts`, a
`live-services.ts` and a `services-context.tsx` through which a route gets
its services, and its stand-in in `stand-ins/`. The other storied admin and portal pages
(tenants, audit logs; the portal dashboard, API keys, documentation,
support) are page Views over components that read the admin or portal API
through `AdminApiProvider` / `PortalApiProvider` (`services/*/context.tsx`),
which a story fills with `stand-ins/admin.ts` and `stand-ins/portal.ts`. The
platform's admin pages (customers, a customer, the executor fleet, revenue)
are page Views over the `@agent-harbor/platform-contract/admin` pages, given
the admin calls through `useAdminPlatformApi`
(`pages/admin/platform-services-context.tsx`); a story gives them
`createStandInAdminPlatformApi` (`stand-ins/admin.ts`), and without the
platform submodule they show the contract's notice. The portal's platform
pages (billing and the other organization pages) are page Views over page
ViewModels handed the platform-contract page's calls and the viewer's
organization, through `usePortalPlatformServices`
(`pages/portal/platform-services-context.tsx`, `stand-ins/portal-platform.ts`
in stories); a viewer in no organization sees `NoOrganization`. The hosted account
forms (sign-in, sign-up, password reset) are one page View,
`AuthFormPageView` over `createAuthFormPageVM`, over the platform's forms
behind the `@agent-harbor/platform-contract/auth` seam, given the account
calls through the auth page services (`api`, `stand-ins/auth.ts` in
stories). The hub's own sign-in pages (`/auth/password`, `/auth/passkey`)
are `PasswordSignInPageView` and `PasskeySignInPageView` over their page
ViewModels, given the hub's sign-in endpoints, WebAuthn and the page's
address through `useSignInPageServices` (`stand-ins/sign-in.ts` in the
`Pages/Sign In` stories).

### Components Needing ViewModel Extraction

Several components currently mix ViewModel logic with View rendering. These should be
refactored to extract the state management and business logic into a ViewModel that:

- Manages reactive state via SolidJS stores
- Can be instantiated with mocked services for testing
- Allows async operations to be tested with fake time

| Component       | Current Pattern             | Needed ViewModel                                                 |
| --------------- | --------------------------- | ---------------------------------------------------------------- |
| `SessionCard`   | Props + 3 context providers | `SessionCardVM` — activity row computation, status display logic |
| `AgentActivity` | Inline computed values      | `AgentActivityVM` — row formatting, overflow handling            |
| `TaskFeed`      | Context-heavy orchestration | `TaskFeedVM` — section visibility, card ordering, keyboard focus |
| `DiffViewer`    | Inline file diff logic      | `DiffViewerVM` — hunk parsing, line classification               |

### Injected Services

`[status:proposed]`: the operator's clarification of 2026-11-18. Not approved:
a human must approve it before implementation starts.

The operator, verbatim: "The logic in the ViewModels should be written to
interact with async or sync dependency injected services. In the production
code, we inject the real services. In unit tests we can inject mocks. In
headless integration tests, we typically inject real services, but we may mock
downstream components such as the LLM provider. In StoryBook, we inject
stand-in services that provide the necessary data for the UI to behave
realistically as it would in the real product. We never have any other
StoryBook-specific code besides the setup and the data services implementation
(which typically have a single implementation that's parametric with regard to
the displayed data or the prescribed behavior, so it can be tuned for each
story)." And: "In general, the StoryBook pages should always aim to support
every possible user interaction by developing sufficiently advanced stand-in
services."

#### WTA-AREQ10: A ViewModel gets its services by injection, and only Storybook's setup and stand-in services are Storybook-specific

☐ Proposed (operator, 2026-11-18).

A ViewModel's logic calls sync or async services it is given and nothing else.
The same ViewModel and View run in four contexts, which differ only in the
services injected:

- _Production:_ the real services.
- _Unit tests:_ mocks.
- _Headless integration tests:_ the real services, as a rule; a downstream
  component outside the WebUI, such as the LLM provider, may be mocked, as
  [Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md)
  § Mocking Third-Party External Services prescribes.
- _Storybook:_ stand-in services that supply the data and behaviour the UI
  needs to act as it does in the product.

Storybook contains no code of its own besides its setup (configuration,
providers, the story declarations) and the stand-in services. A page or
component has one stand-in implementation of its services, parametric in the
data it shows and the behaviour it prescribes (latency, a failure, a stream of
events), and each story tunes it with parameters. A story never hand-writes a
ViewModel object, a layout or a variant of a component.

- _Rationale:_ the operator's clarification above. A story that supplies its
  own ViewModel state or layout is a second implementation of the UI, the drift
  WTA-AREQ3 to WTA-AREQ7 exist to prevent.
- _Design:_ the stand-ins live in one place, `webui/app/src/stand-ins/`, one
  module per service domain (the task details page, the dashboard, the home
  API, the sidebar, the changes sidebar, the workspace index, workspaces,
  inbox, search, the LLM traffic scenarios, the platform capabilities); its
  `index.ts` names them and `standInServices` puts a page's bundle under the
  selected network profile (WTA-AREQ12). A page story frames its page with
  `stories/app-page-frame.tsx` (`AppPageFrame`): the shell's View,
  `AppShellView` (`components/layout/AppShell.tsx`), over the stand-in
  workspace switcher, search, inbox, sidebar and executor summary (the one
  service the bar's executor button and the sidebar's fleet pulse both
  read, `stand-ins/executors.ts`), the very frame `AppShell` gives the live
  routes over the live ones. The page-stories smoke test
  (`stories/__tests__/page-stories-smoke.test.tsx`) fails a page story that
  makes any request (fetch, EventSource or WebSocket), frame included. The bar stories (`Shell/Top bar`) are the task details and
  home pages in one state of their bars, not bars assembled by the story. For a page, the stand-in is the
  page's module (WTA-AREQ3, WTA-AREQ5; `stand-ins/task-details.ts`,
  `stand-ins/dashboard.ts`), its parameters the page fixture. Recorded and
  synthetic data stay in `webui/app/src/stories/fixtures/`. No route or entry
  reaches a stand-in (`webui/app/src/architecture/stand-in-imports.test.ts`). For a component with a ViewModel, the story builds the production
  ViewModel over the component's stand-in services. The component stories that
  pass a ViewModel literal as `args.vm` (§ Writing Storybook Stories) predate
  this requirement and migrate to it.
- _Observed:_ for pages, `webui/app/src/architecture/page-architecture.test.ts`
  (WTA-AREQ6 rule 3: a page story renders the production page View and defines
  no component of its own) and the parity tests of WTA-AREQ7. Component
  stories: the same test's rule 6 (`checkComponentStory` in
  `page-architecture-rules.ts`) flags a story file that hand-writes a
  ViewModel (an object literal typed, cast or `satisfies` as a `*VM` /
  `*ViewModel`, or a `vm` argument or prop given an object literal) or that
  takes its data from neither a stand-in module (`stand-ins/`, or the story
  frame over them) nor a production ViewModel factory (`create…VM`,
  `build…VM`). A presentational component (its props its whole interface,
  no ViewModel or service behind it: an icon, a tooltip, a toast, a chip;
  `PRESENTATIONAL_COMPONENTS`) passes its props. The files that break it
  today are the allowlist's `componentStory` entry, which only shrinks; a
  file leaves it by building over the stand-ins, or is dropped when a page
  story already shows its states (`Sign In/Password` became `Pages/Sign In`
  states, `Onboarding/OnboardingThemeStep` became `Pages/Welcome`, and the progress
  viewer's story became the `Pages/TaskDetails` stories Pie Popup and Pie
  Popup Sessions).

#### WTA-AREQ11: Every interaction on a story works as it does in the product

☐ Proposed (operator, 2026-11-18).

Every control of a page or component shown in Storybook works there. Its
stand-in services implement every operation its ViewModel calls, and keep
state wherever the product keeps it (approving an item changes what later
reads return), so a click or an edit behaves as it would in the product.

- _Rationale:_ the operator: "the StoryBook pages should always aim to support
  every possible user interaction by developing sufficiently advanced stand-in
  services." The operator designs and reviews pages in Storybook (§
  Operator-Reviewable Storybook); a control that does nothing there cannot be
  reviewed.
- _Design:_ a stand-in that rejects an operation as not provided is a defect to
  fix by implementing the operation, not an accepted gap. The rejection that
  `stand-ins/task-details.ts` raises for an unanswered call
  ("is not provided by this fixture") stays as the detector that makes such a
  defect loud.
  ☐ Amended (operator, 2026-11-19): "More of the stand-in services should be
  developed, so StoryBook can simulate every single interaction the user can
  perform with the interface without ever injecting hard-coded content into the
  production views or viewmodels." Production Views and ViewModels contain no
  demo or sample content (no fixture text, no sample AREQs, no placeholder
  branch names); everything a story shows comes from its stand-ins. The
  interactions this covers on the home and task-details pages include, at
  least: search completion, sub-tree collapse in the sidebar, the progress
  popup's copy, answering a question (a feedback request; success and
  failure), paging many questions, the full-screen view, the model dialog,
  the halts and changes counts, the filters of each section, the inbox's Next
  in inbox and Alt+[, every status-bar hint as a button,
  a comment on a selection and an inline AREQ edit
  ([WebUI-PRD.md → Home](WebUI-PRD.md#home-the-conversation-page),
  [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) TDP-AREQ18 to
  TDP-AREQ25, [Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md)
  RS-AREQ18 to RS-AREQ20).

- _Observed:_ today only on load:
  `webui/app/src/stand-ins/__tests__/task-details.test.tsx`
  (`wta_areq5_nothing_reaches_the_network_and_no_unprovided_call_is_made`)
  fails when the page's first render reaches an unprovided call. Not yet
  checked for interactions.

#### WTA-AREQ12: Stand-in services simulate network conditions, and pages are measured for how quickly they populate

☐ Proposed (operator, 2026-11-18).

The operator, verbatim: "The feature I'd like to have is the ability to
simulate various latencies and bandwidth to measure how quickly the page will
be populated with data. This may inform the design of the client-server
protocols that the production code should aim to implement. Ideally, we would
build something that provides useful data for agents as well (e.g. something
that would measure when the various elements of the page get fully populated
with data). Using placeholder content, designing the client-server protocols
with appropriate batching, loading only what's necessary to load for the
initial screen and then backfilling, are all appropriate techniques (among
others) to improve the user experience and they can be implemented and
measured while still prototyping the UI." And: "Some services can be designed
to stream their responses. Both frameworks should support this."

Perceived performance is designed and measured while the UI is prototyped,
not after the production protocol exists. Four parts make that possible:

1. _Network conditions on the preview surface._ The stand-in services of
   WTA-AREQ10 run under a selectable network profile: a latency, a bandwidth
   and, optionally, a jitter and a failure rate. The profile is chosen
   globally in Storybook (the toolbar's "Network" item; the default, Instant,
   adds no delay). A story, or its meta, may declare a default profile
   (`parameters: { network: { default: 'slow-3g' } }`): on arrival at the
   story the toolbar shows that profile and the story runs under it; the
   toolbar can then switch to another profile for the current viewing; and
   navigating to another story applies that story's own default (a story
   that declares none runs under the operator's last choice made on such a
   story). A story's default never locks the toolbar, which is why it is a
   parameter and not Storybook's story-level `globals`, which do. A profile
   named in the URL (`&globals=network:4g`, as the harness opens stories) is
   an explicit choice that the first story's default does not replace. A
   single wrapper around the injected services applies the profile uniformly:
   every asynchronous operation waits the latency, plus jitter, plus the size
   of its result over the bandwidth, and fails at the failure rate.
   Synchronous operations and reactive accessors pass through unchanged. No
   stand-in implements delays of its own.
2. _Streaming operations._ A service operation may return a stream (an async
   iterable of increments, or a subscription delivering chunks), not only a
   single value. A ViewModel renders progressively from a stream: each chunk
   shows as it arrives. The wrapper simulates streaming too: the first chunk
   waits the latency, each later chunk the time its size takes over the
   bandwidth, and cancelling the stream (the iterator's `return()`, or an
   abort) reaches the stand-in. Stand-ins turn fixture arrays into streams
   with a helper that sets the chunk size.
3. _Readiness marks._ A page or component records a mark the first time each
   of its elements shows real data: `ready:<name>:first` when the first
   content of the element appears (a stream's first chunk, the first rows of
   a backfilled list) and `ready:<name>` when the element is complete. The
   marks are browser `performance` marks, recorded once per page load,
   harmless in production and absent outside a browser. The ViewModel, which
   knows when its data has arrived, records them.
4. _A measurement harness for agents._ A script loads chosen stories under
   chosen profiles and reports, as machine-readable JSON, the time from
   navigation to each mark (first content and complete), and the first and
   last of them. An agent compares designs by these numbers rather than by
   eye.

The numbers inform the client-server protocol the production code aims to
implement. Among the techniques to evaluate are placeholder content, batching
requests, loading only what the initial screen needs and backfilling the
rest, and streaming responses; each can be built into the stand-ins and the
ViewModel and measured before the server side exists.

- _Rationale:_ the operator's words above. A page judged only under the
  instant responses of a stand-in hides the waterfalls and oversized payloads
  that the product will meet on a real network.
- _Design:_ the profiles and the wrapper (`withNetwork`, `streamOf`) are in
  `webui/app/src/stand-ins/network.ts`, with the precedence of a
  story's default over the toolbar (`createNetworkSelection`); the toolbar
  item and the decorator that applies it and publishes the selected profile
  to the wrapper in
  `webui/app/.storybook/preview.tsx`; the marks (`markFirst`, `markReady`,
  `readinessReport`) in `webui/shared/src/lib/readiness.ts`; the harness in
  `webui/app/scripts/measure-story-readiness.ts`, run with
  `just webui-measure-readiness`.
- _Observed:_ unit tests of the wrapper and of the marks. No page records
  marks yet, so the harness reports none.

#### WTA-AREQ13: The stand-ins of the GUI, TUI and LLM views replay real recordings

☐ Proposed (operator, 2026-11-19).

The stand-in services behind the task-details page's three center views (GUI,
TUI and LLM,
[WebUI-Task-Details-Page.md → TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons))
serve real recorded data, not hand-written fixtures: an AHR recording of a
session ([ah-agent-record.md](ah-agent-record.md)) for the GUI feed and the
TUI terminal, and the LLM proxy's traffic capture of the same run
([LLM-Request-Capture.md](LLM-Request-Capture.md)) for LLM. The data is
produced by running the repository's scenario files (`tests/scenarios/`)
through the real recorder and proxy, and is not committed: it is generated
from the scenario files and cached locally (the later amendment below), and
regenerating it is one recipe (`just record-webui-fixtures <name>`), so a
change to the recorder or the capture format is followed by regenerating, not
by editing fixtures by hand. Every story of a page with the three views serves
a recording in all three. The stand-ins stay parametric (WTA-AREQ10): a story chooses
which recording to replay, and the network profile of WTA-AREQ12 applies to
the replay.

- _Rationale:_ hand-written feed, terminal and traffic fixtures drift from
  what the product receives; replaying recordings shows the views exactly as
  real sessions make them.
- _Observed:_ a test that every recording names the scenario file that
  produced it and that the stories of the three views load only such
  recordings.
- ☐ Amended (operator, 2026-11-19, later), after the default task-details
  story showed nothing in TUI and LLM: every story of a page with the
  three views serves a recording in all three, the default story included,
  so switching views in any story shows real content. The recording is
  converted to JSON by the existing CLI (`ah session-file inspect-ahr`,
  `ah agent replay --print-llm-traffic`, `ah session traffic`) when the
  fixtures are regenerated, never when a story renders, so moving between
  stories runs nothing expensive. _Observed:_ a test that renders each such
  story and finds content in GUI, TUI and LLM.
- ☐ Amended (operator, 2026-11-19, later): "sometimes a story might want to
  demonstrate a specific thing happening in a session, but then the right
  design is to create a scenario file that demonstrates the thing and to wire
  the story to use the json export. Ideally, the conversions to json won't
  have to be committed as they just duplicate what's in the scenario file. A
  local caching mechanism can ensure they are created once."
  - A story that shows a particular thing happening in a session gets its own
    scenario file under `tests/scenarios/webui-state/`. The story names the
    scenario, never hand-written events.
  - The JSON exports are not committed. A Vite plugin, shared by Storybook and
    Vitest, resolves an import of a scenario's recording. On a cache miss it
    runs the recorder pipeline once (`just record-webui-fixtures <name>`). The
    result is cached under `target/webui-recordings/`, keyed by a hash of the
    scenario file, the exporter and the versions of `ah` and the agent CLI.
    Later renders and story switches only read the cache.
  - Where the recorder's tools (`ah`, the agent CLI) are missing, the import
    fails with a message naming the recipe and the missing tool. It never
    falls back to stale or hand-written data.
  - Page stories that show a whole session have a **scenario picker**, a
    Storybook control listing the recordable scenarios (operator: "Having a
    scenario picker in some stories is also a possibility"). Choosing one
    re-renders the page from its recording. Picking one not yet recorded
    shows a loading state while it records. Stories that demonstrate one
    specific thing keep a fixed scenario.
  - _Observed:_ a test that a second resolution of the same scenario runs
    nothing, and that editing the scenario changes the cache key.

<a id="wta-areq15-the-tuis-own-views-are-captured-into-storybook-from-recorded-sessions-by-key-scripts"></a>

#### WTA-AREQ15: The TUI's own views are captured into Storybook from recorded sessions by key scripts

☐ Proposed (operator, 2026-12-05): "Is it possible to bring our Terminal
designs in StoryBook? One way for this to work is the same way we used to
bring the third-party agent views. Our own agent activity TUIs can be
powered by real third-party session driven by scenarios served by the LLM
proxy. We'll get the terminal output from them and visualize it in
StoryBook. The existing scenarios that showcase all possible event types are
well suited for this. We can add a theme selector for the terminal pallete
as well." The operator chose recorded key scripts over a live terminal, and
both kinds of theme (our TUI themes and the terminal's palette).

- **Source.** A TUI story names a scenario, as the WTA-AREQ13 stories do. Its
  session is the scenario's recording: the same run of the real agent
  against the scenario's mock LLM, through the proxy and `ah agent record`.
  The recording's `.ahr` file is kept in its cache directory, so capturing
  the TUI records nothing again.
- **Capture.** The real `ah` replays the `.ahr` in its viewer, in a PTY of a
  fixed size (120×36 by default, a story may set its own), in the Agent
  Activity UI, with the theme the capture names
  ([TUI-Color-Theme.md → TCT-AREQ1](TUI-Color-Theme.md#tct-areq1-themes-are-chosen-by-name-or-by-file)).
  The replay opens at the recording's end, with a fixed clock (the
  recording's end time) and with animations frozen, so a capture is
  deterministic.
- **Key scripts.** A story's states are the steps of a key script, data
  beside the stories (`webui/app/src/stories/tui/scripts/<name>.json`): each
  step has a name, the keys it sends, and the text its screen must contain.
  A capture whose screen lacks a step's expected text fails with the step
  and the screen, so a script cannot silently capture the wrong card. The
  default script captures `rest` (the recording's end as the viewer opens
  it: the default style, every card closed, no key sent), `open-one` (a
  tool card with a body opened: a file read or written, or a command's
  output), `full` (the Full style) and `top` (scrolled to the first card).
  A step whose path to its card differs by recording names the keys and
  the expected text per scenario in `keysFor` and `expectFor`
  (`{"<scenario>":…}`, the recording's directory name), which replace its
  `keys` and `expect` for that recording.
- **What is kept.** Each step's screen as ANSI text (one row per line, SGR
  colours and attributes, no cursor motion) and as plain text. The cache key
  adds to WTA-AREQ13's the `ah` binary, the key script and the theme files,
  so a TUI change, a script change or a theme change captures again; as in
  WTA-AREQ13, nothing falls back to stale data.
- **Stories.** `TUI/Agent Activity` renders each step's ANSI screen in
  xterm.js at the capture's size. Two toolbar pickers:
  - **TUI theme**: catppuccin-mocha, solarized-dark, solarized-light,
    high-contrast, terminal-dark, terminal-light (one capture each, made on
    first use);
  - **Terminal palette**: the xterm.js palette the screen is drawn with
    (Catppuccin Mocha and Latte, Solarized dark and light, xterm's default).
    It changes only what the TUI paints with ANSI colours: the `terminal`
    captures as a whole, and nothing of an RGB theme. The same picker
    applies to the third-party agent terminals of the TUI view
    (WTA-AREQ13).
- **Scenarios.** The default is the session-format parity scenarios that
  show every event type (`claude_code_all_events`, `codex_all_events`), with
  the scenario picker of WTA-AREQ13 for the others.
- **Where it runs.** Capturing needs an `ah` that contains the TUI under
  review: the installed one, or the one `AH` names (a worktree's build). The
  capture never builds `ah` itself.
- **Interface.** `scripts/capture-tui-stories.sh --ahr <session.ahr> --theme
<name|file> --script <script.json> --out <capture.json>` (also `just
capture-tui-stories …`; env `AH`). It runs the test `tui_capture` of
  `tests/e2e-tests/acp-client-runs-scenario`, which replays the recording
  with `ah agent replay --viewer --ui activity --frozen --theme <name>` in a
  PTY with an empty configuration directory. The key script is
  `{"size":{"cols":120,"rows":36},"steps":[{"name":"rest","keys":[],
"keysFor":{"<scenario>":[…]},"expect":"<regex>","expectFor":{"<scenario>":"<regex>"}}]}`,
  the keys named `Enter`, `Escape`, `Space`, `Tab`,
  `BackTab`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`,
  `PageDown`, `F1`–`F12`, `C-<char>`, `A-<char>` and `text:<literal>`. The
  capture starts once the viewer has drawn a screen with text (a fresh `ah`
  home is migrated first, up to 3 minutes on a loaded host); after each key
  it waits for the screen to change (up to 3 s; a key that changes nothing
  settles then), and then until no output came for 300 ms.
  The capture is `{"theme","ui":"activity","cols","rows","ah":"<ah
--version>","script":"<sha256 of the script file>","steps":[{"name",
"keys","ansi","text"}]}`, `ansi` the screen's rows joined by `\n` with SGR
  sequences only (each change sets every attribute from defaults; a row
  that sets any ends in a reset) and `text` the same rows as plain text,
  trailing spaces removed. The recording script keeps each recording's
  `.ahr` as `session.ahr` in its output directory. Its scratch
  (`FIXTURE_SCRATCH`) holds the agents' workspaces, whose paths the agents
  print on their screens, so the TUI stories' recordings are made in a
  scratch that names no user (`/run/user/<uid>/…`, not a home directory).
- **Card style and parity.** `--card-style bands|outlined` captures in either
  card style of
  [Agent-Activity-TUI-PRD.md → AAT-AREQ3](Agent-Activity-TUI-PRD.md#aat-areq3-two-card-styles-the-same-information)
  (default `bands`; the capture records it as `cardStyle`), so the stories
  offer a card style picker beside the theme pickers.
  `--parity <report.json>` runs the information-parity proof of AAT-AREQ4 on the
  recording and writes its per-fact report (`facts`: kind, text, `native`,
  `ours`, `omitted`; and the counts), which the stories show beside the
  captures.
- _Observed:_ a test that a second resolution of the same capture runs
  nothing; that editing the key script, the theme file or naming another `ah`
  changes the key; that a step whose expected text is missing fails the
  capture naming the step; and a story smoke test that renders every step of
  the default script in each TUI theme.

#### WTA-AREQ16: Terminal sessions play back over time, one story per scenario, with a UI picker

☐ Proposed (operator, 2026-12-07): "I would prefer something that also
shows me how the session evolves over time. An asciinema recording would be
good. [...] we can add one more picker here allowing me to choose between
native TUI of each third-party agent (in interactive and non-interactive
modes) and the agent harbor TUI. One story per scenario file perhaps." And:
"You can cover all of the third-party agents that we support and can drive
throught the proxy. You also need to demonstrate close to parity in terms of
what is being displayed in the agent harbor TUI when instantiated to drive
the different third-party agents."

- **Stories.** `TUI/Sessions/<agent>/<scenario>`: one story per recordable
  scenario file (WTA-AREQ13's list), for every third-party agent the
  recorder can drive through the LLM proxy. A scenario that is not recorded
  yet still has its story, which names the recipe that records it.
- **UI picker** (toolbar, `tuiUi`):
  - `native` — the agent's own TUI in interactive mode: the recording's
    `terminal.cast`;
  - `native-print` — the agent's non-interactive mode (`claude --print`,
    `codex exec`, and each agent's equivalent): a recording of the same
    scenario with the agent launched non-interactively;
  - `ah-activity` and `ah-native` — the Agent Harbor TUI replaying the
    recording in real time (`ah agent replay --viewer --ui activity|native`
    in a PTY, WTA-AREQ15's capture without `--frozen`), with the key
    script's keys sent at their times, written as an asciicast v2.
    The TUI theme, card style and terminal palette pickers of WTA-AREQ15 apply
    to the Agent Harbor casts; the palette also to the native ones.
- **Native casts.** The `native` cast of an agent is its own TUI recorded
  in real time at 120x40: `scripts/record-native-casts.sh` runs the
  scenario through the native-TUI runner (the test `native_cast`) under
  `ah agent record`, types the scenario's inputs at their times, lets each
  turn end and quits the agent; `scripts/ahr-to-asciicast.py` then writes
  every PTY chunk at its own timestamp, with nothing merged, dropped or
  compressed, so spinners and animations play as drawn. A second cast,
  `<agent>-idle.cast`, holds the idle TUI and then the first input typed a
  key at a time, not submitted. With `--storybook` the script writes both
  gzipped into `webui/app/src/stories/tui/native-casts/`, the casts the
  stories play, and refuses a cast over the 1 MB limit on added files.
  - The scenario is the agent's `<agent>_all_events`, else one it already
    runs: `e2e/file_edits.yaml` for MiniMax Code and Antigravity.
  - Crush has no adapter and no runner support: the direct PTY driver
    `scripts/native-cast-crush.py` records it, with
    `e2e/crush_native_tui.yaml` naming Crush's own tools (`view`, `bash`,
    `write`, `edit`). Its small model, which writes the session title, is
    pointed at a second proxy (`e2e/crush_title.yaml`), so the title
    request never takes a scripted turn.
  - Only the scenario proxy answers: placeholder keys, a scratch HOME and
    workspace, the provider and enclosing-session variables unset. No
    provider account is used, and a cast holds no home path, user or host
    name, or key.
- **Player.** Plays the cast at its recorded pace: play/pause, a scrubber,
  speed (0.5×–8×), idle gaps capped at 2 s, a mark on the scrubber for each
  key-script step and each session event, and the current time. Seeking
  draws the screen as it was at that time. The screen is xterm.js at the
  cast's size.
- **Readable back.** `scripts/cast-frames.mjs <cast> --at <t,...> | --every
<s> --out <dir>` renders a cast at given times to PNG and to screen text,
  so a review (human or agent) can study layouts and animation frame by
  frame.
- **Parity across agents.** For every agent and scenario, the information-
  parity proof of
  [Agent-Activity-TUI-PRD.md → AAT-AREQ4](Agent-Activity-TUI-PRD.md)
  runs in both directions (facts from the session events found on both
  screens; every significant line the native TUI drew found in the Agent
  Harbor TUI), and its report is shown beside the story: coverage per
  direction and the lines and facts not shown, each listed with its reason.
- **Readability.** A test computes the contrast of every drawn cell of every
  Agent Harbor cast (each TUI theme × card style, the `terminal` themes
  under each terminal palette) and fails below WCAG 4.5:1 for body text and
  3:1 for secondary text.
- _Observed:_ a story per recordable scenario; seeking to a time draws the
  same screen as playing up to it; the parity report and the contrast test
  for each agent.

## Storybook Testing Layer

### Purpose

Storybook provides a middle ground between unit tests and E2E tests: visual verification
of component rendering from known ViewModel state, without requiring a running backend,
SSE connections, or browser navigation. This is the WebUI equivalent of the TUI's golden
snapshot tests.

Each Storybook story:

1. Builds the production ViewModel over stand-in services, tuned by the
   story's parameters (WTA-AREQ10)
2. Renders the View component in isolation
3. Produces a deterministic visual output that can be snapshot-tested

### Existing Storybook Infrastructure

The project already has Storybook configured:

- **Framework**: `storybook-solidjs-vite` (SolidJS + Vite integration)
- **Addons**: docs, a11y, storysource, designs
- **Config**: `app/.storybook/main.ts`, `app/.storybook/preview.ts`
- **Deployment**: Cloudflare Pages

Two story files exist as reference implementations:

- `components/common/Icon/Icon.stories.tsx` — 6 icon variants
- `components/task-feed/session/SessionCard.stories.tsx` — 17 session state variants

### Writing Storybook Stories

Stories should be written for the **View** layer, not the Connected wrapper.
The example below, a ViewModel literal passed as props, is the older form;
WTA-AREQ10 supersedes it, and a new story builds the production ViewModel over
stand-in services instead:

```typescript
// Example: SessionCard with 3 activity rows (active state)
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SessionCardView } from './SessionCardView';
import type { SessionCardVM } from '@agent-harbor/webui-shared/viewmodel/session-card-vm';

export default {
  title: 'Components/SessionCard',
  component: SessionCardView,
} satisfies Meta<typeof SessionCardView>;

type Story = StoryObj<typeof SessionCardView>;

export const ActiveWithThreeActivityRows: Story = {
  args: {
    vm: {
      status: 'running',
      prompt: 'Implement OAuth2 authentication',
      branch: 'feature/auth',
      activityRows: [
        { type: 'thinking', text: 'Analyzing auth patterns' },
        { type: 'tool', text: 'grep: Found 5 endpoints' },
        { type: 'file_edit', text: 'src/auth/oauth2.ts (+25 -3)' },
      ],
      isFocused: false,
    },
  },
};
```

### Story Coverage Goals

Each component that has visual output should have stories covering:

1. **All states** — Every status/variant the component can display (e.g., running, queued, paused, completed, failed, cancelled, stopping, provisioning for SessionCard)
2. **Edge cases** — Empty data, overflow text, maximum content, zero-length arrays
3. **Activity variants** — Different combinations of thinking, tool, file edit rows
4. **Focus states** — Focused vs unfocused (keyboard navigation highlight)
5. **Responsive** — Narrow vs wide container widths where layout changes

### Priority Components for Stories

Listed in order of visual complexity and user-facing importance:

| Priority | Component       | Story Count (est.) | Notes                                            |
| -------- | --------------- | ------------------ | ------------------------------------------------ |
| P0       | `SessionCard`   | 17 (exists)        | Expand with ViewModel-based variants             |
| P0       | `DraftTaskCard` | ~10                | All draft states, validation errors, save status |
| P0       | `AgentActivity` | ~8                 | Row types, overflow, empty state                 |
| P1       | `TaskFeed`      | ~6                 | Empty, single session, multiple sections         |
| P1       | `DiffViewer`    | ~5                 | Single file, multi-file, large diffs             |
| P1       | `Toast`         | ~4                 | Error, success, info, queue overflow             |
| P2       | `Navbar`        | ~3                 | Default, with breadcrumbs, collapsed             |
| P2       | `Footer`        | ~2                 | Default, expanded status                         |

### Snapshot Testing with Storybook

Visual snapshots capture the rendered output of each story and detect unintended changes:

```bash
# Run Storybook visual snapshot tests
just webui-test-storybook
```

**How it works**:

1. Storybook renders each story in headless Chromium
2. A snapshot runner (e.g., `@storybook/test-runner` or Chromatic) captures screenshots
3. Subsequent runs compare against stored baselines
4. Differences are flagged as test failures requiring review

**When to update snapshots**:

- After intentional visual changes (new styles, layout adjustments)
- After theme updates
- Run `just webui-test-storybook --update` to accept new baselines

### Transitioning Existing Stories

The existing `SessionCard.stories.tsx` wraps stories in context providers (`SessionProvider`,
`DraftProvider`, `FocusProvider`). This works but couples stories to runtime context
that may trigger SSE subscriptions or other side effects.

The migration path:

1. Extract the ViewModel logic into a dedicated ViewModel class/module with reactive stores
2. Create a View component that binds to the ViewModel's reactive state
3. Write Storybook stories that instantiate the ViewModel over stand-in services
   parameterized by the story (WTA-AREQ10)
4. In tests, the ViewModel can be tested with fake time for async operations
5. E2E tests exercise the full stack with real services

### Operator-Reviewable Storybook

`[status:proposed]`: drafted from the operator's request of 2026-11-05 (see
the operator requests ledger, R13 and R21). Not approved: a human must approve
it before the milestone's implementation starts.

The operator designs and reviews pages in Storybook. A Storybook that only
runs on a developer's workstation cannot be reviewed from the operator's Mac,
and a story that renders but draws overlapping text passes the existing
render-and-no-console-error check. This section adds two requirements.

#### WTA-AREQ1: The operator can open the current Storybook from their Mac

A static build of the Storybook of the `agents` tip is served, read-only,
at an address the operator's Mac reaches without a VPN or a login (the home
LAN, or NetBird for hosts that carry it). Observed: a GET of
`/index.json` from the operator's Mac returns 200, and a GET of
`/served-from.json` names the commit the build came from. That file lets the
operator and an agent tell whether the page they look at is stale. The server
accepts only `GET` and `HEAD`. Deep links of the form `/?path=/story/<id>`
open a story directly.

Design:

- `scripts/storybook-serve` has two verbs. `build <out-dir>` runs
  `storybook build` for the `webui/app` project and writes
  `<out-dir>/served-from.json` with the commit hash and the build time.
  `serve <out-dir> --bind <addr> --port <n>` serves the directory with a
  static server that refuses methods other than `GET` and `HEAD`.
- The serving host is chosen for reachability, not convenience. A build host
  whose firewall passes only SSH cannot serve the operator; the build is then
  copied to a host that can (on 2026-11-05 this was the operator's own Mac,
  `m1-mini`, port 6007).
- The served build is refreshed from `agents` by running both verbs again;
  nothing refreshes it silently, and `served-from.json` is the check.
- The server is a convenience for review, not part of the product: it holds
  no secrets and reads no session data, because stories use fixtures only.

#### WTA-AREQ2: A story whose text-bearing elements overlap fails its render test

The Storybook test runner (`app/.storybook/test-runner.ts`) gains a
`postVisit` check. After a story has rendered and settled, it collects the
bounding boxes of elements that directly contain visible text and fails the
story when two boxes that are not in an ancestor relationship intersect by
more than 2 px in both axes, naming both elements and their text. A story
opts out with the tag `allow-overlap` and a comment giving the reason (for
example a deliberate tooltip). Observed: the Pages task details story fails
today, because the top bar's status chips overlap the breadcrumb text, and
passes once the header is fixed (TDP-AREQ9 in WebUI-Task-Details-Page.md owns
the page change; this requirement owns the generic check that finds it).

Design: the check runs in the page through `page.evaluate`, so it needs no
screenshots and no baselines. Elements with `overflow: hidden` ancestors are
clipped to the ancestor's box before comparison, and zero-size and
`visibility: hidden` elements are ignored. The result is deterministic at a
fixed viewport (1280x800, set by the runner).

### Page Views and ViewModels

`[status:proposed]`: drafted from the operator's decision of 2026-11-05 (ledger
row R27). Not approved: a human must approve it before implementation starts.

The operator, verbatim: "I just examined the Story Book designs and they look
much better than the production page. A lot of the things I requested are
already done better there. Both the dashboard and the task details page look
better. This begs the question how this discrepancy is even possible when our
architecture calls for reusing ViewModels and Views between the production code
and the StoryBook. StoryBook is supposed to mock only services used by the
ViewModels."

The rule above is stated for components. It was never applied to pages, so the
Storybook page stories (`stories/Pages.stories.tsx`, 3,065 lines) compose
their own layouts (`AppPageLayout`, `TaskFeedContent`, `TaskDetailsContent`,
`TaskDetailsBreadcrumbs`) from leaf components and fixture props, and the
routes (`routes/(app)/tasks/[id].tsx`, 3,384 lines; `routes/(app)/index.tsx`)
build a different layout and call `apiClient`, stores and SSE directly. The
two drifted apart, and the story, which the operator reviews, is the better
design. These requirements make that drift impossible.

#### WTA-AREQ3: A page is a View driven by a page ViewModel

☐ Planned.

Every page has one `<Page>PageView` component and one `<Page>PageVM`. The View
renders only from the ViewModel and from child components; the ViewModel holds
the page's state and actions and reaches the world only through its services.

- _Rationale:_ the operator's decision above: production and Storybook reuse
  Views and ViewModels.
- _Design:_ per page, under `webui/app/src/pages/<page>/`:
  `<Page>PageView.tsx` (props `{ vm }`; imports components, VM types and
  `@solidjs/router`'s `A` only), `<page>-page-vm.ts` (constructed with
  `<Page>Services` and the route parameters; reactive accessors and actions;
  no DOM, no `fetch`, no `EventSource`, no `WebSocket`, no `apiClient`),
  `services.ts` (the `<Page>Services` interface, split by concern: sessions,
  timeline, files, terminal, events, inbox, session list, preferences,
  navigation), `live-services.ts` (the implementation over `apiClient`, the
  SSE manager and the router) and `mock-services.ts` (a fake implementation
  over fixtures, with an injectable clock). A page ViewModel composes the
  existing component ViewModels and may own sub-ViewModels (header, sidebar,
  center, files) so that no single file grows past what a reviewer can read.
- _Observed:_ the checks of WTA-AREQ6 and the parity test of WTA-AREQ7.

#### WTA-AREQ4: A route only wires services into the ViewModel

☐ Planned.

A route module reads its route parameters, builds the live services, constructs
the page ViewModel and renders the page View. Nothing else.

- _Rationale:_ a route that builds layout or calls services is a second
  implementation of the page.
- _Design:_ a route's default export is, in effect,
  `() => <XPageView vm={new XPageVM(useXServices(), params)} />`. The services
  come from a `PageServicesProvider` context whose default value is the live
  implementation, so a test or a story supplies the mock by wrapping the same
  route component or View in the provider. The route module does not import
  `apiClient`, `lib/api`, `state/*`, `fetch` or any component other than the
  page View.
- _Observed:_ the route check of WTA-AREQ6.

#### WTA-AREQ5: A page story renders the production View and ViewModel with mocked services

☐ Planned.

A story under `Pages/` renders `<XPageView>` with `<XPageVM>` built over
`mock-services.ts`. It defines no page or layout component of its own.
Storybook mocks only the services the ViewModel uses.

- _Rationale:_ the operator: "StoryBook is supposed to mock only services used
  by the ViewModels."
- _Design:_ a story variant (manager popup open, narrow viewport, left sidebar
  collapsed, ...) is a fixture and an initial ViewModel state passed to the
  mock services and the ViewModel, never a different arrangement of
  components. The existing page stories are migrated by moving their layout
  into the View and keeping only the fixtures in the story.
- _Observed:_ the story check of WTA-AREQ6 and the parity test of WTA-AREQ7.

#### WTA-AREQ6: An enforcement check fails on a route or a story that diverges

✓ Implemented (`webui/app/src/architecture/page-architecture.test.ts`, with
its rules in `page-architecture-rules.ts` and the allowlist in
`page-architecture-allowlist.json`; a fourth rule checks page ViewModels, and
`stand-in-imports.test.ts` checks that no route reaches a stand-in, WTA-AREQ10).

A check in the unit-test suite fails when a route builds layout or reaches
services, when a page View reaches services, or when a page story defines its
own page or layout components.

- _Rationale:_ the discrepancy went unnoticed because nothing checked it.
- _Design:_ `webui/app/src/architecture/page-architecture.test.ts` parses
  `routes/**/*.tsx`, `pages/**/*View.tsx` and `stories/**/*.stories.tsx` with
  the TypeScript compiler API (already a dependency; no new tool) and applies
  three rules. (1) A route module imports no `apiClient`, `lib/api`, `state/*`
  and uses no `fetch`, `EventSource` or `WebSocket`, and its default export's
  JSX is one `*PageView` element. (2) A `pages/**/*View.tsx` imports no
  services, `apiClient`, `lib/api`, `state/*` and uses no `fetch`,
  `EventSource` or `WebSocket`. (3) A story whose title starts with `Pages/`
  imports a `*PageView` from `pages/` and declares no module-level function or
  arrow component that returns JSX, except a `render` that only wraps the page
  View in providers. (4) A page ViewModel imports no service module and
  calls no router hook. (5) No story of any title declares a layout component
  (one that draws a landmark, or is named `*Layout`, `*Shell` or `*Page`) or
  assembles the app's frame or bars (`AppFrame`, `AppShell`, `Navbar`,
  `PageTopBar`, `PageStatusBar`) itself; it frames a page with the story
  frame (`stories/app-page-frame.tsx`) or a page View. The rules ship with an allowlist of the files that
  violate them today (55 page routes and 8 page stories on 2026-11-05, the
  task details page and the dashboard among them; 50 routes and 6 page
  stories on 2026-11-24, no page View or ViewModel; empty since 2026-11-24:
  every route renders a page View and every page story a production page
  View); a second test fails when the allowlist grows or names a file that
  no longer violates, so it only shrinks, and with it empty any new
  violation fails. A new page starts as a page View over a page ViewModel. A deliberately violating fixture proves
  each rule can fail.
- _Observed:_ the test itself, including one failing fixture per rule.

#### WTA-AREQ7: A parity test renders the same View from the route and from the story

☐ Planned.

For each page, one test renders the route and the page story against the same
mock services and asserts that their DOM structure is equal.

- _Rationale:_ equal structure is the observable meaning of "the same View".
- _Design:_ `webui/app/src/pages/__tests__/<page>-parity.test.tsx` renders (a)
  the route component inside `PageServicesProvider` with the mock services and
  (b) the page story (via `composeStories`) with the same mock, awaits the
  ViewModel to settle on the fake clock, and reduces each DOM to a structural
  signature: the tree of tag, `role`, `aria-label`, `data-testid` and
  `aria-hidden`/`inert`, without text, class or style. The signatures must be
  equal; the failure prints the first differing path. Views therefore carry
  `data-testid` on every region (header, header slot, sidebar, center,
  files).
- _Observed:_ the test, and a negative control that mutates one region and is
  expected to differ.

#### WTA-AREQ8: The task details page is extracted as a View and a ViewModel, adopting the story design

☐ Planned.

`TaskDetailsPageView` and `TaskDetailsPageVM` exist; the route and the page
stories use them; the story-local task details layouts are deleted.

- _Rationale:_ the operator prefers the story design, and the TDP requirements
  of [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) must be built
  once, in the shared View.
- _Design:_ the target is the `Pages.stories.tsx` `TaskDetailsPage`
  composition, moved into `TaskDetailsPageView` (header row, left sidebar,
  center, right files panel, footer). Sub-ViewModels: `TaskDetailsHeaderVM`
  (breadcrumbs, live agents, priority, search, menu; the health chips and the
  inbox moved to the Instructions Card and the status bar on 2026-11-18/19), `TaskDetailsSidebarVM` (session list store, focus from the route,
  history query), `TaskDetailsCenterVM` (activity and terminal views, the
  instructions card, the strip, warm items), `TaskDetailsFilesVM` (diff,
  files, context files). Services: `sessions`, `timeline`, `files`, `terminal`
  (the bridge, its grid and its link-span source; owned by the terminal work),
  `events` (SSE), `inbox`, `sessionList` (the app-wide store), `preferences`,
  `navigation`. The live wiring now in the route (resources, effects,
  handlers) moves into the ViewModels and `live-services.ts` in slices, each
  slice keeping the existing route tests green. The review sidebar plugs into
  the files panel slot of the View; the terminal link providers plug into the
  `terminal` service.
- _Observed:_ the parity test for the page, the existing route tests running
  against the ViewModel, and the removal of the page's entries from the
  WTA-AREQ6 allowlist.

#### WTA-AREQ9: The dashboard is extracted the same way

☐ Planned.

`DashboardPageView` and `DashboardPageVM` exist and are shared by the route and
the stories.

- _Design:_ as WTA-AREQ8, from the `Pages.stories.tsx` `DashboardPage`
  composition; the dashboard's session data (the sessions endpoint and its
  view model) stays with the terminal work and enters through the `sessions`
  service. What the code looks like today, which the design starts from:
  - There are three route modules for one page: `routes/(app)/index.csr.tsx`
    (promoted to `index.tsx` by `scripts/build-csr.sh`, data fetched on the
    client), `index.tsx` and `index.ssr.tsx` (the SSR variant, with the tenant
    resolution seam of [Organizations-and-Teams.md](Organizations-and-Teams.md)).
    They differ in how the data arrives and share the page: one View and one
    ViewModel serve all three, and each route stays a thin wiring module that
    supplies its own services.
  - Production renders `TaskFeed`, which reads three app-wide contexts
    (`FocusContext`, `SessionContext`, `DraftContext`) and `useNavigate`, and
    lays out its own header, drafts, tasks and sessions sections. The story
    renders `DashboardContent` (draft cards, the filter bar, the session
    grid; removed with its story once the page existed, 2026-11-24) over mock
    props. The operator prefers the story's look, so the View
    adopts the `DashboardContent` composition and keeps the behaviour
    `TaskFeed` has that the story lacks (fleet launch notices, the tasks
    section, keyboard navigation and its announcements, the plugin inbox).
  - `DashboardServices` holds `api` (tasks, sessions, drafts, agents), `sessions`
    (every session the hub knows, owned by the terminal work), `drafts`
    (save, submit, remove, refresh), `repositoryCatalog`, `platform` and
    `router` (the tenant and project scope read from the URL). The three
    contexts stay as the live implementation behind `sessions`, `drafts` and
    the focus state for now; the ViewModel consumes the interfaces, so a story
    supplies fakes and the contexts can be rewritten later without touching
    the View.
  - Slices, each pushed on its own so it can be pinned: (1) the ViewModel owns
    what the route owns today (the reads, the scope, the plugin flags, the
    repository catalog) and the route only wires; (2) the services (the reads,
    and what the session cards reach: their event subscription and diff
    read) and a fake over a fixture, with the story unchanged so that the
    design under review does not regress; (3) the dashboard adopts the story's design through its components
    (the compact filters, the `TaskCard` look and grid for sessions, the compact
    draft box) and the story renders the View; (4) the requirements that name the dashboard are re-evaluated. The routes left the allowlist with
    slice 1; `Pages.stories.tsx` stays on it for the pages it still hand-composes.
  - Design adoption (slice 3), decided 2026-11-05 on the manager's
    instruction: "adopt the story's compact filters and the TaskCard grid for
    sessions, and keep the production draft card's repository and branch
    selectors, restyled to the story's compact look, so no feature is
    dropped. The operator said the story designs are better, but they didn't
    ask for features to go." What that means for each part:
    - _Filters:_ the story's compact pill look (an indicator, the chosen
      label, a chevron), placed between the drafts and the sessions as in the
      story. Each pill keeps a native `<select>` inside: it stays operable by
      keyboard and screen reader, it is server-rendered by the SSR route, and
      the e2e specs drive it with `selectOption`; the story's custom dropdown
      would have lost all three. The sort control ("Newest" or "Inbox order",
      Inbox-Prioritization.md) stays, which the story's filter bar lacks. The
      "Existing tasks" heading goes with the story's layout; the filters remain
      a labelled group ("Task filters").
    - _Sessions:_ the `TaskCard` look and grid. Every datum and action of the
      session card stays (the share, stop and cancel actions, the priority and
      warmth chips, the origin and host badges, the reported outcome, the
      account and rate-limit badges, the feedback badge, the change summary,
      the three fixed activity rows); fields a session has no data for (a
      milestone, a summary) are not shown rather than invented.
    - _Draft card:_ the repository and branch selectors, the Arena option and
      the model chips are kept **deliberately**; the story's simpler prompt
      box has none of them, and dropping them would remove features nobody
      asked to remove. They are restyled to the story's compact look.
- _Observed:_ the parity test for the dashboard and the allowlist shrinking.

#### WTA-AREQ14: A component no production screen reaches is deleted

☐ Planned, not built yet (operator, 2026-11-24, verbatim: "It's time to also
reduce code duplication and alternative implementations in StoryBook and end
up with consistent use of the production viewmodels and views on all pages.
Components that are not referenced in the production screens.").

Every component in `webui/app/src` and `webui/shared/src` is reached from a
production route (directly or through the modules it imports). A component
that only stories or tests import is either deleted with its stories or
promoted into a production screen; Storybook shows no component the product
does not draw.

- _Rationale:_ alternative implementations kept alive by their stories are
  how the stories drifted from the product (WTA-AREQ5, FST-B-56).
- _Design:_ a check beside `stand-in-imports.test.ts` walks the imports of
  every route the same way, lists the component modules (`*.tsx` exporting a
  component) reached only from `*.stories.tsx` or tests, and fails when the
  list grows or names a file that is now reached (an allowlist that only
  shrinks, as WTA-AREQ6's).
- _Observed:_ the check itself, with a fixture of a story-only component that
  it must flag.

## Programmable Mock Server

### Overview

The mock server provides a programmable REST API for E2E tests where each test can independently configure mock responses and state using unique tenant/project IDs for isolation.

### Key Features

- **Tenant Isolation**: Each test gets unique tenant_id/project_id
- **Request/Response Mocking**: Set up expected requests and responses
- **Stateful Resources**: Initialize sessions, drafts, etc.
- **Request Verification**: Capture and verify API calls
- **Parallel Safe**: Multiple tests run simultaneously without conflict

### Mock Control API Endpoints

```
POST   /__mock__/expect        Set up request/response expectation
POST   /__mock__/state         Initialize stateful resources
DELETE /__mock__/reset         Clear all mocks for a tenant
GET    /__mock__/requests      Retrieve captured requests
```

See [Mock-Server-Design.md](Mock-Server-Design.md) for full API documentation.

## Writing Tests

### Unit Tests (ViewModels)

**Location**: `app/src/viewmodel/__tests__/`

ViewModel tests verify state transitions without any DOM or browser. Async operations
are tested using Effect.ts TestClock for deterministic fake time:

```typescript
import { test, expect } from 'vitest';
import { ContextWindowIndicatorVM } from '../context-window-indicator-vm';

// ViewModel tests verify STATE (enums), not presentation (colors/text)

test('usage level is "low" when below 60%', () => {
  const vm = new ContextWindowIndicatorVM({
    maxTokens: 200000,
    inputTokens: 50000,
    outputTokens: 10000,
    inputCostPerToken: 0.000003,
    outputCostPerToken: 0.000015,
  });

  expect(vm.percentage).toBe(30);
  expect(vm.usageLevel).toBe('low'); // Enum, not 'green'
});

test('usage level transitions to "medium" at 60%', () => {
  const vm = new ContextWindowIndicatorVM({
    maxTokens: 100000,
    inputTokens: 50000,
    outputTokens: 10000,
    inputCostPerToken: 0.000003,
    outputCostPerToken: 0.000015,
  });

  expect(vm.percentage).toBe(60);
  expect(vm.usageLevel).toBe('medium'); // Enum, not 'yellow'
});

test('toggleExpanded flips state', () => {
  const vm = new ContextWindowIndicatorVM({
    /* ... */
  });
  expect(vm.isExpanded).toBe(false);
  vm.toggleExpanded();
  expect(vm.isExpanded).toBe(true);
});

// The View maps usageLevel → colors:
// - 'low' → text-green-600
// - 'medium' → text-yellow-600
// - 'high' → text-red-600
```

**Best Practices**:

- Instantiate ViewModels with hardcoded initial state
- Mock service dependencies to control responses and simulate failures
- Use TestClock (Effect.ts) for async operations — advance time deterministically
- Test every state transition path (each method call that changes state)
- Test computed properties and derived values
- Test edge cases: zero values, maximum values, empty arrays
- Test error paths by injecting failures through mocked services
- Keep tests fast (<1ms per test) — fake time enables this even for async code

### Unit Tests (Models & Services)

**Location**: `app/src/model/__tests__/`

Model-layer tests verify pure domain logic (data transformations, validation rules)
without any ViewModel or UI concerns.

### E2E Tests (Playwright)

**Location**: `e2e-tests/tests/`

**Example**: E2E test with mock server

```typescript
import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test('displays running sessions in task feed', async ({ page }) => {
  // ========== ARRANGE ==========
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
    },
  ]);

  // ========== ACT ==========
  await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);

  // ========== ASSERT ==========
  const sessionCard = page.locator('[data-testid="task-card"]').first();
  await expect(sessionCard).toBeVisible();
  await expect(sessionCard).toContainText('Implement user authentication');

  // ========== CLEANUP ==========
  await context.cleanup();
});
```

**Best Practices**:

- Use `MockServerClient` for all test data setup
- Create unique `TestContext` per test
- Always call `context.cleanup()` in cleanup/finally
- Use `context.getQueryParams()` to pass tenant/project IDs
- Test only browser-specific behavior (not business logic)

## Test Organization

```
webui/
├── app/src/
│   ├── components/
│   │   └── task-feed/
│   │       ├── session/
│   │       │   ├── SessionCard.tsx              # View component (binds to VM)
│   │       │   ├── SessionCard.stories.tsx      # Storybook stories (hardcoded VM state)
│   │       │   └── SessionCard.test.tsx         # Component unit tests
│   │       └── draft/
│   │           ├── DraftTaskCard.tsx             # View component (binds to VM)
│   │           ├── DraftTaskCard.stories.tsx     # Storybook stories
│   │           └── DraftTaskCard.test.tsx        # Component unit tests
│   ├── viewmodel/
│   │   ├── context-window-indicator-vm.ts       # Pure ViewModel class
│   │   ├── session-card-vm.ts                   # Pure ViewModel class
│   │   └── __tests__/
│   │       ├── context-window-indicator.test.ts  # ViewModel unit tests
│   │       └── session-card-vm.test.ts           # ViewModel unit tests
│   ├── model/
│   │   └── __tests__/
│   │       └── session.test.ts                   # Model unit tests
│   └── test/
│       ├── scenario-runner.ts                    # YAML scenario executor
│       ├── scenario-types.ts                     # Scenario type definitions
│       └── __tests__/
│           └── e2e-scenario-tests.test.ts        # Scenario-driven state tests
├── .storybook/
│   ├── main.ts                                   # Storybook config
│   └── preview.ts                                # Storybook decorators & theme
└── e2e-tests/
    ├── tests/
    │   ├── visual-regression.spec.ts             # Full-page visual regression
    │   ├── fixed-height-cards.spec.ts            # CSS-specific E2E tests
    │   ├── layout-navigation.spec.ts             # Browser navigation E2E tests
    │   └── accessibility.spec.ts                 # Accessibility E2E tests
    └── test-helpers/
        └── mock-server.ts                        # Programmable mock server client
```

## Running Tests

### Unit Tests

```bash
just webui-test-unit
```

### E2E Tests

A selected E2E run with no executed tests must exit nonzero and report that
nothing ran. Skipped tests are not verification. CI jobs that provide the SSR
app and mock control API set `AH_E2E_WEBUI_LIVE=1` so the agent-question specs
execute against that harness.

```bash
just webui-test-e2e
```

### All Tests

```bash
just webui-test
```

## Test Data Management

### Creating Test Data

**Simple Approach** (recommended):

```typescript
await context.setSessionsState([
  {
    id: 'session-1',
    status: 'running',
    prompt: 'Test task',
  },
]);
```

### Partial Session Objects

The `setSessionsState()` method accepts partial Session objects and fills in defaults:

- `id`: Auto-generated UUID if not provided
- `tenant_id`: Automatically set to context tenant
- `project_id`: Automatically set to context project
- `status`: Defaults to 'queued'
- `agent`: Defaults to `{ type: 'opencode-local', version: 'latest', count: 1 }`

## Parallel Test Execution

Tests can run in parallel using Playwright's `test.describe.parallel()`:

```typescript
test.describe.parallel('Session Management', () => {
  test('create session', async ({ page }) => {
    const context = mockServer.createTestContext('create-session');
    // Each test has isolated state
  });

  test('delete session', async ({ page }) => {
    const context = mockServer.createTestContext('delete-session');
    // Different tenant_id - no interference
  });
});
```

**How Isolation Works**:

1. Each test calls `createTestContext(testName)`
2. Unique `tenant_id` generated: `test-{testName}-{timestamp}`
3. All mock data scoped to this tenant
4. Tests can run simultaneously without conflict
5. `cleanup()` removes only this tenant's data

## Best Practices

### 1. Test Naming

```typescript
// Good: Descriptive, specific
test('displays running session with 3 activity rows', ...);

// Bad: Vague, unclear
test('test sessions', ...);
```

### 2. AAA Pattern

```typescript
test('example', async ({ page }) => {
  // ========== ARRANGE ==========
  const context = mockServer.createTestContext('example');
  await context.setSessionsState([...]);

  // ========== ACT ==========
  await page.goto('/');

  // ========== ASSERT ==========
  await expect(page.locator('.result')).toBeVisible();

  // ========== CLEANUP ==========
  await context.cleanup();
});
```

### 3. Data-Testid Selectors

```typescript
// Good: Stable, semantic
await page.locator('[data-testid="task-card"]');

// Bad: Brittle
await page.locator('.flex.rounded-lg.p-4');
```

### 4. Cleanup

```typescript
test('example', async ({ page }) => {
  const context = mockServer.createTestContext('example');
  try {
    await context.setSessionsState([...]);
    // ... test code ...
  } finally {
    await context.cleanup(); // Even if test fails
  }
});
```

## Migration from Old Tests

### Before (Global Setup)

```typescript
// global-setup.ts - pre-populates 5 sessions for ALL tests
await createSessions([...]);

// test - uses shared sessions
test('displays sessions', async ({ page }) => {
  await page.goto('/');
  // Hope the right session is there...
});
```

**Problems**: All tests share same data, can't run in parallel

### After (Isolated Contexts)

```typescript
test('displays specific session', async ({ page }) => {
  const context = mockServer.createTestContext('my-test');

  await context.setSessionsState([
    {
      id: 'specific-session',
      status: 'running',
      prompt: 'Specific test scenario',
    },
  ]);

  await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);

  await expect(page.locator('[data-testid="task-card"]')).toContainText('Specific test scenario');

  await context.cleanup();
});
```

**Benefits**: Each test sets up its own data, tests can run in parallel

## Troubleshooting

### Mock Data Not Appearing

**Solutions**:

1. Verify `context.getQueryParams()` is used in page URL
2. Check mock server logs for errors
3. Ensure `await context.setSessionsState()` completes before navigation

### Parallel Test Conflicts

**Solutions**:

1. Ensure each test calls `createTestContext()` with unique name
2. Always call `context.cleanup()` after each test
3. Don't share TestContext between tests

## What Goes Where: Decision Guide

When adding or modifying a feature, use this guide to determine which test layer to use:

| Scenario                           | Test Layer               | Example                                                    |
| ---------------------------------- | ------------------------ | ---------------------------------------------------------- |
| State transition logic             | **ViewModel unit test**  | `expect(vm.saveStatus).toBe('saved')` — enum, not text     |
| Async operations with services     | **ViewModel unit test**  | "API call failure sets `errorState` to `'network'`"        |
| State → color/text mapping         | **Storybook story**      | "SaveStatus with `status='error'` renders red text"        |
| All visual variants of a component | **Storybook stories**    | "SessionCard in each of 8 status states"                   |
| CSS layout, pixel heights          | **E2E (Playwright)**     | "Task cards have fixed 180px height"                       |
| Browser storage, navigation        | **E2E (Playwright)**     | "LocalStorage persists draft between reloads"              |
| Accessibility (real screen reader) | **E2E (Playwright)**     | "ARIA roles and keyboard focus order"                      |
| Full-page visual regression        | **E2E (Playwright)**     | "Main page layout matches baseline screenshot"             |
| SSE-driven state transitions       | **Scenario test (YAML)** | "Session status changes from queued→running via SSE event" |

**What ViewModel tests should NOT verify**:

- Display text (e.g., `"Saved"`, `"Error"`) — this is i18n-dependent, belongs in View
- CSS classes (e.g., `"text-green-600"`) — this is theme-dependent, belongs in View
- Icon characters — belongs in View

**Rule of thumb**: If the test doesn't need a browser, it shouldn't use Playwright.
ViewModel tests verify _state enum values_. View/Storybook tests verify _visual rendering_.

## References

- [Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md) - Which layer a test belongs to, and what it may mock
- [Mock Server Design](Mock-Server-Design.md) - Detailed API documentation
- [E2E Test Migration Report](E2E-Test-Migration-Report.md) - Migration analysis
- [Playwright Documentation](https://playwright.dev/docs/intro) - E2E testing framework
- [Vitest Documentation](https://vitest.dev/) - Unit testing framework
- [Storybook for SolidJS](https://storybook.js.org/docs/get-started/frameworks/solidjs) - Component story framework
- [Storybook Test Runner](https://storybook.js.org/docs/writing-tests/test-runner) - Visual snapshot testing

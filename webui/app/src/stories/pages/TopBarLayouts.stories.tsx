/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's breadcrumb layouts side by side (specs/Design-System/WebUI/
 * top-bar.md, TOP-60..TOP-63), so the operator can compare the current bar
 * with the proposed variant. The operator, 2026-11-24: "I'd like to see a
 * version where the issue counts and the areqs count are visibile right in the
 * breadcrumps for the selected workspace. We can also move the title before
 * the progress bar circle and the priority setter."
 *
 *   classic            [workspace ▾] › [pie] [priority] title …
 *   workspace-counts   [workspace · issues · AREQs ▾] › title [pie] [priority] …
 *
 * Every pane is the production page (TaskDetailsPageView or HomePageView over
 * the page stories' fake services) under a `TopBarLayoutProvider`; the
 * comparison stacks two of them, current above, variant below. Capture them
 * at 1600 and 900 px, dark and light, and with the `windowControls` global on
 * (the macOS traffic lights' safe area, TOP-57).
 */

import type { JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, waitFor, within } from 'storybook/test';

import { TopBarLayoutProvider, type TopBarLayout } from '../../contexts/TopBarLayoutContext';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';
import {
  createFakeWorkspaceSwitcher,
  EMPTY_INDEX_SUMMARY,
  LONG_NAME_WORKSPACE,
  pendingIndexSummary,
  STORY_WORKSPACES,
} from '../fixtures/workspaces';
import { standInIndexSummary } from '../fixtures/workspace-index';
import { page as homePage } from './home-page';
import { page as taskPage } from './task-details-page';
import { defaultTaskDetailsFixture } from './task-details-mock-services';

const meta = {
  title: 'Pages/Top bar layouts',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

const LAYOUT_LABEL: Record<TopBarLayout, string> = {
  classic: 'Current: [workspace ▾] › pie · priority · title',
  'workspace-counts': 'Variant: [workspace · issues · AREQs ▾] › title · pie · priority',
};

const LONG_TITLE =
  'Migrate the OAuth2 token store from the legacy session table to the encrypted ' +
  'key-value backend, keeping refresh tokens valid across the rollout and documenting the fallback';

// The page frame fills the viewport (h-screen); in a pane it fills the pane.
const PANE_STYLE = '.tbl-pane .app-frame { height: 100%; }';

/** One page in a pane of the given height, labelled with its layout. */
function Pane(props: {
  layout: TopBarLayout;
  height: string;
  label?: string;
  children: JSX.Element;
}): JSX.Element {
  return (
    <section
      class="tbl-pane relative flex flex-col overflow-hidden border-b-2 border-bdr"
      style={{ height: props.height }}
      data-testid={`top-bar-layout-${props.layout}`}
      data-layout={props.layout}
    >
      <div class="pointer-events-none absolute bottom-1 right-2 z-50 rounded border border-bdr-subtle bg-surface-inset px-1.5 py-0.5 text-[11px] text-secondary">
        {props.label ?? LAYOUT_LABEL[props.layout]}
      </div>
      <div class="min-h-0 flex-1 overflow-hidden">
        <TopBarLayoutProvider layout={props.layout}>{props.children}</TopBarLayoutProvider>
      </div>
    </section>
  );
}

function Stack(props: { children: JSX.Element }): JSX.Element {
  return (
    <div class="flex h-screen flex-col overflow-hidden bg-surface-page">
      <style>{PANE_STYLE}</style>
      {props.children}
    </div>
  );
}

interface TaskOptions {
  title?: string;
  workspaceSwitcher?: () => WorkspaceSwitcherServices;
}

function task(opts: TaskOptions = {}) {
  const base = defaultTaskDetailsFixture();
  return taskPage({
    ...base,
    ...(opts.title ? { session: { ...base.session, prompt: opts.title } } : {}),
    ...(opts.workspaceSwitcher ? { workspaceSwitcher: opts.workspaceSwitcher() } : {}),
  });
}

/** Current above, variant below, each with its own page (and its own services). */
function compare(render: () => JSX.Element, height = '50vh') {
  return (
    <Stack>
      <Pane layout="classic" height={height}>
        {render()}
      </Pane>
      <Pane layout="workspace-counts" height={height}>
        {render()}
      </Pane>
    </Stack>
  );
}

/** The variant's crumb shows the counters, and the title precedes the pie and the priority. */
async function expectVariant(canvasElement: HTMLElement) {
  const pane = canvasElement.querySelector<HTMLElement>(
    '[data-testid="top-bar-layout-workspace-counts"]',
  );
  const root = pane ?? canvasElement;
  const canvas = within(root);
  await waitFor(() => expect(canvas.getByTestId('workspace-counter-issues')).toBeVisible());
  expect(canvas.getByTestId('workspace-counter-areqs')).toBeVisible();
  const title = root.querySelector('[data-testid="session-breadcrumbs"]');
  const pie = canvas.queryByTestId('breadcrumb-progress');
  if (title && pie) {
    expect(title.compareDocumentPosition(pie) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  }
}

// -----------------------------------------------------------------------------
// The task details page
// -----------------------------------------------------------------------------

/** The task page: the current bar above, the variant below. */
export const TaskDetailsCompare: Story = {
  render: () => compare(() => task()),
  play: async ({ canvasElement }) => expectVariant(canvasElement),
};

/** A long task title and a long workspace name: what truncates first in each layout. */
export const TaskDetailsCompareLongNames: Story = {
  render: () =>
    compare(() =>
      task({
        title: LONG_TITLE,
        workspaceSwitcher: () =>
          createFakeWorkspaceSwitcher({
            workspaces: [...STORY_WORKSPACES, LONG_NAME_WORKSPACE],
            current: LONG_NAME_WORKSPACE,
            // The long-named workspace shows this repository's counts.
            loadIndexSummary: () => standInIndexSummary('ws-agent-harbor'),
          }),
      }),
    ),
};

/** The variant alone, the whole page. */
export const TaskDetailsWorkspaceCounts: Story = {
  render: () => <TopBarLayoutProvider layout="workspace-counts">{task()}</TopBarLayoutProvider>,
  play: async ({ canvasElement }) => expectVariant(canvasElement),
};

/**
 * The variant's counter states, one page each: known counts; known zeros
 * (`0`, shown); loading (skeletons of the counters' size); unavailable (a 409
 * or a failure: nothing, the crumb is the classic one plus the ▾).
 */
export const TaskDetailsCounterStates: Story = {
  render: () => (
    <Stack>
      <Pane layout="workspace-counts" height="25vh" label="Variant · counts known">
        {task()}
      </Pane>
      <Pane layout="workspace-counts" height="25vh" label="Variant · zero (known)">
        {task({
          workspaceSwitcher: () =>
            createFakeWorkspaceSwitcher({ loadIndexSummary: async () => EMPTY_INDEX_SUMMARY }),
        })}
      </Pane>
      <Pane layout="workspace-counts" height="25vh" label="Variant · loading">
        {task({
          workspaceSwitcher: () =>
            createFakeWorkspaceSwitcher({ loadIndexSummary: pendingIndexSummary }),
        })}
      </Pane>
      <Pane layout="workspace-counts" height="25vh" label="Variant · index unavailable">
        {task({
          workspaceSwitcher: () =>
            createFakeWorkspaceSwitcher({
              loadIndexSummary: () => Promise.reject(new Error('409: not hosted')),
            }),
        })}
      </Pane>
    </Stack>
  ),
  play: async ({ canvasElement }) => {
    const panes = canvasElement.querySelectorAll<HTMLElement>('.tbl-pane');
    await waitFor(() =>
      expect(within(panes[0]!).getByTestId('workspace-counter-issues')).toBeVisible(),
    );
    await waitFor(() =>
      expect(within(panes[1]!).getByTestId('workspace-counter-issues')).toHaveTextContent('0'),
    );
    expect(within(panes[2]!).getByTestId('workspace-counters-loading')).toBeVisible();
    await waitFor(() =>
      expect(
        panes[3]!
          .querySelector('[data-testid="workspace-crumb-counters"]')
          ?.getAttribute('data-state'),
      ).toBe('unavailable'),
    );
    expect(within(panes[3]!).queryByTestId('workspace-counters')).toBeNull();
  },
};

// -----------------------------------------------------------------------------
// The home page (a Manager conversation): no pie or priority, only the counters
// -----------------------------------------------------------------------------

/** The home page's conversation: the current bar above, the variant below. */
export const HomeCompare: Story = {
  render: () => compare(() => homePage({ conversationId: 'conv-areq-ledger' })),
  play: async ({ canvasElement }) => expectVariant(canvasElement),
};

/** A new conversation in the variant, the whole page. */
export const HomeWorkspaceCounts: Story = {
  render: () => <TopBarLayoutProvider layout="workspace-counts">{homePage()}</TopBarLayoutProvider>,
  play: async ({ canvasElement }) => expectVariant(canvasElement),
};

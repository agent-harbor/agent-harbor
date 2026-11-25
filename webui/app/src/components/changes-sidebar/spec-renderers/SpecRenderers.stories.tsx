/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Specs tab's specialized renderers (specs/Specialized-Spec-Renderers.md
 * SSR-AREQ8): a research session that produced a feature catalog, over the
 * changes stand-in, at the narrow right column (320 px) and the maximized
 * sidebar (1400 px), in dark and light — the card list, the Feature Catalog
 * renderer's three views, a changed feature's detail, priorities written as
 * UI actions with their states (saved, a conflict with the agent's write, an
 * unreachable executor; specs/UI-Actions-On-Session-Files.md), staged
 * comments, the Diff and Source views, the Milestones renderer and the plain
 * view.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import type { JSX } from 'solid-js';

import { ChangesSidebar, type ChangesSidebarProps } from '../ChangesSidebar';
import {
  createFeatureCatalogSessionFixture,
  createMockChangesApi,
  type MockChangesOptions,
} from '../../../stand-ins/changes';
import { CATALOG_DIR, MILESTONES_PATH, OVERVIEW_PATH } from '../../../stand-ins/whiteboard-session';

const meta = {
  title: 'Changes/Spec Renderers',
  component: ChangesSidebar,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ChangesSidebar>;

export default meta;
type Story = StoryObj<typeof meta>;

const NARROW = 320;
const MAXIMIZED = 1400;

function sidebar(
  width: number,
  opts: Pick<ChangesSidebarProps, 'initialSpecDocument' | 'initialFilter'> = {},
  actions: MockChangesOptions['actions'] = { latencyMs: 600 },
): JSX.Element {
  const api = createMockChangesApi({
    fixture: createFeatureCatalogSessionFixture({ sessionId: 'wb-research' }),
    actions,
  });
  return (
    <div class="flex h-screen bg-surface-page">
      <div class="flex h-full min-h-0 flex-col border-l border-bdr" style={{ width: `${width}px` }}>
        <ChangesSidebar
          api={api}
          scope={{ kind: 'branch', sessionId: 'wb-research' }}
          pollMs={0}
          class="min-h-0 flex-1"
          initialTab="spec"
          {...opts}
          onCommentSent={id => console.log('sent to the Manager in', id)}
        />
      </div>
    </div>
  );
}

const catalog = (renderer: Record<string, string> = {}) => ({
  initialSpecDocument: { key: CATALOG_DIR, renderer },
});
const LIGHT = { globals: { theme: 'light', backgrounds: { value: 'light' } } };

/** The Specs tab of the session: one card per document, the catalog and the plan specialized. */
export const DocumentsNarrow: Story = { render: () => sidebar(NARROW) };
export const DocumentsNarrowLight: Story = { ...LIGHT, render: () => sidebar(NARROW) };

/** The catalog opened in the narrow sidebar: priority groups, the session's changes marked. */
export const CatalogNarrow: Story = { render: () => sidebar(NARROW, catalog()) };
export const CatalogNarrowLight: Story = { ...LIGHT, render: () => sidebar(NARROW, catalog()) };

/** Narrow, a changed feature selected: its detail inline with the fields that moved. */
export const CatalogNarrowChangedFeature: Story = {
  render: () => sidebar(NARROW, catalog({ selected: 'real-time-collaboration' })),
};

/** The maximized sidebar: the list and the detail column side by side. */
export const CatalogMaximized: Story = {
  render: () => sidebar(MAXIMIZED, catalog({ selected: 'real-time-collaboration' })),
};
export const CatalogMaximizedLight: Story = {
  ...LIGHT,
  render: () => sidebar(MAXIMIZED, catalog({ selected: 'real-time-collaboration' })),
};

/** Changes only, ten priority levels. */
export const CatalogChangesOnlyFine: Story = {
  render: () => sidebar(MAXIMIZED, catalog({ changesOnly: 'true', precision: 'fine' })),
};

/** The dependency graph, a feature traced upstream and downstream. */
export const CatalogGraphMaximized: Story = {
  render: () => sidebar(MAXIMIZED, catalog({ view: 'graph', selected: 'real-time-collaboration' })),
};
export const CatalogGraphNarrow: Story = {
  render: () => sidebar(NARROW, catalog({ view: 'graph' })),
};
export const CatalogGraphLight: Story = {
  ...LIGHT,
  render: () => sidebar(MAXIMIZED, catalog({ view: 'graph', selected: 'canvas-engine' })),
};

/** The milestone mapping, a dependency planned later flagged. */
export const CatalogMilestones: Story = {
  render: () => sidebar(MAXIMIZED, catalog({ view: 'milestones' })),
};

async function raise(canvasElement: HTMLElement, id: string, state: string): Promise<void> {
  const canvas = within(canvasElement);
  const badge = await canvas.findByTestId(`feature-priority-${id}`);
  badge.focus();
  await userEvent.keyboard('{ArrowUp}');
  await waitFor(
    async () =>
      expect((await canvas.findByTestId(`feature-edit-${id}-priority`)).dataset['state']).toBe(
        state,
      ),
    { timeout: 4000 },
  );
}

/** A priority raised from the keyboard is written at once: "was P7 · saved" on its row. */
export const CatalogPriorityWritten: Story = {
  render: () => sidebar(640, catalog()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) =>
    raise(canvasElement, 'offline-mode', 'saved'),
};
export const CatalogPriorityWrittenLight: Story = {
  ...LIGHT,
  render: () => sidebar(640, catalog()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) =>
    raise(canvasElement, 'offline-mode', 'saved'),
};

/**
 * The agent set Export Formats to P4 after the catalog was read: the edit
 * P7 → P5 is refused, the row shows the file's P4, Re-apply P5 and Keep P4.
 */
export const CatalogPriorityConflictNarrow: Story = {
  render: () =>
    sidebar(NARROW, catalog(), {
      latencyMs: 600,
      agentEdits: { 'export-formats': { priority: 'P4' } },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) =>
    raise(canvasElement, 'export-formats', 'conflict'),
};
export const CatalogPriorityConflictLight: Story = {
  ...LIGHT,
  render: () =>
    sidebar(640, catalog(), {
      latencyMs: 600,
      agentEdits: { 'export-formats': { priority: 'P4' } },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) =>
    raise(canvasElement, 'export-formats', 'conflict'),
};

/** The session's executor is unreachable: nothing written, the row says so, Retry and Dismiss. */
export const CatalogPriorityUnreachable: Story = {
  render: () => sidebar(640, catalog(), { latencyMs: 600, unreachable: true }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) =>
    raise(canvasElement, 'offline-mode', 'not_saved'),
};

/** The detail's status menu, the feature approved and saved (maximized). */
export const CatalogStatusWrittenMaximized: Story = {
  render: () => sidebar(MAXIMIZED, catalog({ selected: 'offline-mode' })),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.selectOptions(
      await canvas.findByTestId('feature-status-offline-mode'),
      'approved',
    );
    await waitFor(
      async () =>
        expect(
          (await canvas.findAllByTestId('feature-edit-offline-mode-status'))[0]!.dataset['state'],
        ).toBe('saved'),
      { timeout: 4000 },
    );
  },
};

/** Without the action service (an older client): priorities are read-only. */
export const CatalogReadOnlyPriorities: Story = {
  render: () => sidebar(NARROW, catalog(), false),
};

/** The catalog's Diff view: the session's change as lines, the same panel as every tab. */
export const CatalogDiff: Story = {
  render: () => sidebar(MAXIMIZED, { initialSpecDocument: { key: CATALOG_DIR, mode: 'diff' } }),
};

/** The Source view of one feature file, with the catalog's file picker. */
export const CatalogSource: Story = {
  render: () =>
    sidebar(640, {
      initialSpecDocument: {
        key: CATALOG_DIR,
        mode: 'source',
        source: `${CATALOG_DIR}/real-time-collaboration.org`,
      },
    }),
};

/** The sidebar filter narrows the features. */
export const CatalogFiltered: Story = {
  render: () => sidebar(NARROW, { ...catalog(), initialFilter: 'collaboration' }),
};

/** The milestones file in the Milestones renderer: the timeline with the session's changes. */
export const MilestonesNarrow: Story = {
  render: () => sidebar(NARROW, { initialSpecDocument: { key: MILESTONES_PATH } }),
};
export const MilestonesMaximizedLight: Story = {
  ...LIGHT,
  render: () => sidebar(MAXIMIZED, { initialSpecDocument: { key: MILESTONES_PATH } }),
};

/** A Markdown spec in the plain view (no specialized renderer). */
export const PlainMarkdown: Story = {
  render: () => sidebar(640, { initialSpecDocument: { key: OVERVIEW_PATH } }),
};

/** A comment on a feature from the list: the row's comment button opens the composer under it. */
async function commentFromRow(canvasElement: HTMLElement): Promise<void> {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByTestId('feature-comment-offline-mode'));
  await userEvent.type(
    await canvas.findByTestId('feature-comment-input-offline-mode'),
    'Is this needed for the first release?',
  );
}

export const CatalogCommentFromRowNarrow: Story = {
  render: () => sidebar(NARROW, catalog()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => commentFromRow(canvasElement),
};
export const CatalogCommentFromRowNarrowLight: Story = {
  ...LIGHT,
  render: () => sidebar(NARROW, catalog()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => commentFromRow(canvasElement),
};

/**
 * Comments staged, maximized: one on a row, one on an acceptance criterion
 * of the open feature (its list under the header), and the bar sending them
 * as one turn. The priority raised meanwhile is written, not in the bar.
 */
async function stageReview(canvasElement: HTMLElement): Promise<void> {
  const canvas = within(canvasElement);
  await commentFromRow(canvasElement);
  await userEvent.click(await canvas.findByTestId('feature-comment-send-offline-mode'));
  await userEvent.click(
    await canvas.findByTestId('feature-criterion-comment-real-time-collaboration-0'),
  );
  await userEvent.type(
    await canvas.findByTestId('feature-comment-input-real-time-collaboration'),
    'Measured on which network?',
  );
  await userEvent.click(await canvas.findByTestId('feature-comment-send-real-time-collaboration'));
  const badge = await canvas.findByTestId('feature-priority-export-formats');
  badge.focus();
  await userEvent.keyboard('{ArrowUp}');
  await expect(await canvas.findByTestId('feature-catalog-staged')).toBeVisible();
}

export const CatalogCommentsStagedMaximized: Story = {
  render: () => sidebar(MAXIMIZED, catalog({ selected: 'real-time-collaboration' })),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => stageReview(canvasElement),
};
export const CatalogCommentsStagedMaximizedLight: Story = {
  ...LIGHT,
  render: () => sidebar(MAXIMIZED, catalog({ selected: 'real-time-collaboration' })),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => stageReview(canvasElement),
};

/** A criterion's composer open in the narrow sidebar's inline detail. */
export const CatalogCommentOnCriterionNarrow: Story = {
  render: () => sidebar(NARROW, catalog({ selected: 'real-time-collaboration' })),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(
      await canvas.findByTestId('feature-criterion-comment-real-time-collaboration-2'),
    );
    await userEvent.type(
      await canvas.findByTestId('feature-comment-input-real-time-collaboration'),
      'And for edits made on two devices?',
    );
  },
};

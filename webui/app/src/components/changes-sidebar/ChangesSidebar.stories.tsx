/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The changes sidebar (Task-Details-Review-Sidebar.md RS-AREQ9..RS-AREQ14)
 * over its in-memory mock, at the widths the resizable shell gives it: the
 * narrow right column (320px), a widened one (640px) and the full width
 * (1400px). The content reflows by the sidebar's own width (a CSS
 * container): one column of cards, two, then three or four; the diffs get a
 * file list beside them and go two abreast.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';
import type { JSX } from 'solid-js';

import { ChangesSidebar } from './ChangesSidebar';
import type { ChangesScope } from './changes-api';
import { createMockChangesApi } from '../../stand-ins/changes';
import type { SidebarTabId } from './changes-vm';

const meta = {
  title: 'Changes/Sidebar',
  component: ChangesSidebar,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ChangesSidebar>;

export default meta;
type Story = StoryObj<typeof meta>;

const MANAGER: ChangesScope = { kind: 'manager', conversationId: 'conv-home' };
const BRANCH: ChangesScope = { kind: 'branch', sessionId: 'ux-changes' };

function Frame(props: { width: number; children: JSX.Element }): JSX.Element {
  return (
    <div class="flex h-screen bg-surface-page">
      <div
        class="flex h-full min-h-0 flex-col border-l border-bdr"
        style={{ width: `${props.width}px` }}
      >
        {props.children}
      </div>
    </div>
  );
}

function sidebar(
  width: number,
  scope: ChangesScope,
  opts: { tab?: SidebarTabId; undelivered?: boolean; filter?: string } = {},
): JSX.Element {
  const api = createMockChangesApi();
  return (
    <Frame width={width}>
      <ChangesSidebar
        api={api}
        scope={scope}
        pollMs={0}
        class="min-h-0 flex-1"
        {...(opts.tab ? { initialTab: opts.tab } : {})}
        {...(opts.undelivered ? { initialUndeliveredOpen: true } : {})}
        {...(opts.filter ? { initialFilter: opts.filter } : {})}
        onOpenSession={id => console.log('open session', id)}
        onCommentSent={id => console.log('comment sent to', id)}
      />
    </Frame>
  );
}

/** The home page's right column: one column of compact AREQ cards. */
export const ManagerNarrow: Story = {
  render: () => sidebar(320, MANAGER, { undelivered: true }),
};

/** Widened to 640px: the cards go two abreast. */
export const ManagerMedium: Story = {
  render: () => sidebar(640, MANAGER, { undelivered: true }),
};

/** The full width: three and four columns of cards. */
export const ManagerFull: Story = {
  render: () => sidebar(1400, MANAGER, { undelivered: true }),
};

/** Manager scope, Code: every active branch's diffs (FileDiff), narrow. */
export const ManagerCodeNarrow: Story = {
  render: () => sidebar(320, MANAGER, { tab: 'code' }),
};

/** Manager scope, Code, full width: the diffs of a branch side by side. */
export const ManagerCodeFull: Story = {
  render: () => sidebar(1400, MANAGER, { tab: 'code' }),
};

/** A branch session's AREQs, narrow. */
export const BranchNarrow: Story = {
  render: () => sidebar(320, BRANCH),
};

/** A branch session's Code tab at 640px: the continuous diff, per milestone. */
export const BranchCodeMedium: Story = {
  render: () => sidebar(640, BRANCH, { tab: 'code' }),
};

/** A branch session's Code tab at the full width: the diffs two abreast. */
export const BranchCodeFull: Story = {
  render: () => sidebar(1400, BRANCH, { tab: 'code' }),
};

/**
 * The filter box at the top (as the left sidebar's history search): "changes"
 * narrows every category; its advanced panel groups by milestone or commit.
 */
export const BranchCodeFiltered: Story = {
  render: () => sidebar(640, BRANCH, { tab: 'code', filter: 'changes' }),
};

/**
 * The filter language's shortcuts (the left sidebar's language): `!proposed`
 * is `status:proposed`; type `?` for the keys, `#`, `@` or `!` for their
 * values (completed from what the scope shows); `-` excludes.
 */
export const ManagerFilterShortcuts: Story = {
  render: () => sidebar(640, MANAGER, { filter: '!proposed' }),
};

/** `?` typed in the filter box: the menu of the filter language's keys. */
export const FilterKeyMenuOpen: Story = {
  render: () => sidebar(640, MANAGER),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByTestId('changes-filter-input'), '?');
    await expect(await canvas.findByTestId('history-completion-popup')).toBeVisible();
  },
};

/** A branch session's Specs: the spec diff and the wide-blast-radius files. */
export const BranchSpecMedium: Story = {
  render: () => sidebar(640, BRANCH, { tab: 'spec' }),
};

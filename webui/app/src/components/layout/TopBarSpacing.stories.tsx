/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's leading controls (top-bar.md TOP-68): the left sidebar
 * toggle, the hamburger and the workspace crumb are one gap apart, so the
 * menu sits evenly between its neighbors (the operator, 2026-11-24). The
 * production `PageTopBar` with the production toggle, menu and crumbs, at a
 * narrow and a wide width and with the macOS window-controls inset; the play
 * function measures the two gaps and fails when they differ by more than
 * half a pixel.
 */

import { For } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, within } from 'storybook/test';

import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { TaskDetailsSidebarToggleButton } from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';

import { StorybookProviders } from '../../stories/MockProviders';
import { createFakeWorkspaceSwitcher } from '../../stand-ins/workspaces';
import { HamburgerMenu } from './HamburgerMenu';
import { PageTitleCrumbs } from './PageWorkspaceSwitcher';

const meta = {
  title: 'Components/Layout/TopBarSpacing',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

/** The leading gaps of each bar: toggle → menu and menu → crumb, in px. */
function leadingGaps(
  root: ParentNode,
): Array<{ bar: string; toggleToMenu: number; menuToCrumb: number }> {
  return [...root.querySelectorAll<HTMLElement>('[data-spacing-bar]')].map(bar => {
    const toggle = bar.querySelector<HTMLElement>('[data-sidebar-toggle], button')!;
    const menu = bar.querySelector<HTMLElement>('button[aria-label="Menu"]')!;
    const crumb = bar.querySelector<HTMLElement>('[data-testid="workspace-switcher-trigger"]')!;
    const t = toggle.getBoundingClientRect();
    const m = menu.getBoundingClientRect();
    const c = crumb.getBoundingClientRect();
    return {
      bar: bar.dataset['spacingBar'] ?? '?',
      toggleToMenu: m.left - t.right,
      menuToCrumb: c.left - m.right,
    };
  });
}

const BARS: Array<[string, number, boolean]> = [
  ['narrow', 520, false],
  ['wide', 1200, false],
  ['macOS inset', 1200, true],
];

/** The three bars; the play function checks the gaps are equal. */
export const LeadingGaps: Story = {
  render: () => (
    <StorybookProviders>
      <div class="space-y-4 bg-surface-page p-4" data-testid="top-bar-spacing">
        <For each={BARS}>
          {([label, width, inset]) => (
            <div
              style={{ width: `${width}px` }}
              data-spacing-bar={label}
              {...(inset ? { 'data-window-controls': 'macos-inset' } : {})}
            >
              <div class="mb-1 text-[11px] text-secondary">{label}</div>
              <PageTopBar
                testId={`spacing-${label.replace(/\W+/g, '-')}`}
                left={
                  <>
                    <TaskDetailsSidebarToggleButton
                      side="left"
                      label="Toggle the conversations and branches sidebar"
                      active
                      onClick={() => {}}
                    />
                    <HamburgerMenu sections={[]} isActive={() => false} />
                  </>
                }
                crumbs={
                  <PageTitleCrumbs
                    services={createFakeWorkspaceSwitcher()}
                    title="New conversation"
                  />
                }
              />
            </div>
          )}
        </For>
      </div>
    </StorybookProviders>
  ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByTestId('top-bar-spacing');
    await new Promise(resolve => setTimeout(resolve, 200));
    for (const g of leadingGaps(canvasElement)) {
      await expect(
        Math.abs(g.toggleToMenu - g.menuToCrumb),
        `${g.bar}: ${JSON.stringify(g)}`,
      ).toBeLessThanOrEqual(0.5);
    }
  },
};

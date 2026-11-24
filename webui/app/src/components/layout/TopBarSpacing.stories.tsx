/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's leading controls (top-bar.md TOP-68): the left sidebar
 * toggle, the hamburger and the workspace crumb are one gap apart, so the
 * menu sits evenly between its neighbors (the operator, 2026-11-24). The
 * production `PageTopBar` with the production toggle, menu and crumbs, at a
 * narrow and a wide width and with the macOS window-controls inset; the play
 * function measures the two VISIBLE gaps (the toggle's fill or glyph to the
 * menu's glyph, the menu's glyph to the ▾) and fails when they differ by more
 * than a pixel.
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

/** The union box of an element's drawn paths: its visible ink, not its button. */
function inkBox(el: Element): { left: number; right: number } {
  const parts = [...el.querySelectorAll('path, line, rect, circle')].map(p =>
    p.getBoundingClientRect(),
  );
  return {
    left: Math.min(...parts.map(r => r.left)),
    right: Math.max(...parts.map(r => r.right)),
  };
}

/** Whether an element paints a background (a pressed or hovered fill). */
function filled(el: Element): boolean {
  const bg = getComputedStyle(el).backgroundColor;
  return bg !== 'transparent' && !/rgba\([^)]*,\s*0\)$/.test(bg);
}

/**
 * The visible gaps of each bar (TOP-68), as the operator judges them: from
 * the toggle's visible edge (its fill when it has one, else its glyph) to the
 * menu's glyph, and from the menu's glyph to the crumb's ▾.
 */
function leadingGaps(
  root: ParentNode,
): Array<{ bar: string; toggleToMenu: number; menuToChevron: number }> {
  return [...root.querySelectorAll<HTMLElement>('[data-spacing-bar]')].map(bar => {
    const toggle = bar.querySelector<HTMLElement>('button')!;
    const menu = bar.querySelector<HTMLElement>('button[aria-label="Menu"]')!;
    const chevron = bar.querySelector<HTMLElement>('[data-testid="workspace-switcher-chevron"]')!;
    const toggleRight = filled(toggle)
      ? toggle.getBoundingClientRect().right
      : inkBox(toggle).right;
    const menuInk = inkBox(menu);
    return {
      bar: bar.dataset['spacingBar'] ?? '?',
      toggleToMenu: menuInk.left - toggleRight,
      menuToChevron: inkBox(chevron).left - menuInk.right,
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
        Math.abs(g.toggleToMenu - g.menuToChevron),
        `${g.bar}: ${JSON.stringify(g)}`,
      ).toBeLessThanOrEqual(1);
    }
  },
};

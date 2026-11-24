/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's leading controls (top-bar.md TOP-68): the left sidebar
 * toggle, the hamburger and the workspace crumb are one gap apart, so the
 * menu sits evenly between its neighbors (the operator, 2026-11-24). The
 * production `PageTopBar` with the production toggle, menu and crumbs, at a
 * narrow and a wide width and under each OS's window controls (macOS,
 * Windows, Linux at the right and at the left). Each window-controls bar gets
 * its safe area from the production function (`windowControlsGeometry` and
 * `setWindowControlsGeometry`, src/lib/window-controls.ts) fed the simulated
 * overlay's rect for a window as wide as the bar, so the bar is laid out as
 * the app lays it out, with stand-in controls drawn over it. The play
 * function measures the two VISIBLE gaps (the toggle's fill or glyph to the
 * menu's glyph, the menu's glyph to the ▾) and fails when they differ by more
 * than a pixel, and checks no control of a bar sits under the window controls.
 */

import { For } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, within } from 'storybook/test';

import {
  PageTopBar,
  TopBarIconButton,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { TaskDetailsSidebarToggleButton } from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';

import { setWindowControlsGeometry, windowControlsGeometry } from '../../lib/window-controls';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  SimulatedWindowControls,
  simulatedTitlebarAreaRect,
  type WindowControlsVariant,
} from '../../stories/window-controls-simulation';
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

const BARS: Array<[string, number, WindowControlsVariant | null]> = [
  ['narrow', 520, null],
  ['wide', 1200, null],
  ['macOS', 1200, 'macos'],
  ['Windows', 1200, 'windows'],
  ['Linux right', 1200, 'linux-right'],
  ['Linux left', 1200, 'linux-left'],
];

/** Marks a bar's box with the variant's safe area, as the app marks its root. */
function applyControls(element: HTMLElement, width: number, variant: WindowControlsVariant | null) {
  if (!variant) return;
  setWindowControlsGeometry(
    windowControlsGeometry(simulatedTitlebarAreaRect(variant, width), width),
    element,
  );
}

/** The bar's controls that sit under the window controls (none, when the safe area works). */
function controlsUnderWindowControls(root: ParentNode): string[] {
  const hits: string[] = [];
  for (const box of root.querySelectorAll<HTMLElement>('[data-spacing-variant]')) {
    const controls = box.querySelector<HTMLElement>('[data-testid="simulated-window-controls"]');
    if (!controls) continue;
    const c = controls.getBoundingClientRect();
    for (const el of box.querySelectorAll<HTMLElement>('header button, header a')) {
      const r = el.getBoundingClientRect();
      if (r.width === 0) continue;
      if (r.left < c.right && r.right > c.left && r.top < c.bottom && r.bottom > c.top) {
        hits.push(
          `${box.dataset['spacingVariant']}: ${el.getAttribute('aria-label') ?? el.textContent}`,
        );
      }
    }
  }
  return hits;
}

/** The bars; the play function checks the gaps are equal and the window controls cover nothing. */
export const LeadingGaps: Story = {
  render: () => (
    <StorybookProviders>
      <div class="space-y-4 bg-surface-page p-4" data-testid="top-bar-spacing">
        <For each={BARS}>
          {([label, width, variant]) => (
            <div
              style={{ width: `${width}px` }}
              data-spacing-bar={label}
              {...(variant ? { 'data-spacing-variant': variant } : {})}
            >
              <div class="mb-1 text-[11px] text-secondary">{label}</div>
              <div class="relative" ref={el => applyControls(el, width, variant)}>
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
                  actions={
                    <TopBarIconButton label="Panels" onClick={() => {}}>
                      <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor">
                        <rect x="2" y="3" width="12" height="10" rx="1" />
                      </svg>
                    </TopBarIconButton>
                  }
                />
                {variant ? <SimulatedWindowControls variant={variant} position="absolute" /> : null}
              </div>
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
    await expect(controlsUnderWindowControls(canvasElement)).toEqual([]);
  },
};

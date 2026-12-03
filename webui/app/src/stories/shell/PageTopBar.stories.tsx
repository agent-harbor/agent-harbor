/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shell's top bar (`PageTopBar`) and status bar (`PageStatusBar`) as the
 * pages draw them: each story is the production task details page or home
 * page (its View and ViewModel over the stand-in services, as in the
 * `Pages/TaskDetails` and `Pages/Home` stories) in one state of its bars, with
 * the bar's popups opened by their real triggers. The task page's bar carries
 * the progress ring, the priority, the crumbs led by the workspace switcher,
 * the live agents, share, open in IDE and the activity strip; the home page's
 * Manager conversation leaves out what is about one initiative.
 *
 * No story assembles a bar of its own: the bars here are the pages' bars.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { storyBudgetPauseItem, storyInboxItems } from '../../stand-ins/inbox';
import { agentsTaskDetailsFixture, defaultTaskDetailsFixture } from '../../stand-ins/task-details';
import { page as homePage } from '../pages/home-page';
import { page as taskPage } from '../pages/task-details-page';

const meta = {
  title: 'Shell/Top bar',
  component: PageTopBar,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PageTopBar>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The task details page with its bars, over the default fixture. */
const taskPageBars = () => taskPage(defaultTaskDetailsFixture());

/** A play function: activate the element with test id `trigger`, then wait for `popup` to show. */
function openPopup(
  trigger: (canvas: ReturnType<typeof within>) => Promise<HTMLElement>,
  popup: (screen: ReturnType<typeof within>) => Promise<HTMLElement>,
  how: 'click' | 'focus' = 'click',
) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const target = await trigger(within(canvasElement));
    // A tick of the strip opens its popup on focus (keyboard) or under the real pointer.
    if (how === 'focus') target.focus();
    else await userEvent.click(target);
    await expect(await popup(within(canvasElement.ownerDocument.body))).toBeVisible();
  };
}

const byTestId = (id: string) => (canvas: ReturnType<typeof within>) => canvas.findByTestId(id);

/** The activity strip's first tick whose event id says `commit`, or the first that does not. */
function stripTick(commit: boolean) {
  return async (canvas: ReturnType<typeof within>) => {
    return waitFor(() => {
      const ticks: HTMLElement[] = canvas.getAllByTestId(/^activity-strip-marker-/);
      const tick = ticks.find(t => t.dataset['testid']!.includes('commit') === commit);
      if (!tick) throw new Error(`no ${commit ? 'commit' : 'moment'} tick on the strip`);
      return tick;
    });
  };
}

/** Types `query` into the bar's search box; the completions drop down under it. */
function searchFor(query: string) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const input = await within(canvasElement).findByTestId('semantic-search-toggle-input');
    await userEvent.type(input, query);
    await waitFor(() =>
      expect(
        within(canvasElement.ownerDocument.body).getByTestId('semantic-search-toggle-results'),
      ).toBeVisible(),
    );
  };
}

/** The task details page's bar: the activity strip flush with the top edge. */
export const TaskPage: Story = { render: taskPageBars };

/** Six live agents in the pill: three avatars, "+2" and the Manager's chevron. */
export const TaskPageSixAgents: Story = { render: () => taskPage(agentsTaskDetailsFixture(6)) };

/**
 * The search with "auth" typed in: its completions drop down under the box
 * (the stand-in index over the fixture's files). Arrows move, Enter opens,
 * Escape closes.
 */
export const SearchCompletions: Story = { render: taskPageBars, play: searchFor('auth') };

/** The search service failing: the dropdown says why. */
export const SearchFails: Story = {
  render: () =>
    taskPage(
      defaultTaskDetailsFixture(),
      {},
      {
        services: services => {
          // The stand-in API with its search refusing, every other read unchanged.
          const api = Object.create(services.api) as typeof services.api;
          api.semanticSearch = async () => {
            throw new Error('the index is rebuilding');
          };
          return { ...services, api };
        },
      },
    ),
  play: searchFor('auth'),
};

/** The search while the index has not answered: "Searching…". */
export const SearchLoading: Story = {
  render: () =>
    taskPage(
      defaultTaskDetailsFixture(),
      {},
      {
        services: services => {
          // The stand-in API with its search never answering.
          const api = Object.create(services.api) as typeof services.api;
          api.semanticSearch = () => new Promise(() => undefined);
          return { ...services, api };
        },
      },
    ),
  play: searchFor('auth'),
};

/** A query no file matches: "No matches". */
export const SearchNoMatches: Story = { render: taskPageBars, play: searchFor('zqxjvw') };

/** The home page's Manager conversation: the minimal configuration. */
export const Conversation: Story = {
  render: () => homePage({ conversationId: 'conv-areq-ledger' }),
};

/** The page status bar, with the chips the task page moves into it. */
export const StatusBarRow: Story = { name: 'Status bar', render: taskPageBars };

/** Nothing waits: the bell without a number, Next in inbox disabled. */
export const StatusBarNoInput: Story = {
  name: 'Status bar, no input needed',
  render: () => taskPage(defaultTaskDetailsFixture(), {}, { inboxItems: [] }),
};

/** One item waits: the bell with 1, Next in inbox leads to it. */
export const StatusBarOneItem: Story = {
  name: 'Status bar, one item',
  render: () => taskPage(defaultTaskDetailsFixture(), {}, { inboxItems: storyInboxItems(1) }),
};

/** Twelve items wait: the two-digit number stays inside the bell's button. */
export const StatusBarTwelveItems: Story = {
  name: 'Status bar, twelve items',
  render: () => taskPage(defaultTaskDetailsFixture(), {}, { inboxItems: storyInboxItems(12) }),
};

// Popups open (the design review's `popups` group, specs/Design-System/WebUI/top-bar.md):
// each story opens one popup by its real trigger in a play function and waits until it shows.

/**
 * The hamburger menu open, its "Theme ▸" submenu too (TOP-64): beside the
 * panel, every theme with its live preview, in two columns.
 */
async function openThemeMenu({ canvasElement }: { canvasElement: HTMLElement }) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByTestId('nav-hamburger-menu'));
  await userEvent.click(await canvas.findByTestId('nav-menu-theme'));
  await expect(await canvas.findByRole('menu', { name: 'Theme' })).toBeVisible();
}

/** The hamburger menu and its theme submenu open, beside the panel. */
export const HamburgerOpen: Story = { render: taskPageBars, play: openThemeMenu };

/** The same in the light theme: each preview keeps its own theme. */
export const HamburgerOpenLight: Story = {
  render: taskPageBars,
  globals: { theme: 'light' },
  play: openThemeMenu,
};

/** At phone width the submenu does not fit beside the panel: it opens in place, one column. */
export const HamburgerOpenNarrow: Story = {
  render: taskPageBars,
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
  play: openThemeMenu,
};

/** The narrow fallback in the light theme. */
export const HamburgerOpenNarrowLight: Story = {
  render: taskPageBars,
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' }, theme: 'light' },
  play: openThemeMenu,
};

/** The priority light's menu open. */
export const PriorityMenuOpen: Story = {
  render: taskPageBars,
  play: openPopup(byTestId('priority-light'), s => s.findByTestId('priority-light-menu')),
};

/** The workspace switcher open, in the bar. */
export const WorkspaceSwitcherOpen: Story = {
  render: taskPageBars,
  play: openPopup(byTestId('workspace-switcher-trigger'), s =>
    s.findByRole('dialog', { name: 'Select workspace' }),
  ),
};

/** The strip's popup over a commit tick (focused): its diff link. */
export const StripPopupCommit: Story = {
  render: taskPageBars,
  play: openPopup(stripTick(true), s => s.findByTestId('activity-strip-popup'), 'focus'),
};

/** The strip's popup over a moment tick (focused): seek and Fork here. */
export const StripPopupMoment: Story = {
  render: taskPageBars,
  play: openPopup(stripTick(false), s => s.findByTestId('activity-strip-popup'), 'focus'),
};

/** The status bar's bell pressed: the inbox list opens upward. */
export const StatusBarInboxOpen: Story = {
  name: 'Status bar, inbox open',
  render: taskPageBars,
  play: openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list')),
};

/**
 * The inbox list's way to the inbox page (WINBOX-AREQ1): "Show all" beside the
 * list's heading leads to `/inbox`, every item as a long list of cards.
 */
export const StatusBarInboxShowAll: Story = {
  name: 'Status bar, inbox open, Show all',
  render: taskPageBars,
  play: async (context: { canvasElement: HTMLElement }) => {
    await openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list'))(context);
    const link = await within(context.canvasElement.ownerDocument.body).findByTestId(
      'inbox-list-show-all',
    );
    await expect(link).toBeVisible();
    await expect(link.getAttribute('href')).toBe('/inbox');
    await expect(link.textContent).toBe('Show all');
  },
};

/** All shortcuts pressed: the shortcut help dialog. */
export const StatusBarAllShortcutsOpen: Story = {
  name: 'Status bar, all shortcuts open',
  render: taskPageBars,
  play: openPopup(byTestId('shortcut-all-shortcuts'), s => s.findByTestId('shortcut-help')),
};

/** The bell pressed with nothing waiting: "Nothing waits for you." */
export const StatusBarInboxOpenEmpty: Story = {
  name: 'Status bar, inbox open, empty',
  render: () => taskPage(defaultTaskDetailsFixture(), {}, { inboxItems: [] }),
  play: openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list')),
};

/** The inbox's first read still in flight, the list open. */
export const StatusBarInboxLoading: Story = {
  name: 'Status bar, inbox loading',
  render: () =>
    taskPage(
      defaultTaskDetailsFixture(),
      {},
      {
        inboxItems: [],
        inbox: { loaded: false, readStatus: { state: 'loading', sinceMs: Date.now() - 4_000 } },
      },
    ),
  play: openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list')),
};

/** The inbox's read failed: the reason and Retry, in the bar and the open list. */
export const StatusBarInboxFailed: Story = {
  name: 'Status bar, inbox failed',
  render: () =>
    taskPage(
      defaultTaskDetailsFixture(),
      {},
      { inbox: { readStatus: { state: 'failed', message: 'The hub did not answer.' } } },
    ),
  play: openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list')),
};

/** A connected hub not read: the list names it above the items. */
export const StatusBarInboxDegraded: Story = {
  name: 'Status bar, inbox degraded',
  render: () =>
    taskPage(
      defaultTaskDetailsFixture(),
      {},
      { inbox: { degraded: [{ server: 'build-farm.internal', reason: 'unreachable' }] } },
    ),
  play: openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list-degraded')),
};

/** A budget pause first in the inbox, the list open. */
export const StatusBarBudgetPauseOpen: Story = {
  name: 'Status bar, budget pause open',
  render: () =>
    taskPage(
      defaultTaskDetailsFixture(),
      {},
      { inboxItems: [storyBudgetPauseItem(), ...storyInboxItems(2)] },
    ),
  play: openPopup(byTestId('input-required-trigger'), s => s.findByTestId('inbox-list')),
};

/** Keyboard focus on Next in inbox: its focus ring fully visible in the bar. */
export const StatusBarFocus: Story = {
  name: 'Status bar, focus',
  render: taskPageBars,
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const next = await within(canvasElement).findByTestId('inbox-next');
    next.focus();
    await expect(next).toHaveFocus();
  },
};

/** The live agents' Manager chevron pressed: the Message Manager popover (TOP-21). */
export const ManagerPopupOpen: Story = {
  render: () => taskPage(agentsTaskDetailsFixture(6)),
  play: openPopup(byTestId('manager-chevron-button'), s => s.findByTestId('manager-popover')),
};

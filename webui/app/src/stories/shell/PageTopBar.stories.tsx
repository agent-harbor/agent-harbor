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
import {
  createStandInSessionSearch,
  type StandInSessionSearchOptions,
} from '../../stand-ins/session-search';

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

/** The task details page's bar: the activity strip flush with the top edge. */
export const TaskPage: Story = { render: taskPageBars };

/** Six live agents in the pill: three avatars, "+2" and the Manager's chevron. */
export const TaskPageSixAgents: Story = { render: () => taskPage(agentsTaskDetailsFixture(6)) };

/**
 * Types `query` into the bar's search box (HSS4) and waits for what it opens:
 * the completion menu (`?`, `key:`) or the hits under the box.
 */
function searchFor(query: string, shows: 'completion' | 'results' | 'focus') {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const input = await within(canvasElement).findByTestId('session-search-input');
    if (shows === 'focus') {
      await userEvent.click(input);
      await waitFor(() => expect(input).toHaveFocus());
      return;
    }
    await userEvent.type(input, query);
    const body = within(canvasElement.ownerDocument.body);
    await waitFor(() =>
      expect(
        body.getByTestId(
          shows === 'completion' ? 'history-completion-popup' : 'session-search-results',
        ),
      ).toBeVisible(),
    );
  };
}

/** The task page with its search box's session search replaced (a failing or a pending one). */
const taskPageSearching = (options: StandInSessionSearchOptions) => () =>
  taskPage(
    defaultTaskDetailsFixture(),
    {},
    { services: services => ({ ...services, search: createStandInSessionSearch(options) }) },
  );

/** The search box focused and empty: its placeholder ends with "Type ? for help". */
export const SearchEmpty: Story = { render: taskPageBars, play: searchFor('', 'focus') };

/** `?` typed: the menu of keys from the HSS2 catalogue, the scope keys first (HSS-AREQ8). */
export const SearchKeyMenu: Story = { render: taskPageBars, play: searchFor('?', 'completion') };

/** `agent:` typed: the menu completes the agents the hub knows. */
export const SearchValueCompletion: Story = {
  render: taskPageBars,
  play: searchFor('agent:', 'completion'),
};

/**
 * The search with "flaky" typed in: the hits drop down under the box, grouped
 * by kind, each with its excerpt, its source, host and agent badges and its
 * links (the session and its recording). Arrows move, Enter opens, Escape
 * closes.
 */
export const SearchCompletions: Story = {
  render: taskPageBars,
  play: searchFor('flaky', 'results'),
};

/** The session search failing: the dropdown says why. */
export const SearchFails: Story = {
  render: taskPageSearching({ failing: 'the index is rebuilding' }),
  play: searchFor('flaky', 'results'),
};

/** The search while the hub has not answered: "Searching…". */
export const SearchLoading: Story = {
  render: taskPageSearching({ pending: true }),
  play: searchFor('flaky', 'results'),
};

/** A query nothing matches: "No matches". */
export const SearchNoMatches: Story = {
  render: taskPageBars,
  play: searchFor('zqxjvw', 'results'),
};

/** The same states in the light theme. */
export const SearchEmptyLight: Story = { ...SearchEmpty, globals: { theme: 'light' } };
export const SearchKeyMenuLight: Story = { ...SearchKeyMenu, globals: { theme: 'light' } };
export const SearchValueCompletionLight: Story = {
  ...SearchValueCompletion,
  globals: { theme: 'light' },
};
export const SearchCompletionsLight: Story = { ...SearchCompletions, globals: { theme: 'light' } };
export const SearchFailsLight: Story = { ...SearchFails, globals: { theme: 'light' } };
export const SearchLoadingLight: Story = { ...SearchLoading, globals: { theme: 'light' } };
export const SearchNoMatchesLight: Story = { ...SearchNoMatches, globals: { theme: 'light' } };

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

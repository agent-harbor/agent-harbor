/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account limits page stories (WTA-AREQ5, specs/Account-Limits-Dashboard.md):
 * the production AccountLimitsPageView over createAccountLimitsPageVM and the
 * stand-in daemon (`stand-ins/account-limits.ts`), in the portal layout's
 * frame. A story is the daemon's state (live, polling, unsigned, unreadable,
 * its accounts and view, refreshes running) and, for some, the operator's
 * step (a row opened, a filter, Refresh all).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { AccountLimitsPageView } from '../../pages/account-limits/AccountLimitsPageView';
import { createAccountLimitsPageVM } from '../../pages/account-limits/account-limits-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInAccountLimitsServices,
  standInAccounts,
  type StandInAccountLimitsOptions,
} from '../../stand-ins/account-limits';
import { PortalPageLayout } from '../portal-admin-layouts';

function page(options: StandInAccountLimitsOptions = {}, hash = '') {
  const vm = createAccountLimitsPageVM(
    standInServices(createStandInAccountLimitsServices(options)),
    { hash: () => hash },
  );
  return (
    <PortalPageLayout activeNav="Account limits">
      <AccountLimitsPageView vm={vm} />
    </PortalPageLayout>
  );
}

const meta = {
  title: 'Pages/Account Limits',
  component: AccountLimitsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof AccountLimitsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Live: two Claude accounts, `work-api` running out of its 5-hour window. */
export const Live: Story = { render: () => page() };

/** No event stream: the page polls the list. */
export const Polling: Story = { render: () => page({ noStream: true }) };

/** Opened from the Credentials page on one account: its card is marked. */
export const FocusedAccount: Story = { render: () => page({}, '#claude:backup') };

/** This window is not signed in to the daemon: the sign-in notice. */
export const SignInRequired: Story = { render: () => page({ failure: 'sign-in' }) };

/** The list cannot be read: the error banner over the unavailable dashboard. */
export const Unreadable: Story = { render: () => page({ failure: 'error' }) };

type Play = { canvasElement: HTMLElement };

/** Ten accounts across Claude, Codex and Gemini, mixed severities. */
export const Populated: Story = { render: () => page({ accounts: standInAccounts(10) }) };

/** The first list has not arrived: the dashboard's loading placeholder. */
export const Loading: Story = { render: () => page({ failure: 'loading' }) };

/** The daemon holds no accounts. */
export const Empty: Story = { render: () => page({ accounts: [] }) };

/** The hub is unreachable: this device's own readings, under the warning view line. */
export const LocalFallback: Story = {
  render: () =>
    page({
      accounts: standInAccounts(6),
      view: {
        origin: 'local_fallback',
        hub: 'hub-a',
        as_of_ms: Date.now() - 12 * 60_000,
        hub_unreachable_since_ms: Date.now() - 12 * 60_000,
        reason: 'The hub did not answer',
        scope: 'own_device',
      },
    }),
};

/** Two accounts refreshing, then Refresh all: its summary under the button. */
export const Refreshing: Story = {
  render: () =>
    page({
      accounts: standInAccounts(10),
      refreshing: ['claude:claude-01', 'codex:codex-02'],
    }),
  play: async ({ canvasElement }: Play) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('account-limits-refresh-all'));
    await canvas.findByTestId('account-limits-refresh-all-status');
  },
};

/** A row opened: its detail, with the credential expiring within the hour. */
export const RowExpanded: Story = {
  render: () => page({ accounts: standInAccounts(10) }),
  play: async ({ canvasElement }: Play) => {
    const canvas = within(canvasElement);
    const toggle = await canvas.findByTestId('account-limits-toggle-gemini-gemini-03');
    await userEvent.click(toggle);
    await expect(toggle).toHaveAttribute('aria-expanded', 'true');
  },
};

/** Ordered by provider (the saved choice): grouped by Anthropic, OpenAI, Google. */
export const ByProvider: Story = {
  render: () => page({ accounts: standInAccounts(10), savedSort: 'provider' }),
};

/** Filtered to the limited accounts. */
export const Filtered: Story = {
  render: () => page({ accounts: standInAccounts(10) }),
  play: async ({ canvasElement }: Play) => {
    const canvas = within(canvasElement);
    await userEvent.selectOptions(
      await canvas.findByTestId('account-limits-filter-state'),
      'limited',
    );
  },
};

/** An account the provider refused: its row carries the re-authenticate guidance. */
export const GuidanceRow: Story = {
  render: () => page({ accounts: standInAccounts(6).slice(3, 6) }),
};

/** Thirty accounts: the table scrolls. */
export const ManyAccounts: Story = { render: () => page({ accounts: standInAccounts(30) }) };

/** Thirty accounts from a live hub view: fleet view line without the local-copy warning banner. */
export const ManyAccountsHub: Story = {
  render: () =>
    page({
      accounts: standInAccounts(30),
      view: {
        origin: 'hub',
        hub: 'hub-a',
        as_of_ms: Date.now(),
      },
    }),
};

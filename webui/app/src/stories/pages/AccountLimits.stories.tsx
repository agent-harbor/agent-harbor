/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account limits page stories (WTA-AREQ5, specs/Account-Limits-Dashboard.md):
 * the production AccountLimitsPageView over createAccountLimitsPageVM and the
 * stand-in daemon (`stand-ins/account-limits.ts`), in the portal layout's
 * frame. A story is the daemon's state: live, polling, unsigned, unreadable.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { AccountLimitsPageView } from '../../pages/account-limits/AccountLimitsPageView';
import { createAccountLimitsPageVM } from '../../pages/account-limits/account-limits-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInAccountLimitsServices,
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

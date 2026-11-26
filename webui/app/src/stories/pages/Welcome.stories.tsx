/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/welcome` page (specs/Design-System/Themes.md THM-9): the production
 * WelcomePageView over createWelcomePageVM, with the account answered by the
 * theme preference stand-in (`stand-ins/theme-preference.ts`).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { AccountThemeState } from '../../lib/theme-account-sync';
import { WelcomePageView } from '../../pages/welcome/WelcomePageView';
import { createWelcomePageVM } from '../../pages/welcome/welcome-page-vm';
import { StorybookProviders } from '../MockProviders';

function page(account: AccountThemeState) {
  const vm = createWelcomePageVM({
    readAccount: async () => account,
    commit: async () => undefined,
    navigate: () => undefined,
    next: '/portal',
  });
  return (
    <StorybookProviders>
      <WelcomePageView vm={vm} />
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Welcome',
  component: WelcomePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof WelcomePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Hosted, after the organization wizard: the account has no theme yet. */
export const Hosted: Story = { render: () => page('unset') };

/** A hub that keeps no account preferences: the choice stays on this computer. */
export const LocalOnly: Story = { render: () => page('unavailable') };

/** A phone-width window: one card per row, the buttons full width, Continue first (THM-9e). */
export const Narrow: Story = {
  render: () => page('unset'),
  globals: { viewport: { value: 'mobile1', isRotated: false } },
};

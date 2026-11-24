/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Credentials & Sessions page stories (WTA-AREQ5, Credential-Automation M13):
 * the production CredentialsPageView over createCredentialsPageVM and the
 * stand-in daemon (`stand-ins/credentials.ts`), in the portal layout's frame.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';

import { CredentialsPageView } from '../../pages/credentials/CredentialsPageView';
import { createCredentialsPageVM } from '../../pages/credentials/credentials-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInCredentialsServices,
  type StandInCredentialsOptions,
} from '../../stand-ins/credentials';
import { PortalPageLayout } from '../portal-admin-layouts';

function page(options: StandInCredentialsOptions = {}) {
  const vm = createCredentialsPageVM(standInServices(createStandInCredentialsServices(options)));
  return (
    <PortalPageLayout activeNav="Credentials">
      <CredentialsPageView vm={vm} />
    </PortalPageLayout>
  );
}

const meta = {
  title: 'Pages/Credentials',
  component: CredentialsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof CredentialsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** A shared Claude token and a rotating Codex token needing attention. */
export const Default: Story = { render: () => page() };

/** No credentials stored yet. */
export const Empty: Story = { render: () => page({ credentials: [] }) };

/** This window is not signed in to the daemon: the sign-in notice. */
export const SignInRequired: Story = { render: () => page({ signInRequired: true }) };

/** Adding an account: the provider picker. */
export const AddAccount: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('add-account-button'));
  },
};

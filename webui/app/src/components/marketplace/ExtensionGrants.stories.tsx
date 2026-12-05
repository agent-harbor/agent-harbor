/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Extension approval screen (M9d): installing an
 * Extension shows each part's requested capabilities, intent forms first, with
 * approve, narrow (untick a request) and deny; an installed Extension's screen
 * shows what is approved, with approve, deny and revoke-one-grant
 * (`specs/Extensions.md` § Capability-bearing parts and grants;
 * `specs/Intents.md` § Capabilities).
 *
 * WTA-AREQ6 rule 6: the screen is reached the way the product reaches it. Each
 * story renders the production `MarketplacePageView` over the production
 * `createMarketplacePageVM` and the stand-in Marketplace services
 * (`stand-ins/marketplace.ts`), then opens the screen with the page's own
 * Install or Grants button. A variant is a fixture (what the services answer)
 * and the clicks that reach the state, never hand-written props.
 */
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { MarketplacePageView } from '../../pages/marketplace/MarketplacePageView';
import { createMarketplacePageVM } from '../../pages/marketplace/marketplace-page-vm';
import { standInServices } from '../../stand-ins';
import {
  ACME_COST_ANY_SESSION_REQUESTS,
  ACME_COST_CATALOG,
  ACME_COST_REQUESTS,
  ACME_COST_RUN_CODE_ONLY,
  createStandInDepartmentConnectorsServices,
  createStandInMarketplaceApi,
  type StandInMarketplaceOptions,
} from '../../stand-ins/marketplace';
import { StorybookProviders } from '../../stories/MockProviders';
import { ExtensionGrants } from './ExtensionGrants';

export default {
  title: 'Components/Marketplace/ExtensionGrants',
  component: ExtensionGrants,
  parameters: {
    layout: 'fullscreen',
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ExtensionGrants>;

type Story = StoryObj<typeof ExtensionGrants>;
type Canvas = { canvasElement: HTMLElement };

/** The Marketplace page's Extensions tab over the `acme-cost` catalog. */
function marketplace(options: StandInMarketplaceOptions = {}) {
  const vm = createMarketplacePageVM(
    standInServices({
      extensions: createStandInMarketplaceApi({
        browse: ACME_COST_CATALOG,
        requests: ACME_COST_REQUESTS,
        ...options,
      }),
      connectors: createStandInDepartmentConnectorsServices(),
    }),
    { tab: 'extensions' },
  );
  return (
    <StorybookProviders>
      <MarketplacePageView vm={vm} />
    </StorybookProviders>
  );
}

/** Clicks the catalog's Install, which opens the screen over the install plan. */
async function openInstall({ canvasElement }: Canvas) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: 'Install acme-cost' }));
  return canvas.findByTestId('extension-grants');
}

/** Clicks an installed Extension's Grants, which opens the screen over its grants. */
async function openGrants({ canvasElement }: Canvas) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: 'Grants of acme-cost' }));
  return canvas.findByTestId('extension-grants');
}

/**
 * Install: every request starts approved; unticking one narrows the approval,
 * "Deny" approves nothing of a part, and Install sends the approvals.
 */
export const InstallApproval: Story = {
  render: () => marketplace(),
  play: async context => {
    await expect(await openInstall(context)).toBeVisible();
  },
};

/**
 * Install with a required request unticked: the part is marked as one that
 * will not load (`grant-blocked`) before anything is installed.
 */
export const InstallWithRequiredDenied: Story = {
  render: () => marketplace(),
  play: async context => {
    const screen = within(await openInstall(context));
    await userEvent.click(
      await screen.findByRole('checkbox', {
        name: "Open a session's status-row popup — only the session its widget shows (ui-plugin:cost-widget)",
      }),
    );
    await expect(
      await screen.findByTestId('grants-will-block-ui-plugin:cost-widget'),
    ).toBeVisible();
  },
};

/** Installing: the approved install is in flight. */
export const Installing: Story = {
  render: () => marketplace({ install: 'pending' }),
  play: async context => {
    const screen = within(await openInstall(context));
    await userEvent.click(
      await screen.findByRole('button', { name: 'Install acme-cost with these approvals' }),
    );
    await expect(await screen.findByText('Installing…')).toBeVisible();
  },
};

/**
 * Installed: every request is approved; each approved grant can be revoked on
 * its own, and a request not approved can be approved.
 */
export const Installed: Story = {
  render: () => marketplace({ effectiveDefault: ['acme-cost'] }),
  play: async context => {
    await expect(await openGrants(context)).toBeVisible();
  },
};

/**
 * Installed with a required grant missing: the UI plugin asks for its popup
 * intent for any session and holds only the right to run its code, so it is
 * `grant-blocked` and names what it is missing.
 */
export const InstalledGrantBlocked: Story = {
  render: () =>
    marketplace({
      effectiveDefault: ['acme-cost'],
      requests: ACME_COST_ANY_SESSION_REQUESTS,
      approved: ACME_COST_RUN_CODE_ONLY,
    }),
  play: async context => {
    const screen = within(await openGrants(context));
    await expect(await screen.findByTestId('grants-state-ui-plugin:cost-widget')).toHaveTextContent(
      'grant-blocked',
    );
  },
};

/** A change was refused: the server's reason is shown above the parts. */
export const ChangeRefused: Story = {
  render: () => marketplace({ effectiveDefault: ['acme-cost'], grantChanges: 'refused' }),
  play: async context => {
    const screen = within(await openGrants(context));
    await userEvent.click(
      await screen.findByRole('button', {
        name: 'Revoke intent.open-page for ui-plugin:cost-widget',
      }),
    );
    await expect(await screen.findByTestId('extension-grants-error')).toBeVisible();
  },
};

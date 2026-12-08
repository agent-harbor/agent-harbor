/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tenant portal page stories (WTA-AREQ5): each renders the production page
 * View the `/portal` routes render, in the portal layout's frame (the app
 * shell and the section tabs, `portal-admin-layouts.tsx`) over the stand-in
 * portal API (`stand-ins/portal.ts`) on a hosted deployment. The billing,
 * subscription, executors, usage, team and organization pages are the
 * platform's, through the platform-contract seam, over
 * `stand-ins/portal-platform.ts`: in a checkout without the platform
 * submodule they show the contract's notice.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { screen, userEvent, within } from 'storybook/test';

import { BillingPageView } from '../../pages/portal/BillingPageView';
import { createBillingPageVM } from '../../pages/portal/billing-page-vm';
import { ExecutorsPageView } from '../../pages/portal/ExecutorsPageView';
import { createExecutorsPageVM } from '../../pages/portal/executors-page-vm';
import { createOrgPlatformPageVM } from '../../pages/portal/org-platform-page-vm';
import { OrgSettingsPageView } from '../../pages/portal/OrgSettingsPageView';
import { TeamPageView } from '../../pages/portal/TeamPageView';
import { createTeamPageVM } from '../../pages/portal/team-page-vm';
import { TeamManagementPageView } from '../../pages/portal/TeamManagementPageView';
import { OrgConfigPageView } from '../../pages/portal/OrgConfigPageView';
import { UsagePageView } from '../../pages/portal/UsagePageView';
import { createUsagePageVM } from '../../pages/portal/usage-page-vm';
import { PortalMarketplacePageView } from '../../pages/portal/PortalMarketplacePageView';
import { createPortalMarketplacePageVM } from '../../pages/portal/portal-marketplace-page-vm';
import { createStandInMarketplaceApi } from '../../stand-ins/marketplace';
import { PortalApiKeysPageView } from '../../pages/portal/PortalApiKeysPageView';
import { PortalDashboardPageView } from '../../pages/portal/PortalDashboardPageView';
import { PortalDocsPageView } from '../../pages/portal/PortalDocsPageView';
import { PortalSupportPageView } from '../../pages/portal/PortalSupportPageView';
import { SubscriptionPageView } from '../../pages/portal/SubscriptionPageView';
import { createSubscriptionPageVM } from '../../pages/portal/subscription-page-vm';
import { standInServices } from '../../stand-ins';
import {
  STAND_IN_ORG_ID,
  createStandInPortalPlatformServices,
} from '../../stand-ins/portal-platform';
import { PortalPageLayout } from '../portal-admin-layouts';
import type { StandInPortalOptions } from '../../stand-ins/portal';

/** The portal platform pages' stand-in services under the selected network profile. */
const platform = () => standInServices(createStandInPortalPlatformServices());

const meta = {
  title: 'Pages/Portal',
  component: PortalDashboardPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PortalDashboardPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The tenant's usage, quotas and API keys at a glance. */
export const Dashboard: Story = {
  render: () => (
    <PortalPageLayout activeNav="Dashboard">
      <PortalDashboardPageView />
    </PortalPageLayout>
  ),
};

/** The API keys: two active, one revoked; Create key opens its dialog. */
export const ApiKeys: Story = {
  render: () => (
    <PortalPageLayout activeNav="API Keys">
      <PortalApiKeysPageView />
    </PortalPageLayout>
  ),
};

function apiKeysPage(portal: StandInPortalOptions = {}) {
  return (
    <PortalPageLayout activeNav="API Keys" portal={portal}>
      <PortalApiKeysPageView />
    </PortalPageLayout>
  );
}

/** A tenant with no API keys yet: the empty state with its Create Key. */
export const ApiKeysEmpty: Story = { render: () => apiKeysPage({ apiKeys: [] }) };

/** The key list read in flight. */
export const ApiKeysLoading: Story = { render: () => apiKeysPage({ listApiKeys: 'pending' }) };

/** The key list could not be read. */
export const ApiKeysError: Story = { render: () => apiKeysPage({ listApiKeys: 'fails' }) };

/** Create Key pressed: the create dialog (description, expiry). */
export const ApiKeysCreateModalOpen: Story = {
  render: () => apiKeysPage(),
  play: async () => {
    await userEvent.click((await screen.findAllByRole('button', { name: 'Create Key' }))[0]!);
    await screen.findByText('Create New API Key');
  },
};

/** A key created: the one-time secret with its copy button. */
export const ApiKeysKeyCreated: Story = {
  render: () => apiKeysPage(),
  play: async () => {
    await userEvent.click((await screen.findAllByRole('button', { name: 'Create Key' }))[0]!);
    await userEvent.type(await screen.findByPlaceholderText('e.g., Production API'), 'CI runner');
    const dialog = (await screen.findByText('Create New API Key')).closest('[role="dialog"]');
    const buttons = within((dialog as HTMLElement | null) ?? document.body).getAllByRole('button', {
      name: 'Create Key',
    });
    await userEvent.click(buttons[buttons.length - 1]!);
    await screen.findByText('API Key Created');
  },
};

/** Revoke pressed on the first active key: the confirmation. */
export const ApiKeysRevokeModalOpen: Story = {
  render: () => apiKeysPage(),
  play: async () => {
    await userEvent.click((await screen.findAllByRole('button', { name: 'Revoke' }))[0]!);
    await screen.findByText('Revoke API Key');
  },
};

/** The API documentation. */
export const Documentation: Story = {
  render: () => (
    <PortalPageLayout activeNav="Documentation">
      <PortalDocsPageView />
    </PortalPageLayout>
  ),
};

/** The support ticket form. */
export const Support: Story = {
  render: () => (
    <PortalPageLayout activeNav="Support">
      <PortalSupportPageView />
    </PortalPageLayout>
  ),
};

/** Billing & invoices: two paid invoices, this period's charges, two cards. */
export const Billing: Story = {
  render: () => (
    <PortalPageLayout activeNav="Invoices">
      <BillingPageView
        vm={createBillingPageVM(platform(), {
          orgId: () => STAND_IN_ORG_ID,
          stripePublishableKey: () => undefined,
        })}
      />
    </PortalPageLayout>
  ),
};

/** A viewer in no organization: the page says so. */
export const BillingNoOrganization: Story = {
  render: () => (
    <PortalPageLayout activeNav="Invoices">
      <BillingPageView
        vm={createBillingPageVM(platform(), {
          orgId: () => '',
          stripePublishableKey: () => undefined,
        })}
      />
    </PortalPageLayout>
  ),
};

/** The team plan: five of ten seats, renewing on the first. */
export const Subscription: Story = {
  render: () => (
    <PortalPageLayout activeNav="Subscription">
      <SubscriptionPageView
        vm={createSubscriptionPageVM(platform(), {
          orgId: () => STAND_IN_ORG_ID,
          stripePublishableKey: () => undefined,
        })}
      />
    </PortalPageLayout>
  ),
};

/** Managed executors: one running, one stopped. */
export const Executors: Story = {
  render: () => (
    <PortalPageLayout activeNav="Executors">
      <ExecutorsPageView
        vm={createExecutorsPageVM(platform(), {
          orgId: () => STAND_IN_ORG_ID,
          managedExecutors: () => true,
          byoExecutors: () => true,
        })}
      />
    </PortalPageLayout>
  ),
};

/** The organization's settings: name, defaults and the deletion control. */
export const OrgSettings: Story = {
  render: () => (
    <PortalPageLayout activeNav="Settings">
      <OrgSettingsPageView
        vm={createOrgPlatformPageVM(platform().orgSettings, { orgId: () => STAND_IN_ORG_ID })}
      />
    </PortalPageLayout>
  ),
};

/** The members: four, one invitation pending, five of ten seats. */
export const Team: Story = {
  render: () => (
    <PortalPageLayout activeNav="Members">
      <TeamPageView
        vm={createTeamPageVM(platform().team, {
          orgId: () => STAND_IN_ORG_ID,
          currentUserId: () => 'u-1',
          currentUserRole: () => 'owner',
          seatLimit: () => 10,
        })}
      />
    </PortalPageLayout>
  ),
};

/** The organization's teams: Platform (two members) and Mobile (one). */
export const TeamManagement: Story = {
  render: () => (
    <PortalPageLayout activeNav="Teams">
      <TeamManagementPageView
        vm={createOrgPlatformPageVM(platform().teamManagement, { orgId: () => STAND_IN_ORG_ID })}
      />
    </PortalPageLayout>
  ),
};

/** The organization's roles, people and grants (version 3, grants enforced). */
export const OrgConfig: Story = {
  render: () => (
    <PortalPageLayout activeNav="Org & People">
      <OrgConfigPageView
        vm={createOrgPlatformPageVM(platform().orgConfig, { orgId: () => STAND_IN_ORG_ID })}
      />
    </PortalPageLayout>
  ),
};

/** Usage on a billing deployment: seats and executor hours, by class, project and member. */
export const Usage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Usage">
      <UsagePageView
        vm={createUsagePageVM(platform().usage, {
          orgId: () => STAND_IN_ORG_ID,
          billing: () => true,
        })}
      />
    </PortalPageLayout>
  ),
};

/** Usage without billing: the core view, quotas over the portal API. */
export const UsageCore: Story = {
  render: () => (
    <PortalPageLayout activeNav="Usage">
      <UsagePageView
        vm={createUsagePageVM(platform().usage, { orgId: () => '', billing: () => false })}
      />
    </PortalPageLayout>
  ),
};

/** The marketplace: the OSS framework, then the paid Extensions for the organization. */
export const Marketplace: Story = {
  render: () => (
    <PortalPageLayout activeNav="Marketplace">
      <PortalMarketplacePageView
        vm={createPortalMarketplacePageVM(
          standInServices({
            extensions: createStandInMarketplaceApi(),
            marketplace: platform().marketplace,
          }),
          { orgId: () => STAND_IN_ORG_ID },
        )}
      />
    </PortalPageLayout>
  ),
};

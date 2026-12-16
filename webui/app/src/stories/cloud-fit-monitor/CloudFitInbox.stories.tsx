/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CFM-P1: the inbox items the cloud-fit monitor raises (over-target for a
 * target tier, a regression, and the one needs-measurement summary), in the
 * production dashboard inbox (`LivePluginInbox`) over a stand-in host that
 * broadcasts the cards the host would for the plugin's own `inboxItems`.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import LivePluginInbox from '~/components/plugins/LivePluginInbox';
import { createCloudFitInboxTransport } from './transport';
import { SYNTHETIC, SYNTHETIC_MONTH_LATER, type PanelState } from './fixtures';

interface CloudFitInboxArgs {
  state: PanelState;
}

function inbox(args: CloudFitInboxArgs): JSX.Element {
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <div class="max-w-md rounded-lg border border-bdr bg-surface-card">
        <LivePluginInbox
          inboxUrl=""
          eventsUrl=""
          transport={createCloudFitInboxTransport(args.state)}
        />
      </div>
    </div>
  );
}

const meta = {
  title: 'Cloud Fit Monitor/Inbox items',
  render: (args: CloudFitInboxArgs) => inbox(args),
  parameters: { layout: 'fullscreen' },
} satisfies Meta<CloudFitInboxArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Workspace: Story = {
  name: 'Synthetic workspace (target: Claude Code Web)',
  args: { state: SYNTHETIC },
};
export const MonthLater: Story = {
  name: 'Synthetic: a month later',
  args: { state: SYNTHETIC_MONTH_LATER },
};

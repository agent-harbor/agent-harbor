/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1: the inbox items PMON-M3 raises, one story per condition, in the
 * production dashboard inbox (`LivePluginInbox`) over a stand-in plugin host
 * (`stand-ins/plugins.ts`) that broadcasts the cards the host would for the
 * plugin's own `inboxItems`; an action drops its card.
 * The pr-red story has a control for the quiet time after the last push.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import LivePluginInbox from '~/components/plugins/LivePluginInbox';
import { createPromotionInboxTransport, type PromotionInboxOptions } from '~/stand-ins/plugins';
import { DERIVED_CLOSED_UNMERGED, HAND_SESSIONS_ON_HUB, REAL } from './fixtures';

/** The production dashboard inbox, its cards from the stand-in plugin host. */
function inbox(args: PromotionInboxOptions): JSX.Element {
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <div class="max-w-md rounded-lg border border-bdr bg-surface-card">
        <LivePluginInbox inboxUrl="" eventsUrl="" transport={createPromotionInboxTransport(args)} />
      </div>
    </div>
  );
}

const meta = {
  title: 'Promotion Monitor/Inbox items',
  render: (args: PromotionInboxOptions) => inbox(args),
  parameters: { layout: 'fullscreen' },
} satisfies Meta<PromotionInboxOptions>;

export default meta;
type Story = StoryObj<typeof meta>;

export const AnomalySeveralOpen: Story = {
  name: 'Real: anomaly-several-open',
  args: { state: REAL, kinds: ['promotion.anomaly-several-open'] },
};

export const Step5Owed: Story = {
  name: 'Real: step5-owed',
  args: { state: REAL, kinds: ['promotion.step5-owed'] },
};

export const PrClosedUnmerged: Story = {
  name: 'Derived (PMON-M1 one-field edit): pr-closed-unmerged',
  args: { state: DERIVED_CLOSED_UNMERGED, kinds: ['promotion.pr-closed-unmerged'] },
};

export const PrRedQuiet: Story = {
  name: 'Real: pr-red with no push for 6 h',
  args: { state: REAL, kinds: ['promotion.pr-red'], redQuietHours: 6 },
  argTypes: { redQuietHours: { control: { type: 'number', min: 0, step: 1 } } },
};

export const StaleWithoutSession: Story = {
  name: 'Real: stale-stabilising with no owning session (first 5 of 40)',
  args: {
    state: { ...REAL, rows: REAL.rows.filter(r => r.phase === 'stale-stabilising').slice(0, 5) },
    kinds: ['promotion.stale-stabilising'],
  },
};

export const SessionAwaitingInput: Story = {
  name: 'Hand-made: owning session awaiting input',
  args: { state: HAND_SESSIONS_ON_HUB, kinds: ['promotion.awaiting-input'] },
};

export const AllFromRealSnapshot: Story = {
  name: 'Real: every item the snapshot raises',
  args: { state: REAL },
};

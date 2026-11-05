/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1 prototypes: the inbox items PMON-M3 raises, one story per
 * condition, rendered as the dashboard renders plugin inbox items (see
 * PromotionInboxCards). The item texts are the plugin's own `inboxItems`.
 * The pr-red story has a control for the quiet time after the last push.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PromotionInboxCards } from './PromotionInboxCards';
import { DERIVED_CLOSED_UNMERGED, HAND_SESSIONS_ON_HUB, REAL } from './fixtures';

const meta = {
  title: 'Promotion Monitor/Inbox items',
  component: PromotionInboxCards,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PromotionInboxCards>;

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

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for CredentialsManager (Credential-Automation M13).
 *
 * Demonstrates the per-executor status matrix and its urgency states.
 *
 * States covered:
 * - Default: several credentials across agents with mixed urgency
 * - Empty: no credentials stored
 * - NeedsAttention: reactively-invalidated + near-expiry lineages
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  STAND_IN_BROWSER_SESSIONS,
  STAND_IN_CLAUDE_SHARED,
  STAND_IN_CODEX_ROTATING,
  STAND_IN_FACTORS,
} from '~/stand-ins/credentials';
import { CredentialsManager } from './CredentialsManager';

// The fixtures are the Credentials page stand-in's (`stand-ins/credentials.ts`).
const claudeShared = STAND_IN_CLAUDE_SHARED;
const codexRotating = STAND_IN_CODEX_ROTATING;
const factorsByCredential = STAND_IN_FACTORS;
const browserSessionsByCredential = STAND_IN_BROWSER_SESSIONS;

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Portal/CredentialsManager',
  component: CredentialsManager,

  decorators: [
    (Story: () => any) => (
      <div class="mx-auto max-w-4xl p-6 bg-surface-page rounded-xl border border-bdr">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'padded',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof CredentialsManager>;

type Story = StoryObj<typeof CredentialsManager>;

// =============================================================================
// Stories
// =============================================================================

export const Default: Story = {
  args: {
    credentials: [claudeShared, codexRotating],
    factorsByCredential,
    browserSessionsByCredential,
    onRefresh: (c, executor) => console.log('Refresh:', c.id, executor),
    onVerify: c => console.log('Verify:', c.id),
    onRotate: c => console.log('Rotate:', c.id),
    onShare: c => console.log('Share:', c.id),
    onDelete: c => console.log('Delete:', c.id),
    onUseReset: c => console.log('Use reset:', c.id),
    onEnrollFactor: (c, kind, autonomy) => console.log('Enroll:', c.id, kind, autonomy),
    onDeleteFactor: (c, factorId) => console.log('Delete factor:', c.id, factorId),
    onCaptureSession: c => console.log('Capture:', c.id),
    onMigrateSession: c => console.log('Migrate:', c.id),
    onReLoginSession: c => console.log('Re-login:', c.id),
  },
};

export const Empty: Story = {
  args: {
    credentials: [],
  },
};

export const NeedsAttention: Story = {
  args: {
    credentials: [codexRotating],
    onRefresh: (c, executor) => console.log('Refresh:', c.id, executor),
    onUseReset: c => console.log('Use reset:', c.id),
  },
};

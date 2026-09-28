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
import type {
  CredentialHealthView,
  CredentialFactorView,
  CredentialBrowserSessionView,
} from '@agent-harbor/rest-client';
import { CredentialsManager } from './CredentialsManager';

// =============================================================================
// Fixtures
// =============================================================================

const soon = new Date(Date.now() + 20 * 60 * 1000).toISOString();
const later = new Date(Date.now() + 200 * 24 * 3600 * 1000).toISOString();

const claudeShared: CredentialHealthView = {
  id: 'cred-claude-shared',
  account: 'work@anthropic.com',
  agent: 'claude',
  kind: 'long-lived-issued-token',
  shared: true,
  executors: [
    {
      executor: null,
      urgency: 'none',
      health: 'healthy',
      expires_at: later,
      last_refresh: new Date(Date.now() - 3 * 24 * 3600 * 1000).toISOString(),
      mint_count: 4,
      reactive_unauthorized: false,
    },
  ],
};

const codexRotating: CredentialHealthView = {
  id: 'cred-codex-rotating',
  account: 'personal',
  agent: 'codex',
  kind: 'rotating-token',
  shared: false,
  executors: [
    {
      executor: 'laptop-01',
      urgency: 'expiry-re-login',
      health: 'healthy',
      expires_at: soon,
      mint_count: 3,
      reactive_unauthorized: false,
    },
    {
      executor: 'ci-runner',
      urgency: 'reactive-invalidation',
      health: 'needs-attention',
      expires_at: later,
      mint_count: 2,
      reactive_unauthorized: true,
    },
  ],
};

const factorsByCredential: Record<string, CredentialFactorView[]> = {
  'cred-claude-shared': [
    { id: 'factor-1', kind: 'totp', autonomy: 'stored-factors', created_at: later },
  ],
};

const browserSessionsByCredential: Record<string, CredentialBrowserSessionView | null> = {
  'cred-codex-rotating': {
    origins: ['https://chatgpt.com'],
    migratability: 'migratable',
    cookie_count: 7,
  },
};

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

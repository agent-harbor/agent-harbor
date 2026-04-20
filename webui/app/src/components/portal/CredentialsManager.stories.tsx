/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for CredentialsManager.
 *
 * Demonstrates the credential management table with various states.
 *
 * States covered:
 * - Default: 5 credentials across different agents
 * - Empty: no credentials stored
 * - WithExpired: includes expired and invalid credentials
 * - AddNew: shows the add credential form open
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { Credential } from '@agent-harbor/rest-client';
import { CredentialsManager } from './CredentialsManager';

// =============================================================================
// Fixtures
// =============================================================================

const claudeCode: Credential = {
  id: 'cred-1',
  agentType: 'Claude Code',
  accountLabel: 'work@anthropic.com',
  status: 'active',
  lastUsed: '2026-04-16T10:30:00Z',
  createdAt: '2026-03-01T10:00:00Z',
};

const copilot: Credential = {
  id: 'cred-2',
  agentType: 'GitHub Copilot',
  accountLabel: 'zahary@agent-harbor.com',
  status: 'active',
  lastUsed: '2026-04-15T16:00:00Z',
  createdAt: '2026-02-15T08:00:00Z',
};

const codex: Credential = {
  id: 'cred-3',
  agentType: 'Codex',
  accountLabel: 'team-openai',
  status: 'expired',
  lastUsed: '2026-03-20T12:00:00Z',
  createdAt: '2025-12-01T10:00:00Z',
};

const gemini: Credential = {
  id: 'cred-4',
  agentType: 'Gemini',
  accountLabel: 'zahary@google.com',
  status: 'active',
  lastUsed: '2026-04-14T09:00:00Z',
  createdAt: '2026-01-10T10:00:00Z',
};

const claudeCodeSecondary: Credential = {
  id: 'cred-5',
  agentType: 'Claude Code',
  accountLabel: 'personal@example.com',
  status: 'active',
  createdAt: '2026-04-10T10:00:00Z',
};

const invalidCred: Credential = {
  id: 'cred-6',
  agentType: 'GitHub Copilot',
  accountLabel: 'old-account@test.com',
  status: 'invalid',
  lastUsed: '2026-02-01T10:00:00Z',
  createdAt: '2025-10-15T10:00:00Z',
};

const allCredentials: Credential[] = [claudeCode, copilot, codex, gemini, claudeCodeSecondary];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Portal/CredentialsManager',
  component: CredentialsManager,

  decorators: [
    (Story: () => any) => (
      <div class="mx-auto max-w-4xl p-6 bg-surface-page rounded-xl border border-default">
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

/**
 * Default state with 5 credentials across different agent types.
 * Includes active and expired credentials.
 */
export const Default: Story = {
  args: {
    credentials: allCredentials,
    onRotateCredential: c => console.log('Rotate:', c.accountLabel),
    onDeleteCredential: c => console.log('Delete:', c.accountLabel),
    onAddCredential: (type, label, _data) => console.log('Add:', type, label),
  },
};

/**
 * No credentials stored.
 */
export const Empty: Story = {
  args: {
    credentials: [],
    onAddCredential: (type, label, _data) => console.log('Add:', type, label),
  },
};

/**
 * Includes expired and invalid credentials alongside active ones.
 */
export const WithExpired: Story = {
  args: {
    credentials: [claudeCode, codex, invalidCred, gemini],
    onRotateCredential: c => console.log('Rotate:', c.accountLabel),
    onDeleteCredential: c => console.log('Delete:', c.accountLabel),
    onAddCredential: (type, label, _data) => console.log('Add:', type, label),
  },
};

/**
 * Shows the add credential form (user must click the button to see it,
 * but this story demonstrates the component in its ready state).
 */
export const AddNew: Story = {
  args: {
    credentials: [claudeCode, copilot],
    onRotateCredential: c => console.log('Rotate:', c.accountLabel),
    onDeleteCredential: c => console.log('Delete:', c.accountLabel),
    onAddCredential: (type, label, _data) => console.log('Add:', type, label),
  },
};

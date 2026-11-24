/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for BrowserProfileManager.
 *
 * Demonstrates the browser profile management interface with various states.
 *
 * States covered:
 * - Default: 5 profiles across 4 agents, mixed statuses
 * - Empty: no profiles configured
 * - AllAuthenticated: all profiles green
 * - WithExpired: one expired profile highlighted
 * - AddProfileForm: add form visible
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';
import type { BrowserProfile } from '@agent-harbor/rest-client';
import { BrowserProfileManager } from './BrowserProfileManager';

// =============================================================================
// Fixtures
// =============================================================================

const chatgptWork: BrowserProfile = {
  id: 'bp-1',
  name: 'Work Account',
  agent: 'chatgpt',
  directory: '/home/user/.config/agent-harbor/profiles/chatgpt-work',
  status: 'authenticated',
  lastUsed: new Date(Date.now() - 2 * 60 * 60 * 1000).toISOString(),
  loginUrl: 'https://chat.openai.com/auth/login',
  username: 'user@company.com',
};

const claudePersonal: BrowserProfile = {
  id: 'bp-2',
  name: 'Personal',
  agent: 'claude',
  directory: '/home/user/.config/agent-harbor/profiles/claude-personal',
  status: 'authenticated',
  lastUsed: new Date(Date.now() - 5 * 60 * 1000).toISOString(),
  loginUrl: 'https://claude.ai/login',
  username: 'zahary@gmail.com',
};

const geminiResearch: BrowserProfile = {
  id: 'bp-3',
  name: 'Research',
  agent: 'gemini',
  directory: '/home/user/.config/agent-harbor/profiles/gemini-research',
  status: 'expired',
  lastUsed: new Date(Date.now() - 3 * 24 * 60 * 60 * 1000).toISOString(),
  loginUrl: 'https://gemini.google.com',
  username: 'zahary@google.com',
};

const grokTeam: BrowserProfile = {
  id: 'bp-4',
  name: 'Team',
  agent: 'grok',
  directory: '/home/user/.config/agent-harbor/profiles/grok-team',
  status: 'unauthenticated',
  loginUrl: 'https://grok.x.ai',
};

const claudeCI: BrowserProfile = {
  id: 'bp-5',
  name: 'CI Bot',
  agent: 'claude',
  directory: '/home/user/.config/agent-harbor/profiles/claude-ci',
  status: 'authenticated',
  lastUsed: new Date(Date.now() - 1 * 60 * 60 * 1000).toISOString(),
  loginUrl: 'https://claude.ai/login',
  username: 'ci@agent-harbor.com',
};

const allProfiles: BrowserProfile[] = [
  chatgptWork,
  claudePersonal,
  geminiResearch,
  grokTeam,
  claudeCI,
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Portal/BrowserProfileManager',
  component: BrowserProfileManager,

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
} satisfies Meta<typeof BrowserProfileManager>;

type Story = StoryObj<typeof BrowserProfileManager>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Default state with 5 profiles across 4 agents, mixed statuses.
 */
export const Default: Story = {
  args: {
    profiles: allProfiles,
    onCheckStatus: p => console.log('Check status:', p.name),
    onLaunchLogin: p => console.log('Launch login:', p.name),
    onDeleteProfile: p => console.log('Delete:', p.name),
    onAddProfile: (agent, name, url) => console.log('Add:', agent, name, url),
  },
};

/**
 * No profiles configured.
 */
export const Empty: Story = {
  args: {
    profiles: [],
    onAddProfile: (agent, name, url) => console.log('Add:', agent, name, url),
  },
};

/**
 * All profiles authenticated (green).
 */
export const AllAuthenticated: Story = {
  args: {
    profiles: [
      chatgptWork,
      claudePersonal,
      { ...geminiResearch, status: 'authenticated' },
      {
        ...grokTeam,
        status: 'authenticated',
        username: 'team@x.ai',
        lastUsed: new Date().toISOString(),
      },
      claudeCI,
    ],
    onCheckStatus: p => console.log('Check status:', p.name),
    onLaunchLogin: p => console.log('Launch login:', p.name),
    onDeleteProfile: p => console.log('Delete:', p.name),
    onAddProfile: (agent, name, url) => console.log('Add:', agent, name, url),
  },
};

/**
 * Includes one expired profile to highlight the warning state.
 */
export const WithExpired: Story = {
  args: {
    profiles: [chatgptWork, claudePersonal, geminiResearch],
    onCheckStatus: p => console.log('Check status:', p.name),
    onLaunchLogin: p => console.log('Launch login:', p.name),
    onDeleteProfile: p => console.log('Delete:', p.name),
    onAddProfile: (agent, name, url) => console.log('Add:', agent, name, url),
  },
};

/**
 * Demonstrates the component in its ready state with the add form.
 * Click "Add Profile" to see the form.
 */
export const AddProfileForm: Story = {
  // The play function opens the add form.
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('button', { name: /add profile/i }));
  },
  args: {
    profiles: [chatgptWork, claudePersonal],
    onCheckStatus: p => console.log('Check status:', p.name),
    onLaunchLogin: p => console.log('Launch login:', p.name),
    onDeleteProfile: p => console.log('Delete:', p.name),
    onAddProfile: (agent, name, url) => console.log('Add:', agent, name, url),
  },
};

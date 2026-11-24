/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Settings page.
 *
 * The Settings page is a self-contained component with tab navigation
 * (General, Keyboard Shortcuts, Agent Settings, Active Agents). Since it
 * uses no context providers or live data, it can be rendered directly.
 */

import type { JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { AppPageFrame } from './app-page-frame';
import { StorybookProviders } from './MockProviders';
import Settings from '../routes/(app)/settings';

// =============================================================================
// Layout wrapper
// =============================================================================

/** The page in the app frame with the Navbar, as routes/(app).tsx renders it. */
const AppPageLayout = (props: { children: JSX.Element }) => (
  <StorybookProviders>
    <AppPageFrame title="Settings">{props.children}</AppPageFrame>
  </StorybookProviders>
);

// =============================================================================
// Storybook configuration
// =============================================================================

export default {
  title: 'Pages/Settings',
  component: Settings,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof Settings>;

type Story = StoryObj<typeof Settings>;

// =============================================================================
// Stories
// =============================================================================

/**
 * The General tab, active by default: the Theme chooser's grid of preview
 * cards (the menu's theme list, SET-51) with the theme on screen checked,
 * then Default IDE and Activity Lines. Captured in dark and light.
 */
export const Default: Story = {
  render: () => (
    <AppPageLayout>
      <Settings />
    </AppPageLayout>
  ),
};

/** Agent Settings tab focused — opens directly on the Agent Settings tab. */
export const AgentSettings: Story = {
  render: () => (
    <AppPageLayout>
      <Settings initialTab="agents" />
    </AppPageLayout>
  ),
};

/** Voice tab focused. */
export const VoiceSettings: Story = {
  render: () => (
    <AppPageLayout>
      <Settings initialTab="voice" />
    </AppPageLayout>
  ),
};

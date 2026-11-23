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

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { StorybookProviders } from './MockProviders';
import Settings from '../routes/(app)/settings';

// =============================================================================
// Layout wrapper
// =============================================================================

/**
 * App layout matching routes/(app).tsx structure.
 * Uses inline header/footer to avoid @solidjs/router <A> conflicts in Storybook.
 */
const AppPageLayout = (props: { children: any }) => {
  return (
    <StorybookProviders>
      <div class="flex h-screen flex-col bg-surface-page">
        {/* A stand-in for the Navbar, with its window-controls safe area: in
            the macOS app it starts after the traffic lights and centres its
            32 px row on them (16 + 16 = --window-controls-center-y). */}
        <header class="window-titlebar border-b border-white/10 bg-surface-page/80 px-6 py-3 backdrop-blur-md window-inset:py-4 window-inset:pl-[var(--window-controls-inset-start)]">
          <div class="flex items-center">
            <div class="flex items-center space-x-3">
              <div class="h-8 w-8 rounded-lg bg-brand/20 flex items-center justify-center text-brand font-bold text-sm">
                AH
              </div>
              <h1 class="text-xl font-bold text-heading">Agent Harbor</h1>
            </div>
          </div>
        </header>
        <main id="main" class="flex-1 overflow-hidden">
          {props.children}
        </main>
        <footer class="flex items-center justify-between border-t border-bdr bg-surface-card px-4 py-2 font-mono text-[9px] text-muted">
          <span>
            <span class="text-secondary font-bold">Ctrl+N</span> New task
          </span>
          <span>
            <span class="text-secondary font-bold">↑↓</span> Navigate
          </span>
        </footer>
      </div>
    </StorybookProviders>
  );
};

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

/** All settings sections rendered with the General tab active by default. */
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

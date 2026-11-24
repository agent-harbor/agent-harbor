/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for PlatformOnly.
 *
 * Shows the guard component in both platform-enabled and local/fallback modes.
 * Uses a mock PlatformContext provider to control the capabilities.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PlatformOnly } from './PlatformOnly';
import type { PlatformCapabilities } from '~/contexts/PlatformContext';

// =============================================================================
// Mock PlatformProvider that overrides the real context for stories
// =============================================================================

/**
 * We cannot easily mock the real PlatformContext.Provider from outside,
 * so instead we render PlatformOnly inside a real PlatformProvider with
 * known capabilities. Since PlatformOnly calls usePlatform() which reads
 * from PlatformContext, we import and provide the context directly.
 */

// Re-create a minimal provider for story use — wraps children with the
// PlatformContext set to the given capabilities.
import { PlatformProvider } from '~/contexts/PlatformContext';

/**
 * A decorator that wraps stories in a mock fetch environment where
 * /api/v1/platform/capabilities returns the specified capabilities.
 */
function withPlatformCapabilities(capabilities: PlatformCapabilities) {
  return (Story: () => any) => {
    // Override fetch for the capabilities endpoint
    const originalFetch = globalThis.fetch;
    globalThis.fetch = ((url: string | URL | Request, init?: RequestInit) => {
      const urlStr = typeof url === 'string' ? url : url instanceof URL ? url.href : url.url;
      if (urlStr.includes('/api/v1/platform/capabilities')) {
        return Promise.resolve(
          new Response(JSON.stringify(capabilities), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
        );
      }
      return originalFetch(urlStr, init);
    }) as typeof fetch;

    return (
      <PlatformProvider>
        <Story />
      </PlatformProvider>
    );
  };
}

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Platform/PlatformOnly',
  component: PlatformOnly,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof PlatformOnly>;

type Story = StoryObj<typeof PlatformOnly>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Platform mode: the feature capability is enabled, so children are rendered.
 */
export const PlatformEnabled: Story = {
  decorators: [
    withPlatformCapabilities({
      mode: 'hosted',
      auth: true,
      billing: true,
      teams: true,
      managedExecutors: true,
      pdfExport: true,
    }),
  ],
  args: {
    feature: 'teams',
    featureLabel: 'Team Management',
    children: (
      <div class="rounded-lg border border-status-success/30 bg-status-success-bg p-6 text-center font-mono text-sm text-status-success-text">
        Platform feature content is visible
      </div>
    ) as any,
  },
};

/**
 * Local mode: the feature capability is disabled, so UpgradeCTA fallback is shown.
 */
export const LocalFallback: Story = {
  decorators: [
    withPlatformCapabilities({
      mode: 'local',
      auth: false,
      billing: false,
      teams: false,
      managedExecutors: false,
      pdfExport: false,
    }),
  ],
  args: {
    feature: 'teams',
    featureLabel: 'Team Management',
    children: (
      <div class="rounded-lg border border-status-success/30 bg-status-success-bg p-6 text-center font-mono text-sm text-status-success-text">
        This content should NOT be visible
      </div>
    ) as any,
  },
};

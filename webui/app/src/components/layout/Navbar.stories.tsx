/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for Navbar.
 *
 * The Navbar component depends on:
 * - @solidjs/router (useLocation, A) for active page detection and links
 * - BreadcrumbContext (useBreadcrumbs) for breadcrumb navigation
 *
 * Both contexts are provided via decorators so the component can render
 * without the full application shell.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { Router } from '@solidjs/router';
import { onCleanup } from 'solid-js';

import { Navbar } from './Navbar';
import { BreadcrumbProvider } from '../../contexts/BreadcrumbContext';
import type { ExecutorSummaryResponse } from '~/lib/api';

/**
 * Navbar renders <ExecutorSummary>, which fetches the executor fleet on mount.
 * Unstubbed that request hits the Storybook origin, 404s, and the component
 * logs `[ExecutorSummary] Failed to fetch executor summary` — so the story
 * documented a permanently-loading navbar rather than the real one.
 *
 * Stub the endpoint (same approach as the auth page stories) so the story shows
 * the populated state and stays offline-deterministic. Unrelated requests are
 * delegated to the real fetch, and the original is restored on cleanup so the
 * stub cannot leak into the next story in the preview iframe.
 */
// Keys follow the documented contract for ExecutorSummaryResponse.byOs
// ("linux", "macos", "windows") — see js-libs/rest-client/src/types.ts.
const EXECUTOR_SUMMARY_FIXTURE: ExecutorSummaryResponse = {
  total: 6,
  available: 4,
  byOs: {
    linux: { total: 4, available: 3 },
    macos: { total: 2, available: 1 },
  },
};

const withExecutorSummary = (Story: () => any) => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input.toString();
    if (url.includes('/api/v1/executors/summary')) {
      return new Response(JSON.stringify(EXECUTOR_SUMMARY_FIXTURE), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    return originalFetch(input, init);
  };
  onCleanup(() => {
    globalThis.fetch = originalFetch;
  });
  return <Story />;
};

/**
 * Decorator that wraps the Navbar in a Router and BreadcrumbProvider.
 *
 * The Router is needed because Navbar uses `useLocation()` and the `<A>` component.
 * The BreadcrumbProvider is needed because the Breadcrumbs child component calls
 * `useBreadcrumbs()`.
 */
const withProviders = (Story: () => any) => (
  <Router>
    <BreadcrumbProvider>
      <div class="w-full">
        <Story />
      </div>
    </BreadcrumbProvider>
  </Router>
);

export default {
  title: 'Components/Layout/Navbar',
  component: Navbar,
  // Both decorators wrap the story, so either nesting order installs the stub
  // before Navbar (and its ExecutorSummary child) mounts and fires the request.
  decorators: [withExecutorSummary, withProviders],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof Navbar>;

type Story = StoryObj<typeof Navbar>;

/**
 * Default navbar with no breadcrumbs.
 * Shows the logo, title, and Settings navigation link.
 * This is what users see on the main dashboard page.
 */
export const Default: Story = {};

/**
 * Navbar at narrow viewport width.
 * The layout uses flexbox, so at smaller widths the elements
 * should still remain accessible. Storybook viewport controls
 * can be used to test further breakpoints.
 */
export const NarrowViewport: Story = {
  parameters: {
    viewport: {
      defaultViewport: 'mobile1',
    },
  },
};

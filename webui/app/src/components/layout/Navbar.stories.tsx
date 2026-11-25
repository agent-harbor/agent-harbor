/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for Navbar.
 *
 * The Navbar component depends on:
 * - @solidjs/router (useLocation, A) for active page detection and links
 * - BreadcrumbContext (useBreadcrumbs) for breadcrumb navigation
 * - the shell's executor-summary service, here the stand-in
 *
 * Both contexts are provided via decorators so the component can render
 * without the full application shell.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { Router } from '@solidjs/router';

import { Navbar } from './Navbar';
import { BreadcrumbProvider } from '../../contexts/BreadcrumbContext';
import { createStandInExecutorSummary } from '../../stand-ins/executors';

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
  decorators: [withProviders],
  // The bar's executor button reads the stand-in executor-summary service.
  args: { executors: createStandInExecutorSummary() },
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

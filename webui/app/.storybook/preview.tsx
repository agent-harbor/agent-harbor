/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook preview configuration for Agent Harbor WebUI.
 *
 * This file configures global decorators, parameters, and themes for all stories.
 * The Router decorator is required because many View components use <A> links
 * from @solidjs/router for navigation.
 */

import type { Preview } from 'storybook-solidjs-vite';
import { Router, Route } from '@solidjs/router';

import { create } from 'storybook/theming';

import '../src/app.css';
import { darkTheme } from './theme';

/**
 * Global decorator that wraps all stories in a SolidJS Router with a catch-all route.
 *
 * Many View components use <A> from @solidjs/router for links, which requires
 * being rendered inside a Route context. This decorator provides that context
 * globally by creating a Router with a wildcard route that renders the Story.
 *
 * This approach ensures that:
 * - <A> components can resolve paths and render properly
 * - useLocation(), useNavigate() and other router hooks work
 * - Stories remain isolated with no side effects
 */
const withRouter = (Story: () => any) => (
  <Router>
    <Route path="*" component={Story} />
  </Router>
);

/**
 * Theme decorator that applies the selected theme class to the story container.
 * Reads from the Storybook theme toolbar global.
 */
const withTheme = (Story: () => any, context: any) => {
  const theme = context.globals.theme || 'dark';
  // Apply theme class to document root for CSS custom properties
  if (typeof document !== 'undefined') {
    if (theme === 'light') {
      document.documentElement.classList.add('light');
    } else {
      document.documentElement.classList.remove('light');
    }
  }
  return <Story />;
};

export const globalTypes = {
  theme: {
    name: 'Theme',
    description: 'Color theme',
    defaultValue: 'dark',
    toolbar: {
      icon: 'paintbrush',
      items: [
        { value: 'dark', title: 'Dark (Neon Cyan)' },
        { value: 'light', title: 'Light (Figma Clean)' },
      ],
    },
  },
};

const preview: Preview = {
  decorators: [withTheme, withRouter],

  parameters: {
    controls: {
      matchers: {
        color: /(background|color)$/i,
        date: /Date$/i,
      },
    },
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
        terminal: { name: 'terminal', value: '#0d1117' },
        light: { name: 'light', value: '#ffffff' },
      },
    },
    docs: {
      theme: create({
        ...darkTheme,
        appBorderRadius: 8,
      }),
    },
  },

  tags: ['autodocs'],

  initialGlobals: {
    backgrounds: {
      value: 'dark',
    },
    theme: 'dark',
  },
};

export default preview;

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Preview } from 'storybook-solidjs-vite';

import { create } from 'storybook/theming';

import '../src/app.css';
import theme from './theme';

const preview: Preview = {
  parameters: {
    controls: {
      matchers: {
        color: /(background|color)$/i,
        date: /Date$/i,
      },
    },
    layout: 'centered',
    backgrounds: {
      default: 'dark',
      values: [
        { name: 'dark', value: '#030712' },
        { name: 'terminal', value: '#0d1117' },
        { name: 'light', value: '#ffffff' },
      ],
    },
    docs: {
      theme: create({
        ...theme,
        appBorderRadius: 8,
      }),
    },
  },
  tags: ['autodocs'],
};

export default preview;

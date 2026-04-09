/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for LaunchOptionsModal component.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { LaunchOptionsModal, type LaunchOptions } from './LaunchOptionsModal';

export default {
  title: 'Task Feed/LaunchOptionsModal',
  component: LaunchOptionsModal,

  parameters: {
    layout: 'fullscreen',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof LaunchOptionsModal>;

type Story = StoryObj<typeof LaunchOptionsModal>;

/** Default open state showing all options. */
export const Default: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onApply: (options: LaunchOptions) => console.log('Apply:', options),
  },
};

/** Closed state (nothing visible). */
export const Closed: Story = {
  args: {
    isOpen: false,
    onClose: () => {},
    onApply: () => {},
  },
};

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for LaunchOptionsModal component.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  LaunchOptionsModal,
  type LaunchOptions,
  type LaunchExtraOption,
} from './LaunchOptionsModal';

/**
 * Session-affecting Extras offered as per-task toggles (EX13/EX17). Includes a
 * default-enabled Extra, a default-off Extra with a schema-driven option field,
 * and a `[[ui_plugins]]`-only workspace surface the dialog must filter out.
 */
const OFFERED_EXTRAS: LaunchExtraOption[] = [
  {
    name: 'spec-review',
    title: 'Spec Review',
    affectsSessions: true,
    enabledByDefault: true,
  },
  {
    name: 'figma-wireframing',
    title: 'Figma Wireframing',
    affectsSessions: true,
    enabledByDefault: false,
    optionsSchema: [
      { key: 'window', type: 'string', label: 'Window', default: '14d' },
      {
        key: 'fidelity',
        type: 'enum',
        label: 'Fidelity',
        enum: ['low', 'medium', 'high'],
        default: 'medium',
      },
    ],
    storedOptions: { window: '14d' },
  },
  // `[[ui_plugins]]`-only workspace surface — never offered as a per-task toggle.
  {
    name: 'dashboard-panel',
    title: 'Dashboard Panel',
    affectsSessions: false,
    enabledByDefault: false,
  },
];

export default {
  title: 'Task Feed/LaunchOptionsModal',
  component: LaunchOptionsModal,

  parameters: {
    layout: 'fullscreen',
  },

  // The page canvas of the selected theme under the backdrop, so a light
  // dialog is seen over a light page (POP-20), as in the app.
  decorators: [
    (Story: () => any) => (
      <div class="relative h-screen w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],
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

/**
 * The per-task Extras toggle section populated (EX13/EX17). Session-affecting
 * Extras are offered as toggles; the default-off `figma-wireframing` reveals its
 * schema-driven option fields (a text `window` + an enum `fidelity`) once enabled,
 * while the `[[ui_plugins]]`-only `dashboard-panel` is filtered out.
 */
export const WithExtras: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onApply: (options: LaunchOptions) => console.log('Apply:', options),
    extras: OFFERED_EXTRAS,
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

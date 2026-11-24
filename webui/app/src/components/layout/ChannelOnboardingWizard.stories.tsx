/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ChannelOnboardingWizard.
 *
 * Demonstrates each step of the channel onboarding wizard in isolation.
 *
 * States covered:
 * - Step1: Channel type selection grid
 * - Step2Slack: Slack configuration form
 * - Step2Email: Email configuration form
 * - Step3Success: Success confirmation
 * - Closed: Wizard is not rendered
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';
import { ChannelOnboardingWizard } from './ChannelOnboardingWizard';

// =============================================================================
// Helpers
// =============================================================================

/**
 * Wraps the wizard so that individual steps can be shown by interacting.
 * For "pre-set step" stories we render the component with isOpen=true
 * and let the user click through.
 */
const WizardHarness = (overrides: Partial<Parameters<typeof ChannelOnboardingWizard>[0]> = {}) => {
  const [open, setOpen] = createSignal(overrides.isOpen ?? true);

  return (
    <ChannelOnboardingWizard
      isOpen={open()}
      onClose={() => {
        setOpen(false);
        console.log('Wizard closed');
      }}
      onConnect={channel => {
        console.log('Connected channel:', channel);
      }}
      {...overrides}
    />
  );
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Layout/ChannelOnboardingWizard',
  component: ChannelOnboardingWizard,

  decorators: [
    (Story: () => any) => (
      <div class="relative h-screen w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'fullscreen',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof ChannelOnboardingWizard>;

type Story = StoryObj<typeof ChannelOnboardingWizard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Step 1 - Channel type selection.
 * Shows a grid of 4 channel type cards (Slack, Discord, Email, Webhook).
 * Click any card to proceed to Step 2.
 */
export const Step1: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onConnect: channel => console.log('Connected:', channel),
  },
};

/**
 * Step 2 - Slack configuration form.
 * Renders the wizard and immediately selects the Slack channel type.
 * Shows Bot Token, Channel Name, and Webhook URL fields.
 */
export const Step2Slack: Story = {
  render: () => WizardHarness(),
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onConnect: channel => console.log('Connected:', channel),
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: /Slack/ }));
  },
};

/**
 * Step 2 - Email configuration form.
 * The play function chooses "Email": the SMTP fields.
 */
export const Step2Email: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onConnect: channel => console.log('Connected:', channel),
  },
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: /Email/ }));
  },
};

/**
 * Step 3 - Success confirmation.
 * Shows the checkmark, channel name, and "Done" button.
 * The play function fills a webhook channel and connects it.
 */
export const Step3Success: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onConnect: channel => console.log('Connected:', channel),
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: /Webhook/ }));
    await userEvent.type(canvas.getByPlaceholderText('e.g. Production Alerts'), 'Deploy hooks');
    await userEvent.type(
      canvas.getByPlaceholderText('https://api.example.com/webhook'),
      'https://api.example.com/hooks/deploy',
    );
    await userEvent.click(canvas.getByRole('button', { name: 'Connect' }));
  },
};

/**
 * Wizard is closed (not rendered).
 */
export const Closed: Story = {
  args: {
    isOpen: false,
    onClose: () => console.log('Close'),
    onConnect: channel => console.log('Connected:', channel),
  },
};

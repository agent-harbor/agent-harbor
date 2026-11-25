/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The theme step of first-run onboarding (specs/Design-System/Themes.md
 * THM-9f): account-linked, local only, and in a narrow (360 px) column. The
 * Storybook toolbar's Theme item draws the step in each theme; a card click
 * re-themes the whole canvas, as in the app.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { OnboardingThemeStep } from './OnboardingThemeStep';

function frame(width: string, accountLinked: boolean) {
  return (
    <div class="min-h-screen bg-surface-page p-4 text-primary">
      <div style={{ 'max-width': width }} class="mx-auto">
        <OnboardingThemeStep
          accountLinked={accountLinked}
          actions={
            <>
              <button type="button" class="btn btn-secondary">
                Back
              </button>
              <button type="button" class="btn btn-primary">
                Continue
              </button>
            </>
          }
        />
      </div>
    </div>
  );
}

const meta = {
  title: 'Onboarding/OnboardingThemeStep',
  component: OnboardingThemeStep,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof OnboardingThemeStep>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Signed in: the choice is kept for the account. */
export const Default: Story = {
  args: { accountLinked: true },
  render: () => frame('640px', true),
};

/** No account (not signed in, or a hub without preferences): saved on this computer. */
export const LocalOnly: Story = {
  args: { accountLinked: false },
  render: () => frame('640px', false),
};

/** A phone-width column: one card per row, the buttons full width, Continue first. */
export const Narrow: Story = {
  args: { accountLinked: true },
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  render: () => frame('360px', true),
};

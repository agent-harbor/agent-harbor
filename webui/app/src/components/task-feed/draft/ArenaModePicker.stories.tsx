/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ArenaModePicker and ArenaModeBadge.
 *
 * Each story demonstrates a specific state of the arena mode picker
 * as it appears at the top of the model selector dropdown.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createSignal } from 'solid-js';
import { StorybookProviders } from '../../../stories/MockProviders';
import { ArenaModePicker, ArenaModeBadge } from './ArenaModePicker';
import type { ArenaMode } from '@agent-harbor/rest-client';

// =============================================================================
// Wrapper Component (interactive for Storybook)
// =============================================================================

interface ArenaPickerStoryProps {
  initialMode: ArenaMode | null;
}

function ArenaPickerStoryView(props: ArenaPickerStoryProps) {
  const [selectedMode, setSelectedMode] = createSignal<ArenaMode | null>(props.initialMode);

  return (
    <StorybookProviders>
      <div class="w-80 rounded-lg border border-default bg-surface shadow-lg">
        {/* Arena mode picker section */}
        <ArenaModePicker
          selectedMode={selectedMode()}
          onModeChange={setSelectedMode}
          testId="arena-mode-picker"
        />

        {/* Simulated model list below */}
        <div class="px-3 py-1.5 text-xs font-semibold uppercase tracking-wider text-muted">
          Models
        </div>
        <div class="space-y-1 px-3 pb-3">
          {['Claude Opus 4.6', 'GPT-5.2', 'Gemini Ultra 2.0', 'Grok 3'].map(name => (
            <div class="flex items-center gap-2 rounded px-2 py-1.5 text-sm text-primary hover:bg-surface-elevated">
              <span>{name}</span>
            </div>
          ))}
        </div>

        {/* Show badge when mode selected */}
        {selectedMode() && (
          <div class="border-t border-default px-3 py-3">
            <p class="mb-2 text-xs text-muted">Selected badge:</p>
            <ArenaModeBadge mode={selectedMode()!} onClear={() => setSelectedMode(null)} />
          </div>
        )}
      </div>
    </StorybookProviders>
  );
}

// =============================================================================
// Stories
// =============================================================================

const meta = {
  title: 'Components/ArenaModePicker',
  component: ArenaPickerStoryView,
} satisfies Meta<typeof ArenaPickerStoryView>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  args: {
    initialMode: null,
  },
};

export const BalancedSelected: Story = {
  args: {
    initialMode: 'balanced',
  },
};

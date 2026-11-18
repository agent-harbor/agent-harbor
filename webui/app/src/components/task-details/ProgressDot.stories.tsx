/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The status dot that doubles as a progress pie (the home tree and the task
 * page's session list): every state at every fraction, at the tree's size
 * and larger.
 */

import { For } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ProgressDot, type ProgressDotTone } from './ProgressDot';

const meta = {
  title: 'Components/TaskDetails/ProgressDot',
  component: ProgressDot,
  args: { tone: 'running', fraction: 0.6 },
} satisfies Meta<typeof ProgressDot>;

export default meta;
type Story = StoryObj<typeof meta>;

const TONES: ProgressDotTone[] = ['running', 'waiting', 'failed', 'idle', 'done', 'starting'];
const FRACTIONS: (number | undefined)[] = [undefined, 0, 0.1, 0.25, 0.5, 0.6, 0.75, 0.9, 1];

/** One dot, with the controls. */
export const Default: Story = {};

/** Every state (rows) at every fraction (columns); the first column is the plain dot. */
export const AllStates: Story = {
  render: () => (
    <div class="bg-surface-page p-4 text-xs text-secondary">
      <table class="border-separate border-spacing-x-4 border-spacing-y-2">
        <thead>
          <tr>
            <th />
            <For each={FRACTIONS}>
              {f => (
                <th class="font-normal text-muted">
                  {f === undefined ? 'plain' : `${Math.round(f * 100)}%`}
                </th>
              )}
            </For>
          </tr>
        </thead>
        <tbody>
          <For each={TONES}>
            {tone => (
              <tr>
                <td class="pr-2 text-muted">{tone}</td>
                <For each={FRACTIONS}>
                  {f => (
                    <td class="text-center">
                      <ProgressDot tone={tone} fraction={f} />
                    </td>
                  )}
                </For>
              </tr>
            )}
          </For>
          <tr>
            <td class="pr-2 text-muted">12px</td>
            <For each={FRACTIONS}>
              {f => (
                <td class="text-center">
                  <ProgressDot tone="running" fraction={f} size={12} />
                </td>
              )}
            </For>
          </tr>
          <tr>
            <td class="pr-2 text-muted">24px</td>
            <For each={FRACTIONS}>
              {f => (
                <td class="text-center">
                  <ProgressDot tone="waiting" fraction={f} size={24} />
                </td>
              )}
            </For>
          </tr>
        </tbody>
      </table>
    </div>
  ),
};

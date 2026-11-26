/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The status ring that doubles as a progress indicator (the home tree and
 * the task page's session list): a coloured arc over a faint track of the
 * same hue, with an empty centre; every state at every fraction, at the
 * default 12 px and at other sizes.
 */

import { For } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import {
  ProgressDot,
  type ProgressDotTone,
} from '@agent-harbor/webui-shared/components/task-details/ProgressDot';

const meta = {
  title: 'Components/TaskDetails/ProgressDot',
  component: ProgressDot,
  args: { tone: 'running', fraction: 0.6 },
} satisfies Meta<typeof ProgressDot>;

export default meta;
type Story = StoryObj<typeof meta>;

const TONES: ProgressDotTone[] = [
  'running',
  'starting',
  'waiting',
  'stuck',
  'failed',
  'paused',
  'idle',
  'done',
  'cancelled',
];
const FRACTIONS: (number | undefined)[] = [undefined, 0, 0.1, 0.25, 0.5, 0.6, 0.75, 0.9, 1];

/** One dot, with the controls. */
export const Default: Story = {};

/** Every state (rows) at every fraction (columns); the first column is the plain ring. */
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
                  {f === undefined ? 'plain ring' : `${Math.round(f * 100)}%`}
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
            <td class="pr-2 text-muted">10px</td>
            <For each={FRACTIONS}>
              {f => (
                <td class="text-center">
                  <ProgressDot tone="running" fraction={f} size={10} />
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

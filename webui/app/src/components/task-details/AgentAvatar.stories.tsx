/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Every role's glyph on its disc at the two compact sizes (TDP-AREQ26;
 * WebUI-PRD.md, Session Breadcrumbs): `2xs` (16 px, inside a chip) and `xs`
 * (20 px, the live-agents pill). The glyph is 11 px semibold, the type floor
 * (WUI-HF-2), and `MG` or `</>` is wider than the circle: the disc widens
 * into a capsule instead of clipping. Shown in the dark and the light theme.
 */

import { For } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import {
  AgentAvatar,
  RoleDisc,
  type AvatarSize,
} from '@agent-harbor/webui-shared/components/task-details/AgentAvatar';
import {
  ROLE_GLYPH,
  ROLE_LABEL,
} from '@agent-harbor/webui-shared/components/task-details/agent-roles';
import type { SessionRole } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';

const meta = {
  title: 'Components/TaskDetails/AgentAvatar',
  parameters: { layout: 'padded' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

/** The PRD's role glyphs, in its order: MG, `</>`, RV, CO, SV, RS, PL. */
const ROLES: SessionRole[] = [
  'manager',
  'implementation',
  'reviewer',
  'coordinator',
  'supervisor',
  'research',
  'planning',
];
const SIZES: AvatarSize[] = ['2xs', 'xs'];

function RoleGlyphGrid() {
  return (
    <table class="border-separate border-spacing-x-4 border-spacing-y-2 text-xs text-secondary">
      <thead>
        <tr>
          <th class="text-left font-medium">Role</th>
          <th class="text-left font-medium">Glyph</th>
          <For each={SIZES}>{size => <th class="text-left font-medium">{`Disc, ${size}`}</th>}</For>
          <th class="text-left font-medium">Avatar, xs (the pill)</th>
        </tr>
      </thead>
      <tbody>
        <For each={ROLES}>
          {role => (
            <tr data-testid={`role-glyph-row-${role}`}>
              <td>{ROLE_LABEL[role]}</td>
              <td class="font-mono">{ROLE_GLYPH[role]}</td>
              <For each={SIZES}>
                {size => (
                  <td>
                    <RoleDisc role={role} size={size} />
                  </td>
                )}
              </For>
              <td>
                <AgentAvatar
                  agent={{ id: `story-${role}`, role, label: ROLE_LABEL[role], status: 'running' }}
                  size="xs"
                />
              </td>
            </tr>
          )}
        </For>
      </tbody>
    </table>
  );
}

/** Every role's glyph at `2xs` and `xs`, dark theme. */
export const RoleGlyphs: Story = { render: () => <RoleGlyphGrid /> };

/** The same, light theme. */
export const RoleGlyphsLight: Story = {
  globals: { theme: 'light', backgrounds: { value: 'light' } },
  render: () => <RoleGlyphGrid />,
};

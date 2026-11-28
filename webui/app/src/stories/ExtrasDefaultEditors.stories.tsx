/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the per-scope Extras default editors (EX17 / EX16).
 *
 * `ExtrasDefaultEditors` (a panel of the Settings route) reads a scope's enabled
 * set (`GET /api/v1/extensions/defaults?scope=…`) and edits it
 * (`PUT /api/v1/extensions/defaults`) through the Settings page's services. These
 * stories give it the stand-in (`stand-ins/settings.ts`), whose per-scope sets
 * the editors edit in memory, so the scope picker (`org` / `team` / `workspace`
 * / `repo`) switches the fetched set live, and a `state = disabled` entry renders
 * its EX16 remediation card in place of the normal enabled row.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ExtrasDefaultEditors } from '../pages/settings/SettingsPageView';
import { createStandInSettingsServices, type ScopeExtraDefaults } from '../stand-ins/settings';

/** The editors over the stand-in's per-scope sets. */
function editors(extraDefaults?: ScopeExtraDefaults) {
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <ExtrasDefaultEditors
        services={createStandInSettingsServices(extraDefaults ? { extraDefaults } : {})}
      />
    </div>
  );
}

export default {
  title: 'Components/Settings/ExtrasDefaultEditors',
  component: ExtrasDefaultEditors,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ExtrasDefaultEditors>;

type Story = StoryObj<typeof ExtrasDefaultEditors>;

/**
 * Default `org` scope: a healthy enabled Extra with an option override alongside a
 * disabled Extra (EX16) rendering its remediation card. Switching the scope picker
 * to `repo` swaps to that scope's set; empty scopes show the empty-state copy.
 */
export const Default: Story = { render: () => editors() };

/** A scope with no enabled Extras at any tier — the empty-state across scopes. */
export const Empty: Story = { render: () => editors({}) };

/** A disabled Extra (EX16) whose remediation was authored as a markdown file. */
export const DisabledRemediation: Story = {
  render: () =>
    editors({
      org: {
        scope: 'org',
        enabled: [
          {
            name: 'figma-wireframing',
            title: 'Figma Wireframing',
            state: 'disabled',
            affectsSessions: true,
            disabledReason: 'Removed from the offered catalog.',
            remediationFile: 'remediation/figma.md',
            remediationMarkdown:
              '## Figma Wireframing disabled\n\nThe Extra was removed by an admin. Re-add it from the Marketplace to restore the workspace panel.',
          },
        ],
      },
    }),
};

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the per-scope Extensions default editors (EX17 / EX16).
 *
 * `ExtensionsDefaultEditors` (a panel of the Settings route) reads a scope's enabled
 * set (`GET /api/v1/extensions/defaults?scope=…`) and edits it
 * (`PUT /api/v1/extensions/defaults`) through the Settings page's services. These
 * stories give it the stand-in (`stand-ins/settings.ts`), whose per-scope sets
 * the editors edit in memory, so the scope picker (`org` / `team` / `workspace`
 * / `repo`) switches the fetched set live, and a `state = disabled` entry renders
 * its EX16 remediation card in place of the normal enabled row.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ExtensionsDefaultEditors } from '../pages/settings/SettingsPageView';
import { createStandInSettingsServices, type ScopeExtensionDefaults } from '../stand-ins/settings';

/** The editors over the stand-in's per-scope sets. */
function editors(extensionDefaults?: ScopeExtensionDefaults) {
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <ExtensionsDefaultEditors
        services={createStandInSettingsServices(extensionDefaults ? { extensionDefaults } : {})}
      />
    </div>
  );
}

export default {
  title: 'Components/Settings/ExtensionsDefaultEditors',
  component: ExtensionsDefaultEditors,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ExtensionsDefaultEditors>;

type Story = StoryObj<typeof ExtensionsDefaultEditors>;

/**
 * Default `org` scope: a healthy enabled Extension with an option override alongside a
 * disabled Extension (EX16) rendering its remediation card. Switching the scope picker
 * to `repo` swaps to that scope's set; empty scopes show the empty-state copy.
 */
export const Default: Story = { render: () => editors() };

/** A scope with no enabled Extensions at any tier — the empty-state across scopes. */
export const Empty: Story = { render: () => editors({}) };

/** A disabled Extension (EX16) whose remediation was authored as a markdown file. */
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
              '## Figma Wireframing disabled\n\nThe Extension was removed by an admin. Re-add it from the Marketplace to restore the workspace panel.',
          },
        ],
      },
    }),
};

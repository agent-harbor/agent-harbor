/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5):
 * every story renders the production SettingsPageView driven by the
 * production createSettingsPageVM over the stand-in services
 * (`stand-ins/settings.ts`), in the app frame. A story is the tab the page
 * opens on.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { SettingsPageView } from '../pages/settings/SettingsPageView';
import { createSettingsPageVM, type TabId } from '../pages/settings/settings-page-vm';
import { standInServices } from '../stand-ins';
import { createStandInSettingsServices } from '../stand-ins/settings';
import { AppPageFrame } from './app-page-frame';
import { StorybookProviders } from './MockProviders';

/** The page over the stand-ins, in the app frame, as routes/(app).tsx renders it. */
function page(initialTab?: TabId) {
  const vm = createSettingsPageVM(
    standInServices(createStandInSettingsServices()),
    initialTab ? { initialTab } : {},
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Settings">
        <SettingsPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

export default {
  title: 'Pages/Settings',
  component: SettingsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof SettingsPageView>;

type Story = StoryObj<typeof SettingsPageView>;

/** All settings sections, the General tab open. */
export const Default: Story = { render: () => page() };

/** The Agent Settings tab open. */
export const AgentSettings: Story = { render: () => page('agents') };

/** The Voice tab open. */
export const VoiceSettings: Story = { render: () => page('voice') };

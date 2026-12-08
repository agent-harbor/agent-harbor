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
import { expect, userEvent, within } from 'storybook/test';

import { neverSavedBadgeFixture } from '@agent-harbor/webui-shared/viewmodel/__fixtures__/telemetry-badge';
import { testExportSuccessFixture } from '@agent-harbor/webui-shared/viewmodel/__fixtures__/telemetry-health';

import { SettingsPageView } from '../pages/settings/SettingsPageView';
import { createSettingsPageVM, type TabId } from '../pages/settings/settings-page-vm';
import { standInServices } from '../stand-ins';
import {
  createStandInSettingsServices,
  telemetryStatusNow,
  type StandInSettingsOptions,
} from '../stand-ins/settings';
import { AppPageFrame } from './app-page-frame';
import { StorybookProviders } from './MockProviders';
import { phoneStory } from './phone-frame';

/** The page over the stand-ins, in the app frame, as routes/(app).tsx renders it. */
function page(initialTab?: TabId, options: StandInSettingsOptions = {}) {
  const vm = createSettingsPageVM(
    standInServices(createStandInSettingsServices(options)),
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

/** The Keyboard Shortcuts tab open. */
export const KeyboardShortcuts: Story = { render: () => page('keyboard') };

/** The Active Agents tab open. */
export const ActiveAgents: Story = { render: () => page('active') };

/**
 * The Extensions tab: the installed Extensions (one in the default set, one clamped
 * out of it by policy) and the default editors of each scope.
 */
export const Extensions: Story = {
  render: () =>
    page('extensions', {
      extensions: {
        default: ['spec-review', 'figma-wireframing'],
        installed: ['spec-review', 'repo-guard', 'figma-wireframing'],
        clamped: ['figma-wireframing'],
      },
    }),
};

/** The Extensions tab when the hub cannot list the Extensions. */
export const ExtensionsError: Story = {
  render: () =>
    page('extensions', { extensionsError: { status: 503, detail: 'The hub is restarting.' } }),
};

/** The Telemetry tab: a configured export, every process reporting, nothing dropped. */
export const Telemetry: Story = { render: () => page('telemetry') };

/** The Telemetry tab before the status read answers. */
export const TelemetryLoading: Story = {
  render: () => page('telemetry', { telemetryStatus: 'pending' }),
};

/** The Telemetry tab for a user who is not a host administrator. */
export const TelemetryForbidden: Story = {
  render: () => page('telemetry', { telemetryStatus: { status: 403 } }),
};

/** A proxy that dropped spans and metric points, and a recorder gone stale: the alerts. */
export const TelemetryDroppedItems: Story = {
  render: () => page('telemetry', { telemetryStatus: telemetryStatusNow() }),
};

/** Self-test pressed: it runs (the button disabled) until the export answers. */
export const TelemetryTestRunning: Story = {
  render: () => page('telemetry', { telemetryTestExport: 'pending' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('telemetry-test-export-button'));
  },
};

/** Self-test failed: the collector refused the export, the checks say which failed. */
export const TelemetryTestFailed: Story = {
  render: () =>
    page('telemetry', {
      telemetryTestExport: {
        ...testExportSuccessFixture(),
        ok: false,
        accepted: false,
        exportedSpans: 0,
        exportedMetricPoints: 0,
        error: 'The collector at http://127.0.0.1:4318 refused the connection.',
      },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('telemetry-test-export-button'));
    await canvas.findByTestId('telemetry-test-export-result');
  },
};

/** The Public Badge tab: an enabled badge, its preview, snippet and organizations. */
export const PublicBadge: Story = { render: () => page('badge') };

/** A badge never saved: off, the preview says so. */
export const PublicBadgeDisabled: Story = {
  render: () => page('badge', { badgeConfig: neverSavedBadgeFixture() }),
};

/** An unsaved edit: the handle changed, Save enabled. */
export const PublicBadgeDirty: Story = {
  render: () => page('badge'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const handle = await canvas.findByTestId('telemetry-badge-handle');
    await userEvent.clear(handle);
    await userEvent.type(handle, 'harbor-team');
  },
};

/** The edit saved: the "Saved" notice. */
export const PublicBadgeSaved: Story = {
  render: () => page('badge'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const handle = await canvas.findByTestId('telemetry-badge-handle');
    await userEvent.clear(handle);
    await userEvent.type(handle, 'harbor-team');
    await userEvent.click(canvas.getByTestId('telemetry-badge-save'));
    await expect(await canvas.findByTestId('telemetry-badge-saved')).toBeTruthy();
  },
};

/** The save refused by the server. */
export const PublicBadgeSaveError: Story = {
  render: () =>
    page('badge', {
      badgeSave: { status: 422, detail: 'The handle is taken by another account.' },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const handle = await canvas.findByTestId('telemetry-badge-handle');
    await userEvent.clear(handle);
    await userEvent.type(handle, 'harbor-team');
    await userEvent.click(canvas.getByTestId('telemetry-badge-save'));
  },
};

/** Copy pressed where the clipboard refuses: the copy error. */
export const PublicBadgeCopyFailed: Story = {
  render: () => page('badge', { clipboard: 'refuses' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('telemetry-badge-copy'));
    await canvas.findByTestId('telemetry-badge-copy-error');
  },
};

/** The Notifications tab on an iPhone 13, its safe areas shown (WUI-PHONE-AREQ1). */
export const NotificationsIPhone: Story = {
  render: () => page('notifications'),
  ...phoneStory('iphone13'),
};

/** The General tab on a Pixel 7. */
export const GeneralPixel: Story = { render: () => page(), ...phoneStory('pixel7') };

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's ViewModel (WTA-AREQ3): the open tab and the services
 * the page's panels read and write through.
 */

import { createSignal } from 'solid-js';

import { t } from '@agent-harbor/webui-shared/l10n';

import type { SettingsServices } from './services';

/** The page's tabs, in their order; each label is a message, formatted where it is shown. */
export const SETTINGS_TABS = [
  { id: 'general', label: t({ comment: 'A Settings tab' })`General` },
  { id: 'voice', label: t({ comment: 'A Settings tab' })`Voice` },
  // WCALL-AREQ8 (specs/WebUI-PRD.md; settings.md SET-50): the call settings, after Voice.
  { id: 'calls', label: t({ comment: 'A Settings tab' })`Calls` },
  { id: 'notifications', label: t({ comment: 'A Settings tab' })`Notifications` },
  { id: 'keyboard', label: t`Keyboard Shortcuts` },
  { id: 'agents', label: t`Agent Settings` },
  { id: 'active', label: t`Active Agents` },
  { id: 'extensions', label: t`Extensions` },
  { id: 'capability-policy', label: t`Capability policy` },
  { id: 'telemetry', label: t({ comment: 'A Settings tab' })`Telemetry` },
  { id: 'badge', label: t`Public Badge` },
] as const;

export type TabId = (typeof SETTINGS_TABS)[number]['id'];

export interface SettingsPageOptions {
  /** The tab the page opens on; absent: General. */
  initialTab?: TabId;
}

export interface SettingsPageVM {
  activeTab: () => TabId;
  setActiveTab: (tab: TabId) => void;
  services: SettingsServices;
}

export function createSettingsPageVM(
  services: SettingsServices,
  options: SettingsPageOptions = {},
): SettingsPageVM {
  const [activeTab, setActiveTab] = createSignal<TabId>(options.initialTab ?? 'general');
  return { activeTab, setActiveTab, services };
}

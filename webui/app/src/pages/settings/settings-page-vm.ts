/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's ViewModel (WTA-AREQ3): the open tab and the services
 * the page's panels read and write through.
 */

import { createSignal } from 'solid-js';

import type { SettingsServices } from './services';

/** The page's tabs, in their order. */
export const SETTINGS_TABS = [
  { id: 'general', label: 'General' },
  { id: 'voice', label: 'Voice' },
  // WCALL-AREQ8 (specs/WebUI-PRD.md; settings.md SET-50): the call settings, after Voice.
  { id: 'calls', label: 'Calls' },
  { id: 'notifications', label: 'Notifications' },
  { id: 'keyboard', label: 'Keyboard Shortcuts' },
  { id: 'agents', label: 'Agent Settings' },
  { id: 'active', label: 'Active Agents' },
  { id: 'extensions', label: 'Extensions' },
  { id: 'capability-policy', label: 'Capability policy' },
  { id: 'telemetry', label: 'Telemetry' },
  { id: 'badge', label: 'Public Badge' },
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

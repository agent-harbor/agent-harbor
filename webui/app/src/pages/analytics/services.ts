/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the global Analytics page's ViewModel may reach (WTA-AREQ3,
 * WTA-AREQ10): the analytics reads, the platform's capabilities and viewer,
 * and the plugin panels' link to the plugin host. The route supplies the live
 * set, a story the stand-in (`stand-ins/analytics.ts`).
 */

import type { apiClient } from '../../lib/api';
import type { PlatformCapabilities, PlatformUser } from '../../contexts/PlatformContext';
import type { PluginPanelTransport } from '../../components/plugins/LivePluginPanels';

export type AnalyticsApi = Pick<
  typeof apiClient,
  'getAnalytics' | 'getPlatformAnalytics' | 'getPromptFeed' | 'getPreventedHaltLeaves'
>;

export interface AnalyticsServices {
  api: AnalyticsApi;
  capabilities: () => PlatformCapabilities;
  user: () => PlatformUser | null;
  /** The plugin panels' frames and events; absent: the live stream and endpoint. */
  pluginPanels?: PluginPanelTransport;
}

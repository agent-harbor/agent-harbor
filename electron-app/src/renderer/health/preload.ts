/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Health window's preload (M9): the page's three calls and the WebUI's motion
 * settings, nothing else. Each call
 * passes only an issue id; the main process decides what runs (`health-window.ts`).
 */

import { contextBridge, ipcRenderer } from 'electron';

contextBridge.exposeInMainWorld('agentHarborHealth', {
  snapshot: () => ipcRenderer.invoke('health:snapshot'),
  fix: (issueId: string) => ipcRenderer.invoke('health:fix', issueId),
  openSettings: (issueId: string) => ipcRenderer.invoke('health:open-settings', issueId),
  // The WebUI's motion settings (main/ui-motion.ts).
  uiMotion: () => ipcRenderer.invoke('ui:motion'),
});

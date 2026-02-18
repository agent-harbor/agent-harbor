/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { contextBridge, ipcRenderer } from 'electron';

// Expose protected methods that allow the renderer process to use
// the ipcRenderer without exposing the entire object
// Expose Agent Harbor configuration
contextBridge.exposeInMainWorld('agentHarborConfig', {
  isElectron: true,
  apiBaseUrl: process.env.WEBUI_URL || 'http://localhost:3001',
  platform: process.platform,
});

contextBridge.exposeInMainWorld('electronAPI', {
  // App information
  getAppVersion: () => ipcRenderer.invoke('get-app-version'),
  getBuildInfo: () => ipcRenderer.invoke('get-build-info'),
  getPlatform: () => ipcRenderer.invoke('get-platform'),

  // Window controls
  minimizeWindow: () => ipcRenderer.invoke('minimize-window'),
  maximizeWindow: () => ipcRenderer.invoke('maximize-window'),
  closeWindow: () => ipcRenderer.invoke('close-window'),

  // Automation shell controls (used by the hidden automation webview window)
  automationShow: () => ipcRenderer.invoke('automation-show'),
  automationHide: () => ipcRenderer.invoke('automation-hide'),
  automationCreate: (opts?: { width?: number; height?: number; show?: boolean }) =>
    ipcRenderer.invoke('automation-create', opts),
  automationLoad: (url: string) => ipcRenderer.invoke('automation-load', url),
  automationId: () => ipcRenderer.invoke('automation-id'),

  // WebUI status IPC (M2)
  /**
   * Request the current webui status from the main process.
   * @returns Promise resolving to the current WebuiStatusUpdate
   */
  requestWebuiStatus: () => ipcRenderer.invoke('webui-status-request'),

  /**
   * Request a restart of the webui subprocess.
   * @returns Promise resolving to { success: true, url: string } or { success: false, error: string }
   */
  requestWebuiRestart: () => ipcRenderer.invoke('webui-restart'),

  /**
   * Register a callback for webui status updates.
   * @param callback Function called with WebuiStatusUpdate when status changes
   * @returns Cleanup function to remove the listener
   */
  onWebuiStatusUpdate: (
    callback: (update: {
      status: 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';
      port?: number;
      error?: string;
      restartAttempt?: number;
      maxRestartAttempts?: number;
    }) => void,
  ): (() => void) => {
    const handler = (_event: Electron.IpcRendererEvent, update: any) => callback(update);
    ipcRenderer.on('webui-status-update', handler);
    // Return cleanup function
    return () => {
      ipcRenderer.removeListener('webui-status-update', handler);
    };
  },

  // Native OS Notifications (M6)
  /**
   * Trigger a native OS notification for task completion.
   * @param taskId - The identifier of the completed task (shown in notification body)
   * @param title - Optional custom title for the notification (defaults to "Task Completed")
   * @returns Promise resolving to { success: boolean, error?: string }
   */
  notifyTaskCompletion: (
    taskId: string,
    title?: string,
  ): Promise<{ success: boolean; error?: string }> =>
    ipcRenderer.invoke('notify-task-completion', taskId, title),

  // IPC communication channel (for future WebUI integration)
  send: (channel: string, data: any) => {
    // Whitelist of allowed channels
    const validChannels = [
      'webui-status-request',
      'webui-health-check',
      'notification-trigger',
      'browser-automation-request',
    ];

    if (validChannels.includes(channel)) {
      ipcRenderer.send(channel, data);
    }
  },

  receive: (channel: string, func: (...args: any[]) => void) => {
    // Whitelist of allowed channels
    const validChannels = [
      'webui-status-update',
      'webui-health-update',
      'notification-response',
      'browser-automation-response',
    ];

    if (validChannels.includes(channel)) {
      // Deliberately strip event as it includes `sender`
      ipcRenderer.on(channel, (_event, ...args) => func(...args));
    }
  },

  // Remove all listeners for a channel
  removeAllListeners: (channel: string) => {
    const validChannels = [
      'webui-status-update',
      'webui-health-update',
      'notification-response',
      'browser-automation-response',
    ];

    if (validChannels.includes(channel)) {
      ipcRenderer.removeAllListeners(channel);
    }
  },
});

// Type definitions for the exposed API (for TypeScript consumers)

/**
 * WebUI status update type matching the main process WebuiStatusUpdate interface.
 * Duplicated here for type safety in the renderer process.
 */
export interface WebuiStatusUpdate {
  status: 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';
  port?: number;
  error?: string;
  restartAttempt?: number;
  maxRestartAttempts?: number;
}

/**
 * Result of the webui restart request.
 */
export interface WebuiRestartResult {
  success: boolean;
  url?: string;
  error?: string;
}

/**
 * Result of a notification request.
 */
export interface NotificationResult {
  success: boolean;
  error?: string;
}

/**
 * Build information embedded at build time.
 */
export interface BuildInfo {
  version: string;
  gitSha: string;
  gitBranch: string;
  gitDirty: boolean;
  gitDescribe: string;
  buildTimestamp: string;
  isRelease: boolean;
}

declare global {
  interface Window {
    electronAPI: {
      getAppVersion: () => Promise<string>;
      getBuildInfo: () => Promise<BuildInfo>;
      getPlatform: () => Promise<string>;
      minimizeWindow: () => Promise<void>;
      maximizeWindow: () => Promise<void>;
      closeWindow: () => Promise<void>;
      automationShow: () => Promise<void>;
      automationHide: () => Promise<void>;
      automationCreate: (opts?: {
        width?: number;
        height?: number;
        show?: boolean;
      }) => Promise<number | null>;
      automationLoad: (url: string) => Promise<void>;
      automationId: () => Promise<number | null>;
      // WebUI status IPC (M2)
      requestWebuiStatus: () => Promise<WebuiStatusUpdate>;
      requestWebuiRestart: () => Promise<WebuiRestartResult>;
      onWebuiStatusUpdate: (callback: (update: WebuiStatusUpdate) => void) => () => void;
      // Native OS Notifications (M6)
      notifyTaskCompletion: (taskId: string, title?: string) => Promise<NotificationResult>;
      // Legacy IPC communication channel
      send: (channel: string, data: any) => void;
      receive: (channel: string, func: (...args: any[]) => void) => void;
      removeAllListeners: (channel: string) => void;
    };
  }
}

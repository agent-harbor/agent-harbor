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
  // Whether the window is in full screen (every OS hides its window controls
  // there, so the WebUI drops its window-controls safe area). Returns the
  // unsubscribe function.
  onFullScreenChange: (listener: (fullScreen: boolean) => void) => {
    const forward = (_event: unknown, fullScreen: unknown) => listener(fullScreen === true);
    ipcRenderer.on('window:full-screen', forward);
    return () => {
      ipcRenderer.removeListener('window:full-screen', forward);
    };
  },
  // The theme's top-bar colours, for the window controls overlay on Windows
  // and Linux (main/window-controls.ts validates them).
  setTitleBarColors: (colors: { color: string; symbolColor: string }) => {
    ipcRenderer.send('window:title-bar-colors', colors);
  },
});

// Notification Routing A.10a: the OS lock state and idle time for the WebUI's
// client attention report. Read-only and narrow by design (the
// Agent-Harbor-GUI owner's condition N3): powerMonitor itself is never
// exposed. `onChange` returns its unsubscribe function.
contextBridge.exposeInMainWorld('agentHarborAttention', {
  current: (): Promise<{ locked: boolean | null; idleSecs: number | null }> =>
    ipcRenderer.invoke('attention:current'),
  onChange: (listener: (state: { locked: boolean | null; idleSecs: number | null }) => void) => {
    const forward = (_event: unknown, state: { locked: boolean | null; idleSecs: number | null }) =>
      listener({ locked: state?.locked ?? null, idleSecs: state?.idleSecs ?? null });
    ipcRenderer.on('attention:changed', forward);
    return () => {
      ipcRenderer.removeListener('attention:changed', forward);
    };
  },
});

// Expose Electron APIs for onboarding wizard (M30)
contextBridge.exposeInMainWorld('electron', {
  wizardGetState: () => ipcRenderer.invoke('wizard:get-state'),
  wizardNextStep: () => ipcRenderer.invoke('wizard:next-step'),
  wizardSignIn: (server?: string) => ipcRenderer.invoke('wizard:sign-in', server),
  wizardSignInStatus: () => ipcRenderer.invoke('wizard:sign-in-status'),
  wizardSkipSignIn: () => ipcRenderer.invoke('wizard:skip-sign-in'),
  wizardSetTheme: (theme: string) => ipcRenderer.invoke('wizard:set-theme', theme),
  // The WebUI's motion settings (main/ui-motion.ts).
  uiMotion: () => ipcRenderer.invoke('ui:motion'),
  wizardSetMode: (mode: string, enabled: boolean) =>
    ipcRenderer.invoke('wizard:set-mode', mode, enabled),
  wizardPreviousStep: () => ipcRenderer.invoke('wizard:previous-step'),
  wizardSystemSetup: (installDaemon: boolean, createSymlink: boolean) =>
    ipcRenderer.invoke('wizard:system-setup', installDaemon, createSymlink),
  wizardEnableFskit: () => ipcRenderer.invoke('wizard:enable-fskit'),
  wizardFskitActivated: (activated: boolean) =>
    ipcRenderer.invoke('wizard:fskit-activated', activated),
  wizardSaveAgents: (multiplexer: string | undefined, agents: string[]) =>
    ipcRenderer.invoke('wizard:save-agents', multiplexer, agents),
  wizardImportCredentials: (agent: string, accountName: string) =>
    ipcRenderer.invoke('wizard:import-credentials', agent, accountName),
  wizardReauthProvider: (agent: string, accountName: string, browserProfile?: string) =>
    ipcRenderer.invoke('wizard:reauth-provider', agent, accountName, browserProfile),
  wizardMigrateCookies: (profilePaths: string[]) =>
    ipcRenderer.invoke('wizard:migrate-cookies', profilePaths),
  wizardSetSessionImport: (sessionImport: { enabled: boolean; agents: string[] }) =>
    ipcRenderer.invoke('wizard:set-session-import', sessionImport),
  wizardComplete: () => ipcRenderer.invoke('wizard:complete'),
  wizardClose: () => ipcRenderer.invoke('wizard:close'),
});

contextBridge.exposeInMainWorld('electronAPI', {
  // App information
  getAppVersion: () => ipcRenderer.invoke('get-app-version'),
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

  // Onboarding Wizard IPC (M30)
  wizardGetState: () => ipcRenderer.invoke('wizard:get-state'),
  wizardNextStep: () => ipcRenderer.invoke('wizard:next-step'),
  wizardSignIn: (server?: string) => ipcRenderer.invoke('wizard:sign-in', server),
  wizardSignInStatus: () => ipcRenderer.invoke('wizard:sign-in-status'),
  wizardSkipSignIn: () => ipcRenderer.invoke('wizard:skip-sign-in'),
  wizardSetTheme: (theme: string) => ipcRenderer.invoke('wizard:set-theme', theme),
  wizardSetMode: (mode: string, enabled: boolean) =>
    ipcRenderer.invoke('wizard:set-mode', mode, enabled),
  wizardPreviousStep: () => ipcRenderer.invoke('wizard:previous-step'),
  wizardSystemSetup: (installDaemon: boolean, createSymlink: boolean) =>
    ipcRenderer.invoke('wizard:system-setup', installDaemon, createSymlink),
  wizardEnableFskit: () => ipcRenderer.invoke('wizard:enable-fskit'),
  wizardFskitActivated: (activated: boolean) =>
    ipcRenderer.invoke('wizard:fskit-activated', activated),
  wizardSaveAgents: (multiplexer: string | undefined, agents: string[]) =>
    ipcRenderer.invoke('wizard:save-agents', multiplexer, agents),
  wizardImportCredentials: (agent: string, accountName: string) =>
    ipcRenderer.invoke('wizard:import-credentials', agent, accountName),
  wizardReauthProvider: (agent: string, accountName: string, browserProfile?: string) =>
    ipcRenderer.invoke('wizard:reauth-provider', agent, accountName, browserProfile),
  wizardMigrateCookies: (profilePaths: string[]) =>
    ipcRenderer.invoke('wizard:migrate-cookies', profilePaths),
  wizardSetSessionImport: (sessionImport: { enabled: boolean; agents: string[] }) =>
    ipcRenderer.invoke('wizard:set-session-import', sessionImport),
  wizardComplete: () => ipcRenderer.invoke('wizard:complete'),
  wizardClose: () => ipcRenderer.invoke('wizard:close'),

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

declare global {
  interface Window {
    electronAPI: {
      getAppVersion: () => Promise<string>;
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
      // Onboarding Wizard IPC (M30)
      wizardGetState: () => Promise<any>;
      wizardNextStep: () => Promise<any>;
      wizardSignIn: (server?: string) => Promise<any>;
      wizardSignInStatus: () => Promise<any>;
      wizardSkipSignIn: () => Promise<any>;
      wizardSetMode: (mode: string, enabled: boolean) => Promise<any>;
      wizardPreviousStep: () => Promise<any>;
      wizardSystemSetup: (installDaemon: boolean, createSymlink: boolean) => Promise<any>;
      wizardEnableFskit: () => Promise<any>;
      wizardFskitActivated: (activated: boolean) => Promise<any>;
      wizardSaveAgents: (multiplexer: string | undefined, agents: string[]) => Promise<any>;
      wizardImportCredentials: (agent: string, accountName: string) => Promise<any>;
      wizardReauthProvider: (
        agent: string,
        accountName: string,
        browserProfile?: string,
      ) => Promise<any>;
      wizardMigrateCookies: (profilePaths: string[]) => Promise<any>;
      wizardSetSessionImport: (sessionImport: {
        enabled: boolean;
        agents: string[];
      }) => Promise<any>;
      wizardComplete: () => Promise<any>;
      wizardClose: () => Promise<any>;
      // Legacy IPC communication channel
      send: (channel: string, data: any) => void;
      receive: (channel: string, func: (...args: any[]) => void) => void;
      removeAllListeners: (channel: string) => void;
    };
    electron: {
      wizardGetState: () => Promise<any>;
      uiMotion: () => Promise<{ motion: string; motionSpeed: string }>;
      wizardNextStep: () => Promise<any>;
      wizardSignIn: (server?: string) => Promise<any>;
      wizardSignInStatus: () => Promise<any>;
      wizardSkipSignIn: () => Promise<any>;
      wizardSetMode: (mode: string, enabled: boolean) => Promise<any>;
      wizardPreviousStep: () => Promise<any>;
      wizardSystemSetup: (installDaemon: boolean, createSymlink: boolean) => Promise<any>;
      wizardEnableFskit: () => Promise<any>;
      wizardFskitActivated: (activated: boolean) => Promise<any>;
      wizardSaveAgents: (multiplexer: string | undefined, agents: string[]) => Promise<any>;
      wizardImportCredentials: (agent: string, accountName: string) => Promise<any>;
      wizardReauthProvider: (
        agent: string,
        accountName: string,
        browserProfile?: string,
      ) => Promise<any>;
      wizardMigrateCookies: (profilePaths: string[]) => Promise<any>;
      wizardSetSessionImport: (sessionImport: {
        enabled: boolean;
        agents: string[];
      }) => Promise<any>;
      wizardComplete: () => Promise<any>;
      wizardClose: () => Promise<any>;
    };
  }
}

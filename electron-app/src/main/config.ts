/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Configuration management for the Agent Harbor GUI using electron-store.
 *
 * This module provides typed access to WebUI configuration options as specified
 * in the Agent-Harbor-GUI.md spec:
 * https://github.com/blocksense/agent-harbor/blob/main/specs/Agent-Harbor-GUI.md
 *
 * The configuration is persisted to disk and survives app restarts.
 */

import Store from 'electron-store';

import { parseWindowFrameSetting, type WindowFrameSetting } from './window-controls';

// ============================================================================
// Configuration Schema Types
// ============================================================================

/**
 * WebUI-specific configuration options.
 * These control the behavior of the `ah webui` subprocess.
 *
 * Note: Port configuration has been removed. Port discovery is now handled
 * entirely by `ah webui` which writes the chosen port to a PID file.
 * See Agent-Harbor-GUI.md for the PID file approach details.
 */
export interface WebuiConfig {
  /**
   * Start webui automatically on app launch.
   * When false, the user must manually start the webui.
   * @default true
   */
  autoStart: boolean;

  /**
   * Maximum milliseconds to wait for webui to become ready.
   * This includes waiting for the PID file to appear and the health check to pass.
   * @default 10000
   */
  startupTimeout: number;

  /**
   * Auto-restart the webui on unexpected exit (crash).
   * When false, the user must manually restart after crashes.
   * Only applies if we spawned the process (not if reusing an existing server).
   * @default true
   */
  restartOnCrash: boolean;

  /**
   * Maximum restart attempts before giving up.
   * After this many consecutive crashes, auto-restart is disabled.
   * @default 3
   */
  maxRestartAttempts: number;
}

/**
 * Keyboard shortcuts configuration options.
 * These control global keyboard shortcuts that work even when the app is not focused.
 */
export interface ShortcutsConfig {
  /**
   * Whether global shortcuts are enabled.
   * When false, no global shortcuts will be registered.
   * @default true
   */
  enabled: boolean;

  /**
   * Accelerator for show/hide window toggle.
   * Uses Electron's accelerator syntax.
   * @see https://www.electronjs.org/docs/latest/api/accelerator
   * @default 'CmdOrCtrl+Shift+H'
   */
  showHideWindow: string;

  /**
   * Accelerator for restart WebUI.
   * Uses Electron's accelerator syntax.
   * @see https://www.electronjs.org/docs/latest/api/accelerator
   * @default 'CmdOrCtrl+Shift+R'
   */
  restartWebui: string;
}

/**
 * CLI symlink configuration options.
 * These track whether the user has been asked about creating a /usr/local/bin/ah
 * symlink on macOS, and whether they declined.
 *
 * See CLISymlinkHelper.swift for the original SwiftUI implementation.
 */
export interface CliSymlinkConfig {
  /**
   * Whether the user has already been asked about creating the CLI symlink.
   * Prevents repeated prompts after the user responds or cancels the admin auth.
   * @default false
   */
  hasAsked: boolean;

  /**
   * Whether the user explicitly chose "Don't Ask Again".
   * When true, the symlink prompt will never appear again.
   * @default false
   */
  userDeclined: boolean;
}

/**
 * Daemon installation configuration options.
 * These track the installation state of the ah-fs-snapshots-daemon LaunchDaemon
 * on macOS.
 */
export interface DaemonConfig {
  /**
   * Whether the user has already been asked about installing the daemon.
   * Prevents repeated prompts after the user responds or cancels the admin auth.
   * @default false
   */
  installationAttempted: boolean;

  /**
   * Whether the daemon was successfully installed.
   * Set to true after successful installation and socket verification.
   * @default false
   */
  installationSucceeded: boolean;

  /**
   * Whether the user explicitly chose "Don't Ask Again" or "Not Now".
   * When true, automatic daemon prompts will be suppressed.
   * @default false
   */
  userDeclined: boolean;

  /**
   * ISO timestamp of last installation status check.
   * Used to throttle status checks and avoid hammering the filesystem.
   * @default undefined
   */
  lastCheckTime?: string;
}

/**
 * Desktop-app behaviour that is not about the `ah webui` subprocess
 * (Agent-Harbor-GUI.md § Configuration Options, the `gui` section).
 */
export interface GuiConfig {
  /**
   * Show a native notification when a pinned account becomes available
   * again or one of its windows crosses 90 % (Account-Limits-Dashboard AL21).
   * Off by default.
   * @default false
   */
  accountLimitsNotifications: boolean;

  /**
   * The accounts the operator pinned, by dashboard account id
   * (`<agent>:<name>`, e.g. `claude:work-a`). Only these are notified about.
   * @default []
   */
  pinnedAccounts: string[];

  /**
   * The main window's frame (Agent-Harbor-GUI.md § Window Management):
   * `auto` draws the whole window with the OS window controls over its top
   * bar (the Window Controls Overlay), except on a Linux tiling window
   * manager, where it keeps the native frame; `overlay` always does;
   * `native` keeps the OS title bar and controls. Read when the window is
   * created (a change applies at the next start). Another value reads as
   * `auto`.
   * @default 'auto'
   */
  windowFrame: WindowFrameSetting;
}

/**
 * Complete application configuration schema.
 * This extends as new configuration sections are added.
 */
export interface AppConfig {
  webui: WebuiConfig;
  shortcuts: ShortcutsConfig;
  cliSymlink: CliSymlinkConfig;
  daemon: DaemonConfig;
  gui: GuiConfig;
  // Window state is managed separately in index.ts for historical reasons,
  // but could be moved here in the future.
}

// ============================================================================
// Default Values
// ============================================================================

/**
 * Default WebUI configuration values as specified in Agent-Harbor-GUI.md.
 * These defaults are designed for the common use case:
 * - Auto-start the webui on app launch
 * - Auto-restart on crash for reliability
 *
 * Note: Port is no longer configurable here. The `ah webui` process handles
 * port discovery and writes it to a PID file.
 */
export const DEFAULT_WEBUI_CONFIG: WebuiConfig = {
  autoStart: true,
  startupTimeout: 10000,
  restartOnCrash: true,
  maxRestartAttempts: 3,
};

/**
 * Default CLI symlink configuration values.
 * On fresh install, neither flag is set so the user will be prompted once.
 */
export const DEFAULT_CLI_SYMLINK_CONFIG: CliSymlinkConfig = {
  hasAsked: false,
  userDeclined: false,
};

/**
 * Default daemon configuration values.
 * On fresh install, no installation has been attempted or succeeded.
 */
export const DEFAULT_DAEMON_CONFIG: DaemonConfig = {
  installationAttempted: false,
  installationSucceeded: false,
  userDeclined: false,
  lastCheckTime: undefined,
};

/** Default `gui` section: account limits notifications off, nothing pinned, the `auto` frame. */
export const DEFAULT_GUI_CONFIG: GuiConfig = {
  accountLimitsNotifications: false,
  pinnedAccounts: [],
  windowFrame: 'auto',
};

/**
 * Default keyboard shortcut configuration values.
 *
 * These defaults are chosen to:
 * - Be unlikely to conflict with common application shortcuts
 * - Be consistent across platforms (CmdOrCtrl prefix)
 * - Be memorable and related to their function (H for Hide, R for Restart)
 *
 * @see https://www.electronjs.org/docs/latest/api/accelerator
 */
export const DEFAULT_SHORTCUTS_CONFIG: ShortcutsConfig = {
  enabled: true,
  showHideWindow: 'CmdOrCtrl+Shift+H',
  restartWebui: 'CmdOrCtrl+Shift+R',
};

// ============================================================================
// Store Instance
// ============================================================================

// Singleton store instance, lazily initialized to support testing
let storeInstance: Store<AppConfig> | null = null;

/**
 * Get the electron-store instance, creating it if necessary.
 * The store is lazily initialized to allow tests to set up mocks.
 *
 * Note: In automation mode, index.ts skips store initialization entirely.
 * This function should not be called in automation mode.
 */
function getStore(): Store<AppConfig> {
  if (!storeInstance) {
    storeInstance = new Store<AppConfig>({
      name: 'config',
      // Schema defaults ensure missing keys are populated
      defaults: {
        webui: DEFAULT_WEBUI_CONFIG,
        shortcuts: DEFAULT_SHORTCUTS_CONFIG,
        cliSymlink: DEFAULT_CLI_SYMLINK_CONFIG,
        daemon: DEFAULT_DAEMON_CONFIG,
        gui: DEFAULT_GUI_CONFIG,
      },
    });
  }
  return storeInstance;
}

// ============================================================================
// Public API
// ============================================================================

/**
 * Get the complete WebUI configuration with defaults applied.
 * Missing or undefined values are replaced with defaults.
 *
 * @returns Complete WebUI configuration object
 */
export function getWebuiConfig(): WebuiConfig {
  const store = getStore();
  const storedConfig = (store.get('webui') ?? {}) as Partial<WebuiConfig>;

  // Merge with defaults to ensure all fields are present
  // This handles cases where new config options are added in app updates
  return {
    ...DEFAULT_WEBUI_CONFIG,
    ...storedConfig,
  };
}

/**
 * Get a single WebUI configuration value.
 *
 * @param key - The configuration key to retrieve
 * @returns The configuration value, or the default if not set
 */
export function getWebuiConfigValue<K extends keyof WebuiConfig>(key: K): WebuiConfig[K] {
  const store = getStore();
  const value = store.get(`webui.${key}`) as WebuiConfig[K] | undefined;

  // Return default if value is undefined
  if (value === undefined) {
    return DEFAULT_WEBUI_CONFIG[key];
  }

  return value;
}

/**
 * Update a single WebUI configuration value.
 *
 * @param key - The configuration key to update
 * @param value - The new value
 */
export function setWebuiConfigValue<K extends keyof WebuiConfig>(
  key: K,
  value: WebuiConfig[K],
): void {
  const store = getStore();
  store.set(`webui.${key}`, value);
}

/**
 * Update multiple WebUI configuration values at once.
 *
 * @param config - Partial configuration object with values to update
 */
export function setWebuiConfig(config: Partial<WebuiConfig>): void {
  const store = getStore();
  const currentConfig = getWebuiConfig();

  // Merge with current config and store
  store.set('webui', {
    ...currentConfig,
    ...config,
  });
}

/**
 * Reset WebUI configuration to default values.
 * Useful for troubleshooting or test cleanup.
 */
export function resetWebuiConfig(): void {
  const store = getStore();
  store.set('webui', DEFAULT_WEBUI_CONFIG);
}

// ============================================================================
// Shortcuts Configuration API
// ============================================================================

/**
 * Get the complete shortcuts configuration with defaults applied.
 * Missing or undefined values are replaced with defaults.
 *
 * @returns Complete shortcuts configuration object
 */
export function getShortcutsConfig(): ShortcutsConfig {
  const store = getStore();
  const storedConfig = (store.get('shortcuts') ?? {}) as Partial<ShortcutsConfig>;

  // Merge with defaults to ensure all fields are present
  // This handles cases where new config options are added in app updates
  return {
    ...DEFAULT_SHORTCUTS_CONFIG,
    ...storedConfig,
  };
}

/**
 * Get a single shortcuts configuration value.
 *
 * @param key - The configuration key to retrieve
 * @returns The configuration value, or the default if not set
 */
export function getShortcutsConfigValue<K extends keyof ShortcutsConfig>(
  key: K,
): ShortcutsConfig[K] {
  const store = getStore();
  const value = store.get(`shortcuts.${key}`) as ShortcutsConfig[K] | undefined;

  // Return default if value is undefined
  if (value === undefined) {
    return DEFAULT_SHORTCUTS_CONFIG[key];
  }

  return value;
}

/**
 * Update a single shortcuts configuration value.
 *
 * @param key - The configuration key to update
 * @param value - The new value
 */
export function setShortcutsConfigValue<K extends keyof ShortcutsConfig>(
  key: K,
  value: ShortcutsConfig[K],
): void {
  const store = getStore();
  store.set(`shortcuts.${key}`, value);
}

/**
 * Update multiple shortcuts configuration values at once.
 *
 * @param config - Partial configuration object with values to update
 */
export function setShortcutsConfig(config: Partial<ShortcutsConfig>): void {
  const store = getStore();
  const currentConfig = getShortcutsConfig();

  // Merge with current config and store
  store.set('shortcuts', {
    ...currentConfig,
    ...config,
  });
}

/**
 * Reset shortcuts configuration to default values.
 * Useful for troubleshooting or test cleanup.
 */
export function resetShortcutsConfig(): void {
  const store = getStore();
  store.set('shortcuts', DEFAULT_SHORTCUTS_CONFIG);
}

// ============================================================================
// CLI Symlink Configuration API
// ============================================================================

/**
 * Get the complete CLI symlink configuration with defaults applied.
 * Missing or undefined values are replaced with defaults.
 *
 * @returns Complete CLI symlink configuration object
 */
export function getCliSymlinkConfig(): CliSymlinkConfig {
  const store = getStore();
  const storedConfig = (store.get('cliSymlink') ?? {}) as Partial<CliSymlinkConfig>;

  // Merge with defaults to ensure all fields are present
  return {
    ...DEFAULT_CLI_SYMLINK_CONFIG,
    ...storedConfig,
  };
}

/**
 * Get a single CLI symlink configuration value.
 *
 * @param key - The configuration key to retrieve
 * @returns The configuration value, or the default if not set
 */
export function getCliSymlinkConfigValue<K extends keyof CliSymlinkConfig>(
  key: K,
): CliSymlinkConfig[K] {
  const store = getStore();
  const value = store.get(`cliSymlink.${key}`) as CliSymlinkConfig[K] | undefined;

  if (value === undefined) {
    return DEFAULT_CLI_SYMLINK_CONFIG[key];
  }

  return value;
}

/**
 * Update a single CLI symlink configuration value.
 *
 * @param key - The configuration key to update
 * @param value - The new value
 */
export function setCliSymlinkConfigValue<K extends keyof CliSymlinkConfig>(
  key: K,
  value: CliSymlinkConfig[K],
): void {
  const store = getStore();
  store.set(`cliSymlink.${key}`, value);
}

/**
 * Get the path to the configuration file on disk.
 * Useful for debugging and user documentation.
 *
 * @returns Absolute path to the config file
 */
export function getConfigPath(): string {
  const store = getStore();
  return store.path;
}

// ============================================================================
// Daemon Configuration API
// ============================================================================

/**
 * Get the complete daemon configuration with defaults applied.
 * Missing or undefined values are replaced with defaults.
 *
 * @returns Complete daemon configuration object
 */
export function getDaemonConfig(): DaemonConfig {
  const store = getStore();
  const storedConfig = (store.get('daemon') ?? {}) as Partial<DaemonConfig>;

  // Merge with defaults to ensure all fields are present
  return {
    ...DEFAULT_DAEMON_CONFIG,
    ...storedConfig,
  };
}

/**
 * Get a single daemon configuration value.
 *
 * @param key - The configuration key to retrieve
 * @returns The configuration value, or the default if not set
 */
export function getDaemonConfigValue<K extends keyof DaemonConfig>(key: K): DaemonConfig[K] {
  const store = getStore();
  const value = store.get(`daemon.${key}`) as DaemonConfig[K] | undefined;

  if (value === undefined) {
    return DEFAULT_DAEMON_CONFIG[key];
  }

  return value;
}

/**
 * Update a single daemon configuration value.
 *
 * @param key - The configuration key to update
 * @param value - The new value
 */
export function setDaemonConfigValue<K extends keyof DaemonConfig>(
  key: K,
  value: DaemonConfig[K],
): void {
  const store = getStore();
  store.set(`daemon.${key}`, value);
}

/**
 * Update multiple daemon configuration values at once.
 *
 * @param config - Partial configuration object with values to update
 */
export function setDaemonConfig(config: Partial<DaemonConfig>): void {
  const store = getStore();
  const currentConfig = getDaemonConfig();

  // Merge with current config and store
  store.set('daemon', {
    ...currentConfig,
    ...config,
  });
}

// ============================================================================
// GUI Configuration API
// ============================================================================

/**
 * Get the `gui` section with defaults applied. A value of the wrong type (a
 * hand-edited config file) reads as its default, so a typo can never turn
 * notifications on.
 */
export function getGuiConfig(): GuiConfig {
  const store = getStore();
  const stored = (store.get('gui') ?? {}) as Partial<Record<keyof GuiConfig, unknown>>;
  const pinned = stored.pinnedAccounts;
  return {
    accountLimitsNotifications:
      typeof stored.accountLimitsNotifications === 'boolean'
        ? stored.accountLimitsNotifications
        : DEFAULT_GUI_CONFIG.accountLimitsNotifications,
    pinnedAccounts: Array.isArray(pinned)
      ? pinned.filter((id): id is string => typeof id === 'string' && id.length > 0)
      : [...DEFAULT_GUI_CONFIG.pinnedAccounts],
    windowFrame: parseWindowFrameSetting(stored.windowFrame),
  };
}

/**
 * Update the `gui` section (merged into the current values).
 *
 * @param config - Partial configuration object with values to update
 */
export function setGuiConfig(config: Partial<GuiConfig>): void {
  const store = getStore();
  store.set('gui', { ...getGuiConfig(), ...config });
}

/**
 * Call `listener` when this process changes the `gui` section (an edit of
 * the config file while the app runs is read at the next start). Returns the
 * unsubscribe function.
 */
export function onGuiConfigChange(listener: () => void): () => void {
  return getStore().onDidChange('gui', () => listener());
}

// ============================================================================
// Test Utilities
// ============================================================================

/**
 * Internal test utilities for mocking the store.
 * DO NOT use in production code.
 */
export const __testUtils = {
  /**
   * Reset the store instance to allow re-initialization.
   * Call this in test cleanup to ensure a fresh store for each test.
   */
  resetStoreInstance: (): void => {
    storeInstance = null;
  },

  /**
   * Set a custom store instance for testing.
   * Allows injecting a mock store with controlled behavior.
   *
   * @param store - Mock store instance (use null to reset)
   */
  setStoreInstance: (store: Store<AppConfig> | null): void => {
    storeInstance = store;
  },

  /**
   * Get the current store instance (for inspection in tests).
   */
  getStoreInstance: (): Store<AppConfig> | null => {
    return storeInstance;
  },
};

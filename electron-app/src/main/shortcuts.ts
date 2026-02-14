/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Global Keyboard Shortcuts for Agent Harbor Electron App (M7)
 *
 * This module provides global keyboard shortcut functionality including:
 * - Show/hide window toggle (CmdOrCtrl+Shift+H by default)
 * - Restart WebUI (CmdOrCtrl+Shift+R by default)
 *
 * The shortcuts are registered at the OS level using Electron's globalShortcut API,
 * meaning they work even when the app is not focused.
 *
 * Platform considerations:
 * - CmdOrCtrl maps to Command on macOS and Control on Windows/Linux
 * - Some shortcuts may conflict with other applications; conflicts are logged but don't crash the app
 *
 * @see https://www.electronjs.org/docs/latest/api/global-shortcut
 * @see https://www.electronjs.org/docs/latest/api/accelerator
 */

import { globalShortcut } from 'electron';

// ============================================================================
// Types
// ============================================================================

/**
 * Callback interface for shortcut action handlers.
 * These are provided by the main process to connect shortcuts
 * to the appropriate application functionality.
 */
export interface ShortcutCallbacks {
  /** Called when show/hide window shortcut is triggered */
  onToggleWindow: () => void;
  /** Called when restart WebUI shortcut is triggered */
  onRestartWebui: () => void;
}

/**
 * Configuration for keyboard shortcuts.
 * Accelerator strings follow Electron's accelerator syntax.
 *
 * @see https://www.electronjs.org/docs/latest/api/accelerator
 */
export interface ShortcutsConfig {
  /** Whether global shortcuts are enabled */
  enabled: boolean;
  /** Accelerator for show/hide window toggle */
  showHideWindow: string;
  /** Accelerator for restart WebUI */
  restartWebui: string;
}

/**
 * Result of registering a single shortcut.
 */
export interface ShortcutRegistrationResult {
  /** The accelerator string that was registered */
  accelerator: string;
  /** Whether registration was successful */
  success: boolean;
  /** Error message if registration failed */
  error?: string;
}

/**
 * Result of registering all shortcuts.
 */
export interface ShortcutsRegistrationResult {
  /** Whether all shortcuts were registered successfully */
  allSuccessful: boolean;
  /** Individual results for each shortcut */
  results: {
    showHideWindow: ShortcutRegistrationResult;
    restartWebui: ShortcutRegistrationResult;
  };
}

// ============================================================================
// Default Configuration
// ============================================================================

/**
 * Default keyboard shortcut configuration.
 *
 * These defaults are chosen to:
 * - Be unlikely to conflict with common application shortcuts
 * - Be consistent across platforms (CmdOrCtrl prefix)
 * - Be memorable and related to their function (H for Hide, R for Restart)
 */
export const DEFAULT_SHORTCUTS_CONFIG: ShortcutsConfig = {
  enabled: true,
  showHideWindow: 'CmdOrCtrl+Shift+H',
  restartWebui: 'CmdOrCtrl+Shift+R',
};

// ============================================================================
// Module State
// ============================================================================

/**
 * Currently registered shortcuts.
 * Used to track what needs to be unregistered during cleanup.
 */
let registeredShortcuts: string[] = [];

/**
 * Currently stored callbacks.
 * Kept as a reference for potential re-registration.
 */
let storedCallbacks: ShortcutCallbacks | null = null;

// ============================================================================
// Public API
// ============================================================================

/**
 * Register global keyboard shortcuts.
 *
 * This function registers keyboard shortcuts at the OS level. The shortcuts
 * will work even when the application is not focused.
 *
 * If a shortcut is already registered by another application, registration
 * will fail for that shortcut, but the function will continue trying to
 * register remaining shortcuts. The result object indicates which shortcuts
 * were registered successfully.
 *
 * @param callbacks - Object containing callback functions for shortcut actions
 * @param config - Shortcuts configuration (defaults to DEFAULT_SHORTCUTS_CONFIG)
 * @returns Result object indicating success/failure for each shortcut
 *
 * @example
 * ```typescript
 * const result = registerGlobalShortcuts({
 *   onToggleWindow: () => {
 *     if (mainWindow.isVisible()) {
 *       mainWindow.hide();
 *     } else {
 *       mainWindow.show();
 *       mainWindow.focus();
 *     }
 *   },
 *   onRestartWebui: async () => {
 *     await requestRestartAhWebui();
 *   },
 * });
 *
 * if (!result.allSuccessful) {
 *   console.warn('Some shortcuts could not be registered');
 * }
 * ```
 */
export function registerGlobalShortcuts(
  callbacks: ShortcutCallbacks,
  config: ShortcutsConfig = DEFAULT_SHORTCUTS_CONFIG,
): ShortcutsRegistrationResult {
  // Store callbacks for potential re-registration
  storedCallbacks = callbacks;

  // Unregister any previously registered shortcuts to avoid conflicts
  // This is done regardless of whether shortcuts are enabled to ensure
  // that disabling shortcuts actually removes the existing registrations.
  unregisterGlobalShortcuts();

  // If shortcuts are disabled, return early with success (nothing to do)
  if (!config.enabled) {
    console.log('[shortcuts] Global shortcuts are disabled by configuration');
    return {
      allSuccessful: true,
      results: {
        showHideWindow: {
          accelerator: config.showHideWindow,
          success: true,
          error: 'Shortcuts disabled',
        },
        restartWebui: {
          accelerator: config.restartWebui,
          success: true,
          error: 'Shortcuts disabled',
        },
      },
    };
  }

  const results: ShortcutsRegistrationResult['results'] = {
    showHideWindow: registerSingleShortcut(config.showHideWindow, callbacks.onToggleWindow),
    restartWebui: registerSingleShortcut(config.restartWebui, callbacks.onRestartWebui),
  };

  const allSuccessful = results.showHideWindow.success && results.restartWebui.success;

  if (allSuccessful) {
    console.log('[shortcuts] All global shortcuts registered successfully');
  } else {
    console.warn('[shortcuts] Some shortcuts failed to register:', results);
  }

  return {
    allSuccessful,
    results,
  };
}

/**
 * Unregister all global shortcuts that were registered by this module.
 *
 * This function should be called:
 * - Before app quit (in 'will-quit' handler)
 * - Before re-registering shortcuts with different accelerators
 *
 * It is safe to call this function even if no shortcuts are registered.
 */
export function unregisterGlobalShortcuts(): void {
  if (registeredShortcuts.length === 0) {
    return;
  }

  // Unregister each shortcut we registered
  for (const accelerator of registeredShortcuts) {
    try {
      globalShortcut.unregister(accelerator);
    } catch (error) {
      // Log but don't throw - best effort cleanup
      console.warn(`[shortcuts] Failed to unregister shortcut ${accelerator}:`, error);
    }
  }

  console.log(`[shortcuts] Unregistered ${registeredShortcuts.length} global shortcuts`);
  registeredShortcuts = [];
}

/**
 * Check if a specific shortcut accelerator is currently registered by our app.
 *
 * @param accelerator - The accelerator string to check
 * @returns true if the shortcut is registered by this module
 */
export function isShortcutRegistered(accelerator: string): boolean {
  return registeredShortcuts.includes(accelerator);
}

/**
 * Get the list of currently registered shortcuts.
 *
 * @returns Array of registered accelerator strings
 */
export function getRegisteredShortcuts(): string[] {
  return [...registeredShortcuts];
}

/**
 * Check if a shortcut is registered globally (by any application).
 *
 * This uses Electron's globalShortcut.isRegistered() to check
 * if a shortcut is in use by any application (including ours).
 *
 * @param accelerator - The accelerator string to check
 * @returns true if the shortcut is registered globally
 */
export function isShortcutInUse(accelerator: string): boolean {
  try {
    return globalShortcut.isRegistered(accelerator);
  } catch {
    // If we can't check, assume it might be in use
    return true;
  }
}

// ============================================================================
// Internal Helpers
// ============================================================================

/**
 * Register a single shortcut with error handling.
 *
 * @param accelerator - The accelerator string to register
 * @param callback - The function to call when the shortcut is triggered
 * @returns Registration result
 */
function registerSingleShortcut(
  accelerator: string,
  callback: () => void,
): ShortcutRegistrationResult {
  try {
    // Try to register the shortcut
    const success = globalShortcut.register(accelerator, callback);

    if (success) {
      // Track that we registered this shortcut
      registeredShortcuts.push(accelerator);
      console.log(`[shortcuts] Registered: ${accelerator}`);
      return { accelerator, success: true };
    } else {
      // Registration failed (likely shortcut is already in use by another app)
      const error = 'Shortcut may already be in use by another application';
      console.warn(`[shortcuts] Failed to register ${accelerator}: ${error}`);
      return { accelerator, success: false, error };
    }
  } catch (err) {
    // Unexpected error during registration
    const error = err instanceof Error ? err.message : String(err);
    console.error(`[shortcuts] Error registering ${accelerator}:`, error);
    return { accelerator, success: false, error };
  }
}

// ============================================================================
// Test Utilities
// ============================================================================

/**
 * Internal utilities for testing purposes.
 * DO NOT use in production code.
 */
export const __testUtils = {
  /**
   * Reset module state (for test cleanup).
   * This unregisters all shortcuts and clears stored callbacks.
   */
  resetState: (): void => {
    unregisterGlobalShortcuts();
    storedCallbacks = null;
  },

  /**
   * Get currently stored callbacks (for testing callback registration).
   */
  getStoredCallbacks: (): ShortcutCallbacks | null => {
    return storedCallbacks;
  },

  /**
   * Get registered shortcuts array (for testing).
   */
  getRegisteredShortcutsInternal: (): string[] => {
    return registeredShortcuts;
  },

  /**
   * Manually set registered shortcuts (for testing).
   */
  setRegisteredShortcuts: (shortcuts: string[]): void => {
    registeredShortcuts = shortcuts;
  },
};

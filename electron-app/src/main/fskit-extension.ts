/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FSKit Extension Enablement Helper for macOS Electron app.
 *
 * On first launch from /Applications, this module automatically enables
 * the FSKit extension by calling the `ah` REST API endpoint which writes
 * to the enabledModules plist and signals fskit_agent to reload.
 *
 * No admin privileges or user interaction required.
 *
 * The enablement is performed only once per installation to avoid redundant
 * API calls on every app launch.
 */

import { app } from 'electron';
import Store from 'electron-store';

// ============================================================================
// Configuration Storage
// ============================================================================

interface FskitExtensionConfig {
  /** Whether we've already attempted enablement for this installation */
  hasActivated: boolean;
}

const CONFIG_DEFAULTS: FskitExtensionConfig = {
  hasActivated: false,
};

const configStore = new Store<FskitExtensionConfig>({
  name: 'fskit-extension',
  defaults: CONFIG_DEFAULTS,
});

// ============================================================================
// Public API
// ============================================================================

/**
 * Check conditions and, if appropriate, enable the FSKit extension.
 *
 * This function is a no-op when any of the following is true:
 *   - The app is running in development mode (not packaged).
 *   - The platform is not macOS.
 *   - The app is not running from /Applications/.
 *   - Enablement has already been attempted for this installation.
 *
 * Safe to call on every launch -- it exits early when no action is needed.
 */
export async function checkAndActivateFskitExtension(): Promise<void> {
  // Only relevant on macOS packaged apps launched from /Applications
  if (!app.isPackaged) {
    console.log('[fskit-extension] Skipping: app is not packaged (development mode)');
    return;
  }

  if (process.platform !== 'darwin') {
    console.log('[fskit-extension] Skipping: not macOS');
    return;
  }

  // In a packaged Electron app, app.getPath('exe') gives the full binary path,
  // e.g. /Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor.
  // Checking the prefix tells us whether the app is installed in /Applications.
  const exePath = app.getPath('exe');
  const isFromApplications = exePath.startsWith('/Applications/');
  if (!isFromApplications) {
    console.log('[fskit-extension] Skipping: app not running from /Applications/');
    return;
  }

  // Check if we've already attempted enablement
  const config = configStore.store;
  if (config.hasActivated) {
    console.log('[fskit-extension] Skipping: extension enablement already attempted');
    return;
  }

  // Enable the extension via REST API
  await enableExtension();
}

/**
 * Enable the FSKit extension by calling the ah webui REST API.
 *
 * The API endpoint calls `enable_fskit_extension()` which writes the extension
 * bundle ID to the enabledModules plist and signals fskit_agent to reload.
 * No admin privileges or user interaction required.
 */
async function enableExtension(): Promise<void> {
  console.log('[fskit-extension] Enabling FSKit extension via REST API');

  // Mark as activated before calling to avoid retry loops on rapid restart
  configStore.set('hasActivated', true);

  try {
    // The webui server runs on the default port; use the same default as WizardApiClient
    const baseUrl = process.env.WEBUI_URL || 'http://localhost:3721';
    const response = await fetch(`${baseUrl}/api/onboard/enable-fskit`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
    });

    if (!response.ok) {
      console.error(
        `[fskit-extension] REST API returned ${response.status}: ${response.statusText}`,
      );
      return;
    }

    const result = await response.json();
    if (result.success) {
      console.log(
        `[fskit-extension] Extension enabled successfully (newly_enabled: ${result.newly_enabled}, activated: ${result.activated})`,
      );
    } else {
      console.error('[fskit-extension] Enable failed:', result.error);
    }
  } catch (error) {
    console.error('[fskit-extension] Failed to enable extension:', error);
  }
}

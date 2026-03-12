/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FSKit Extension Activation Helper for macOS Electron app.
 *
 * On first launch from /Applications, this module automatically triggers
 * FSKit extension activation by invoking `ah system activate-extensions`.
 * This ensures the AgentHarborFS extension appears in System Settings and
 * can be enabled by the user.
 *
 * The activation is performed only once per installation to avoid redundant
 * system extension prompts on every app launch.
 */

import { app } from 'electron';
import { spawn } from 'child_process';
import { join } from 'path';
import Store from 'electron-store';

// ============================================================================
// Configuration Storage
// ============================================================================

interface FskitExtensionConfig {
  /** Whether we've already attempted activation for this installation */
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
// Helpers
// ============================================================================

/**
 * Resolve the path to the arch-specific system extension activator binary.
 *
 * electron-builder places extraResources in the app's `Resources/` directory.
 * We ship separate arm64 and x64 binaries and pick the one matching the
 * running process architecture.
 *
 * @returns Absolute path to the activator binary for the current architecture.
 */
function resolveActivatorBinaryPath(): string {
  const archSuffix = process.arch === 'arm64' ? 'arm64' : 'x64';
  return join(process.resourcesPath, 'cli', `activate-system-extension-${archSuffix}`);
}

// ============================================================================
// Public API
// ============================================================================

/**
 * Check conditions and, if appropriate, activate the FSKit extension.
 *
 * This function is a no-op when any of the following is true:
 *   - The app is running in development mode (not packaged).
 *   - The platform is not macOS.
 *   - The app is not running from /Applications/.
 *   - Activation has already been attempted for this installation.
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

  // Check if we've already attempted activation
  const config = configStore.store;
  if (config.hasActivated) {
    console.log('[fskit-extension] Skipping: extension activation already attempted');
    return;
  }

  // Activate the extension
  await activateExtension();
}

/**
 * Spawn the system extension activator utility to trigger FSKit extension activation.
 *
 * This runs non-blocking in the background. Success/failure is logged but
 * doesn't block app startup or show dialogs to the user.
 */
async function activateExtension(): Promise<void> {
  const activatorPath = resolveActivatorBinaryPath();
  const extensionBundleId = 'com.agentharbor.AgentHarbor.AgentHarborFS';

  console.log('[fskit-extension] Activating FSKit extension via:', activatorPath);
  console.log('[fskit-extension] Extension bundle ID:', extensionBundleId);

  // Mark as activated before spawning to avoid retry loops on rapid restart
  configStore.set('hasActivated', true);

  // Spawn the activation command
  const child = spawn(activatorPath, [extensionBundleId], {
    stdio: 'pipe',
    detached: false,
  });

  // Log output for debugging
  child.stdout?.on('data', (data: Buffer) => {
    console.log(`[fskit-extension stdout] ${data.toString().trim()}`);
  });

  child.stderr?.on('data', (data: Buffer) => {
    console.error(`[fskit-extension stderr] ${data.toString().trim()}`);
  });

  child.on('error', error => {
    console.error('[fskit-extension] Failed to spawn activation command:', error);
  });

  child.on('exit', (code, signal) => {
    if (code === 0) {
      console.log('[fskit-extension] Extension activation completed successfully');
    } else {
      console.error(
        `[fskit-extension] Extension activation exited with code ${code}, signal ${signal}`,
      );
    }
  });
}

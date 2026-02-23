/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CLI Symlink Helper for macOS Electron app (M22).
 *
 * On first launch from /Applications, this module prompts the user to create
 * a /usr/local/bin/ah symlink pointing to the arch-specific CLI binary bundled
 * inside the Electron app's resources directory.
 *
 * This is the Electron/TypeScript port of the SwiftUI CLISymlinkHelper.swift
 * that ships with the native macOS app. The behavior is identical:
 *   1. Check if /usr/local/bin/ah already exists; skip if so.
 *   2. Respect stored preferences (hasAsked / userDeclined) to avoid nagging.
 *   3. Show a three-button dialog: "Add Command" / "Not Now" / "Don't Ask Again".
 *   4. Use osascript to create the symlink with administrator privileges.
 *   5. Display success or error feedback.
 *
 * @see apps/macos/AgentHarbor/AgentHarbor/CLISymlinkHelper.swift
 */

import { app, dialog } from 'electron';
import { execSync } from 'child_process';
import { existsSync } from 'fs';
import { join } from 'path';
import {
  getCliSymlinkConfig,
  setCliSymlinkConfigValue,
} from './config';

// ============================================================================
// Constants
// ============================================================================

/** The path where the `ah` symlink is created in the user's PATH. */
const SYMLINK_PATH = '/usr/local/bin/ah';

/** The application name displayed in dialog titles. */
const APP_NAME = 'Agent Harbor';

// ============================================================================
// Helpers
// ============================================================================

/**
 * Resolve the path to the arch-specific `ah` binary inside the packaged app.
 *
 * electron-builder places extraResources in the app's `Resources/` directory.
 * We ship separate arm64 and x64 binaries and pick the one matching the
 * running process architecture.
 *
 * @returns Absolute path to the `ah` binary for the current architecture.
 */
function resolveAhBinaryPath(): string {
  const archSuffix = process.arch === 'arm64' ? 'arm64' : 'x64';
  return join(process.resourcesPath, 'cli', `ah-${archSuffix}`);
}

/**
 * Check whether `path` already exists on disk (file, symlink, or directory).
 */
function pathExists(path: string): boolean {
  try {
    return existsSync(path);
  } catch {
    return false;
  }
}

// ============================================================================
// Public API
// ============================================================================

/**
 * Check conditions and, if appropriate, prompt the user to create the
 * `/usr/local/bin/ah` symlink.
 *
 * This function is a no-op when any of the following is true:
 *   - The app is running in development mode (not packaged).
 *   - The platform is not macOS.
 *   - The app is not running from /Applications/.
 *   - The symlink already exists.
 *   - The user previously chose "Don't Ask Again".
 *   - The user has already been asked (and either completed or cancelled auth).
 *
 * Safe to call on every launch -- it exits early when no action is needed.
 */
export async function checkAndPromptForCliSymlink(): Promise<void> {
  // Only relevant on macOS packaged apps launched from /Applications
  if (!app.isPackaged) {
    console.log('[cli-symlink] Skipping: app is not packaged (development mode)');
    return;
  }

  if (process.platform !== 'darwin') {
    console.log('[cli-symlink] Skipping: not macOS');
    return;
  }

  // In a packaged Electron app, app.getPath('exe') gives the full binary path,
  // e.g. /Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor.
  // Checking the prefix tells us whether the app is installed in /Applications.
  const exePath = app.getPath('exe');
  const isFromApplications = exePath.startsWith('/Applications/');
  if (!isFromApplications) {
    console.log('[cli-symlink] Skipping: app not running from /Applications/');
    return;
  }

  // Check stored preferences
  const config = getCliSymlinkConfig();

  if (config.userDeclined) {
    console.log('[cli-symlink] Skipping: user previously chose "Don\'t Ask Again"');
    return;
  }

  // Check if the symlink already exists
  if (pathExists(SYMLINK_PATH)) {
    console.log(`[cli-symlink] Skipping: ${SYMLINK_PATH} already exists`);
    // Mark as asked so we don't re-check existence every launch
    setCliSymlinkConfigValue('hasAsked', true);
    return;
  }

  if (config.hasAsked) {
    console.log('[cli-symlink] Skipping: already asked (user may have cancelled auth)');
    return;
  }

  // Resolve the binary that the symlink will point to
  const ahPath = resolveAhBinaryPath();
  if (!pathExists(ahPath)) {
    console.log(`[cli-symlink] Skipping: CLI binary not found at ${ahPath}`);
    return;
  }

  // Show the prompt dialog
  await promptForSymlinkCreation(ahPath);
}

// ============================================================================
// Dialog & Execution
// ============================================================================

/**
 * Display a dialog asking the user whether they want the `ah` command added
 * to their PATH, then act on the response.
 *
 * Button layout mirrors the SwiftUI CLISymlinkHelper:
 *   [Add Command]  [Not Now]  [Don't Ask Again]
 *
 * @param ahPath - Absolute path to the bundled `ah` binary.
 */
async function promptForSymlinkCreation(ahPath: string): Promise<void> {
  // Electron dialog button indices:
  //   0 = "Add Command"
  //   1 = "Not Now"
  //   2 = "Don't Ask Again"
  const result = await dialog.showMessageBox({
    type: 'question',
    title: `${APP_NAME} - Add Command Line Tool?`,
    message: 'Add Command Line Tool?',
    detail:
      `Would you like to add the 'ah' command to your terminal?\n\n` +
      `This will create a symlink at:\n${SYMLINK_PATH}\n\n` +
      `You'll be asked for your password to create this symlink in /usr/local/bin.\n\n` +
      `You can skip this and run the command manually later:\n${ahPath}`,
    buttons: ['Add Command', 'Not Now', "Don't Ask Again"],
    defaultId: 0,
    cancelId: 1,
  });

  switch (result.response) {
    case 0: {
      // "Add Command" - attempt symlink creation
      setCliSymlinkConfigValue('hasAsked', true);
      createSymlink(ahPath);
      break;
    }
    case 1: {
      // "Not Now" - do NOT mark hasAsked so we can prompt again next launch
      console.log('[cli-symlink] User clicked "Not Now"');
      break;
    }
    case 2: {
      // "Don't Ask Again"
      setCliSymlinkConfigValue('hasAsked', true);
      setCliSymlinkConfigValue('userDeclined', true);
      console.log('[cli-symlink] User clicked "Don\'t Ask Again"');
      break;
    }
    default: {
      console.log(`[cli-symlink] Unexpected dialog response: ${result.response}`);
      break;
    }
  }
}

/**
 * Create the `/usr/local/bin/ah` symlink using `osascript` to request
 * administrator privileges via the standard macOS authentication dialog.
 *
 * The shell command executed with admin privileges:
 *   mkdir -p /usr/local/bin && rm -f /usr/local/bin/ah && ln -sf '<ahPath>' /usr/local/bin/ah
 *
 * If the user cancels the admin auth prompt, osascript exits with a non-zero
 * status and we log the cancellation without showing an error dialog.
 *
 * @param ahPath - Absolute path to the bundled `ah` binary.
 */
function createSymlink(ahPath: string): void {
  // The shell command to run with admin privileges.
  // Single-quotes around ahPath protect against spaces in the path.
  const shellCmd =
    `mkdir -p /usr/local/bin && rm -f '${SYMLINK_PATH}' && ln -sf '${ahPath}' '${SYMLINK_PATH}'`;

  // osascript argument: the AppleScript that requests admin privileges.
  // We escape double quotes in the shell command for the AppleScript string literal.
  const escapedCmd = shellCmd.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const osaArgs = [
    '-e',
    `do shell script "${escapedCmd}" with administrator privileges`,
  ];

  console.log('[cli-symlink] Running osascript to create symlink...');

  try {
    execSync(`osascript ${osaArgs.map(a => `'${a}'`).join(' ')}`, {
      stdio: 'pipe',
      timeout: 60_000, // generous timeout; the user may take a moment to authenticate
    });

    console.log('[cli-symlink] Symlink created successfully');

    // Show success feedback
    dialog.showMessageBox({
      type: 'info',
      title: `${APP_NAME} - Command Line Tool Added`,
      message: 'Command Line Tool Added',
      detail:
        `The 'ah' command is now available in your terminal.\n\n` +
        `Open a new terminal window and try:\n  ah --help`,
      buttons: ['OK'],
    });
  } catch (error: unknown) {
    // osascript exits with status -128 (or 1 on some macOS versions) when the
    // user clicks "Cancel" on the admin authentication dialog. We detect this
    // by checking the exit code or error message.
    const execError = error as { status?: number; stderr?: Buffer; message?: string };
    const stderr = execError.stderr?.toString() ?? '';
    const isCancelled =
      (execError.status === 1 && stderr.includes('User canceled')) ||
      stderr.includes('-128');

    if (isCancelled) {
      console.log('[cli-symlink] User cancelled admin authentication');
      return;
    }

    // Genuine error - show feedback
    const errorMessage = execError.message ?? String(error);
    console.error('[cli-symlink] Failed to create symlink:', errorMessage);

    dialog.showMessageBox({
      type: 'warning',
      title: `${APP_NAME} - Failed to Add Command`,
      message: 'Failed to Add Command',
      detail:
        `Could not create the command line symlink:\n${errorMessage}\n\n` +
        `You can create it manually by running:\n` +
        `sudo ln -sf "${ahPath}" ${SYMLINK_PATH}`,
      buttons: ['OK'],
    });
  }
}

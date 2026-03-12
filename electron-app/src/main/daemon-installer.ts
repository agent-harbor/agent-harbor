/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Daemon Installation Helper for macOS Electron app.
 *
 * On first launch from /Applications, this module prompts the user to install
 * the ah-fs-snapshots-daemon as a LaunchDaemon system service. The daemon is
 * required for chroot-based sandboxing on macOS.
 *
 * This module follows the same pattern as cli-symlink.ts, using osascript
 * to request admin privileges for installation.
 */

import { app, dialog } from 'electron';
import { execSync } from 'child_process';
import { existsSync } from 'fs';
import { join } from 'path';
import * as os from 'os';
import { getDaemonConfig, setDaemonConfigValue, setDaemonConfig } from './config';

// ============================================================================
// Constants
// ============================================================================

/** The LaunchDaemon plist path */
const PLIST_PATH = '/Library/LaunchDaemons/com.agentharbor.daemon.plist';

/** The application name displayed in dialog titles. */
const APP_NAME = 'Agent Harbor';

/** Socket check timeout in milliseconds */
const SOCKET_CHECK_TIMEOUT = 30_000; // 30 seconds

/** Socket check interval in milliseconds */
const SOCKET_CHECK_INTERVAL = 500; // 0.5 seconds

// ============================================================================
// Helpers
// ============================================================================

/**
 * Resolve the path to the arch-specific daemon binary inside the packaged app.
 *
 * electron-builder places extraResources in the app's `Resources/` directory.
 * We ship separate arm64 and x64 binaries and pick the one matching the
 * running process architecture.
 *
 * @returns Absolute path to the daemon binary for the current architecture.
 */
function resolveDaemonBinaryPath(): string {
  const archSuffix = process.arch === 'arm64' ? 'arm64' : 'x64';
  return join(process.resourcesPath, 'cli', `ah-fs-snapshots-daemon-${archSuffix}`);
}

/**
 * Get the expected daemon socket path on macOS.
 *
 * The socket is created at:
 * ~/Library/Caches/agent-harbor/run/agentfsd/ah-fs-snapshots-daemon
 *
 * @returns Absolute path to the daemon socket.
 */
function getDaemonSocketPath(): string {
  return join(os.homedir(), 'Library/Caches/agent-harbor/run/agentfsd/ah-fs-snapshots-daemon');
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

/**
 * Check if the daemon is installed and running.
 *
 * @returns true if both plist exists and socket exists, false otherwise.
 */
export async function isDaemonInstalled(): Promise<boolean> {
  const plistExists = pathExists(PLIST_PATH);
  const socketPath = getDaemonSocketPath();
  const socketExists = pathExists(socketPath);

  return plistExists && socketExists;
}

/**
 * Wait for the daemon socket to appear, indicating successful startup.
 *
 * @param timeout - Maximum time to wait in milliseconds
 * @returns true if socket appeared, false if timeout
 */
async function waitForDaemonSocket(timeout: number): Promise<boolean> {
  const socketPath = getDaemonSocketPath();
  const startTime = Date.now();

  while (Date.now() - startTime < timeout) {
    if (pathExists(socketPath)) {
      return true;
    }

    // Wait before checking again
    await new Promise(resolve => setTimeout(resolve, SOCKET_CHECK_INTERVAL));
  }

  return false;
}

// ============================================================================
// Public API
// ============================================================================

/**
 * Check conditions and, if appropriate, prompt the user to install the daemon.
 *
 * This function is a no-op when any of the following is true:
 *   - The app is running in development mode (not packaged).
 *   - The platform is not macOS.
 *   - The app is not running from /Applications/.
 *   - The daemon is already installed and running.
 *   - The user previously chose "Don't Ask Again" or "Not Now".
 *   - Installation was already attempted.
 *
 * Safe to call on every launch -- it exits early when no action is needed.
 */
export async function checkAndPromptForDaemonInstall(): Promise<void> {
  // Only relevant on macOS packaged apps launched from /Applications
  if (!app.isPackaged) {
    console.log('[daemon-installer] Skipping: app is not packaged (development mode)');
    return;
  }

  if (process.platform !== 'darwin') {
    console.log('[daemon-installer] Skipping: not macOS');
    return;
  }

  // In a packaged Electron app, app.getPath('exe') gives the full binary path,
  // e.g. /Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor.
  // Checking the prefix tells us whether the app is installed in /Applications.
  const exePath = app.getPath('exe');
  const isFromApplications = exePath.startsWith('/Applications/');
  if (!isFromApplications) {
    console.log('[daemon-installer] Skipping: app not running from /Applications/');
    return;
  }

  // Check stored preferences
  const config = getDaemonConfig();

  if (config.userDeclined) {
    console.log('[daemon-installer] Skipping: user previously declined installation');
    return;
  }

  if (config.installationAttempted && config.installationSucceeded) {
    console.log('[daemon-installer] Skipping: daemon already installed successfully');
    return;
  }

  // Check if daemon is actually running (in case it was installed manually)
  if (await isDaemonInstalled()) {
    console.log('[daemon-installer] Daemon is already installed and running');
    setDaemonConfig({
      installationAttempted: true,
      installationSucceeded: true,
      lastCheckTime: new Date().toISOString(),
    });
    return;
  }

  if (config.installationAttempted) {
    console.log('[daemon-installer] Skipping: installation already attempted');
    return;
  }

  // Resolve the binary that will be used for installation
  const daemonPath = resolveDaemonBinaryPath();
  if (!pathExists(daemonPath)) {
    console.log(`[daemon-installer] Skipping: daemon binary not found at ${daemonPath}`);
    return;
  }

  // Show the prompt dialog
  await promptForDaemonInstallation(daemonPath);
}

// ============================================================================
// Dialog & Execution
// ============================================================================

/**
 * Display a dialog asking the user whether they want to install the daemon,
 * then act on the response.
 *
 * Button layout:
 *   [Install Daemon]  [Not Now]  [Learn More]
 *
 * @param daemonPath - Absolute path to the bundled daemon binary.
 */
async function promptForDaemonInstallation(daemonPath: string): Promise<void> {
  // Electron dialog button indices:
  //   0 = "Install Daemon"
  //   1 = "Not Now"
  //   2 = "Learn More"
  const result = await dialog.showMessageBox({
    type: 'question',
    title: `${APP_NAME} - Sandbox Daemon Required`,
    message: 'Agent Harbor Requires Sandbox Daemon',
    detail:
      'Agent Harbor uses a privileged daemon to provide secure sandboxed workspaces. ' +
      'This is a one-time setup that requires your password.\n\n' +
      'The daemon:\n' +
      '• Runs in the background (started automatically by macOS)\n' +
      '• Provides isolated filesystem environments for AI agents\n' +
      '• Requires administrator privileges (similar to Docker Desktop)\n\n' +
      "You'll be asked for your password to install the daemon.",
    buttons: ['Install Daemon', 'Not Now', 'Learn More'],
    defaultId: 0,
    cancelId: 1,
  });

  switch (result.response) {
    case 0: {
      // "Install Daemon" - attempt installation
      setDaemonConfigValue('installationAttempted', true);
      await installDaemon(daemonPath);
      break;
    }
    case 1: {
      // "Not Now" - mark as declined so we don't prompt again
      setDaemonConfig({
        installationAttempted: true,
        userDeclined: true,
        lastCheckTime: new Date().toISOString(),
      });
      console.log('[daemon-installer] User clicked "Not Now"');
      break;
    }
    case 2: {
      // "Learn More" - open documentation and re-show dialog
      // TODO: Replace with actual documentation URL
      console.log('[daemon-installer] User clicked "Learn More"');
      // Re-show the dialog
      await promptForDaemonInstallation(daemonPath);
      break;
    }
    default: {
      console.log(`[daemon-installer] Unexpected dialog response: ${result.response}`);
      break;
    }
  }
}

/**
 * Install the daemon as a LaunchDaemon using `osascript` to request
 * administrator privileges via the standard macOS authentication dialog.
 *
 * The shell command executed with admin privileges:
 *   "<daemonPath>" install
 *
 * If the user cancels the admin auth prompt, osascript exits with a non-zero
 * status and we log the cancellation without showing an error dialog.
 *
 * @param daemonPath - Absolute path to the bundled daemon binary.
 */
async function installDaemon(daemonPath: string): Promise<void> {
  // The shell command to run with admin privileges.
  // Quote the path to protect against spaces.
  const shellCmd = `"${daemonPath}" install`;

  // osascript argument: the AppleScript that requests admin privileges.
  // We escape double quotes in the shell command for the AppleScript string literal.
  const escapedCmd = shellCmd.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const osaArgs = ['-e', `do shell script "${escapedCmd}" with administrator privileges`];

  console.log('[daemon-installer] Running osascript to install daemon...');

  try {
    execSync(`osascript ${osaArgs.map(a => `'${a}'`).join(' ')}`, {
      stdio: 'pipe',
      timeout: 120_000, // 2 minutes for user to authenticate
    });

    console.log('[daemon-installer] Daemon installation command completed');

    // Verify installation succeeded by waiting for socket
    console.log('[daemon-installer] Verifying daemon started...');
    const socketAppeared = await waitForDaemonSocket(SOCKET_CHECK_TIMEOUT);

    if (socketAppeared) {
      console.log('[daemon-installer] Daemon started successfully');

      // Update config
      setDaemonConfig({
        installationSucceeded: true,
        lastCheckTime: new Date().toISOString(),
      });

      // Show success feedback
      await dialog.showMessageBox({
        type: 'info',
        title: `${APP_NAME} - Daemon Installed`,
        message: 'Sandbox Daemon Installed Successfully',
        detail:
          'The Agent Harbor daemon has been installed and is running.\n\n' +
          'The daemon will start automatically when you restart your Mac.\n\n' +
          'You can now use sandbox features in Agent Harbor.',
        buttons: ['OK'],
      });
    } else {
      // Installation completed but socket didn't appear
      console.warn('[daemon-installer] Daemon socket did not appear within timeout');

      await dialog.showMessageBox({
        type: 'warning',
        title: `${APP_NAME} - Daemon Installation Incomplete`,
        message: 'Daemon Installed but Not Running',
        detail:
          'The daemon was installed but did not start within 30 seconds.\n\n' +
          'Check the logs for details:\n' +
          '  /Library/Logs/AgentHarbor/daemon-error.log\n\n' +
          'You can try restarting your Mac, or contact support if the issue persists.',
        buttons: ['OK'],
      });

      // Still mark as attempted but not succeeded
      setDaemonConfigValue('lastCheckTime', new Date().toISOString());
    }
  } catch (error: unknown) {
    // osascript exits with status -128 (or 1 on some macOS versions) when the
    // user clicks "Cancel" on the admin authentication dialog. We detect this
    // by checking the exit code or error message.
    const execError = error as { status?: number; stderr?: Buffer; message?: string };
    const stderr = execError.stderr?.toString() ?? '';
    const isCancelled =
      (execError.status === 1 && stderr.includes('User canceled')) || stderr.includes('-128');

    if (isCancelled) {
      console.log('[daemon-installer] User cancelled admin authentication');
      // Reset installationAttempted so we can prompt again next launch
      setDaemonConfigValue('installationAttempted', false);
      return;
    }

    // Genuine error - show feedback
    const errorMessage = execError.message ?? String(error);
    console.error('[daemon-installer] Failed to install daemon:', errorMessage);

    await dialog.showMessageBox({
      type: 'error',
      title: `${APP_NAME} - Installation Failed`,
      message: 'Failed to Install Daemon',
      detail:
        `Could not install the sandbox daemon:\n${errorMessage}\n\n` +
        'Troubleshooting:\n' +
        '1. Ensure Agent Harbor.app is in /Applications/\n' +
        '2. Try restarting your Mac\n' +
        '3. Check if you have sufficient disk space\n\n' +
        'You can try manual installation:\n' +
        `  sudo "${daemonPath}" install`,
      buttons: ['OK'],
    });

    // Update timestamp but don't mark as succeeded
    setDaemonConfigValue('lastCheckTime', new Date().toISOString());
  }
}

/**
 * Manually trigger daemon installation.
 * This can be called from a Settings UI button.
 *
 * @returns true if installation succeeded, false otherwise
 */
export async function manuallyInstallDaemon(): Promise<boolean> {
  const daemonPath = resolveDaemonBinaryPath();

  if (!pathExists(daemonPath)) {
    await dialog.showMessageBox({
      type: 'error',
      title: `${APP_NAME} - Installation Failed`,
      message: 'Daemon Binary Not Found',
      detail: `The daemon binary was not found at:\n${daemonPath}\n\nPlease reinstall Agent Harbor.`,
      buttons: ['OK'],
    });
    return false;
  }

  // Reset config flags to allow installation
  setDaemonConfig({
    installationAttempted: true,
    installationSucceeded: false,
    userDeclined: false,
  });

  await installDaemon(daemonPath);

  // Check if installation succeeded
  return getDaemonConfig().installationSucceeded;
}

/**
 * Manually trigger daemon uninstallation.
 * This can be called from a Settings UI button.
 *
 * @returns true if uninstallation succeeded, false otherwise
 */
export async function manuallyUninstallDaemon(): Promise<boolean> {
  const daemonPath = resolveDaemonBinaryPath();

  if (!pathExists(daemonPath)) {
    await dialog.showMessageBox({
      type: 'error',
      title: `${APP_NAME} - Uninstallation Failed`,
      message: 'Daemon Binary Not Found',
      detail: `The daemon binary was not found at:\n${daemonPath}\n\nThe daemon may already be uninstalled.`,
      buttons: ['OK'],
    });
    return false;
  }

  // Confirm with user
  const result = await dialog.showMessageBox({
    type: 'warning',
    title: `${APP_NAME} - Uninstall Daemon`,
    message: 'Uninstall Sandbox Daemon?',
    detail:
      'This will stop and remove the Agent Harbor sandbox daemon.\n\n' +
      'Sandbox features will not work until you reinstall the daemon.\n\n' +
      "You'll need to enter your password to confirm.",
    buttons: ['Uninstall', 'Cancel'],
    defaultId: 1,
    cancelId: 1,
  });

  if (result.response !== 0) {
    console.log('[daemon-installer] User cancelled uninstall');
    return false;
  }

  // Run uninstall command
  const shellCmd = `"${daemonPath}" uninstall`;
  const escapedCmd = shellCmd.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const osaArgs = ['-e', `do shell script "${escapedCmd}" with administrator privileges`];

  console.log('[daemon-installer] Running osascript to uninstall daemon...');

  try {
    execSync(`osascript ${osaArgs.map(a => `'${a}'`).join(' ')}`, {
      stdio: 'pipe',
      timeout: 60_000,
    });

    console.log('[daemon-installer] Daemon uninstalled successfully');

    // Reset config
    setDaemonConfig({
      installationAttempted: false,
      installationSucceeded: false,
      userDeclined: false,
      lastCheckTime: new Date().toISOString(),
    });

    await dialog.showMessageBox({
      type: 'info',
      title: `${APP_NAME} - Daemon Uninstalled`,
      message: 'Daemon Uninstalled Successfully',
      detail: 'The Agent Harbor daemon has been uninstalled.\n\nSandbox features are now disabled.',
      buttons: ['OK'],
    });

    return true;
  } catch (error: unknown) {
    const execError = error as { status?: number; stderr?: Buffer; message?: string };
    const stderr = execError.stderr?.toString() ?? '';
    const isCancelled =
      (execError.status === 1 && stderr.includes('User canceled')) || stderr.includes('-128');

    if (isCancelled) {
      console.log('[daemon-installer] User cancelled admin authentication');
      return false;
    }

    const errorMessage = execError.message ?? String(error);
    console.error('[daemon-installer] Failed to uninstall daemon:', errorMessage);

    await dialog.showMessageBox({
      type: 'error',
      title: `${APP_NAME} - Uninstallation Failed`,
      message: 'Failed to Uninstall Daemon',
      detail: `Could not uninstall the daemon:\n${errorMessage}`,
      buttons: ['OK'],
    });

    return false;
  }
}

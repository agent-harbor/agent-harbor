/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Wizard window management
 *
 * Creates and manages the dedicated onboarding wizard window.
 */

import { BrowserWindow, ipcMain } from 'electron';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { WizardStateManager, type BrowserProfileBody } from './wizard-state';
import { WizardApiClient } from './wizard-api-client';
import { knownAccountTheme } from './step-plan';

// ES module equivalent of __dirname
const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

let wizardWindow: BrowserWindow | null = null;
const stateManager = new WizardStateManager();
const apiClient = new WizardApiClient();

/**
 * The local browser profiles, or none when the server cannot list them.
 *
 * Listing them is what decides whether the browser step runs, and a server
 * that cannot (no endpoint, a multi-tenant deployment refusing it) has nothing
 * the step could migrate either, so a failure skips the step instead of
 * failing the wizard.
 */
async function browserProfilesOrNone(): Promise<BrowserProfileBody[]> {
  try {
    return await apiClient.browserProfiles();
  } catch (error) {
    console.warn('[wizard] Browser profiles unavailable; the browser step is skipped:', error);
    return [];
  }
}

/**
 * Create the wizard window
 */
export async function createWizardWindow(): Promise<BrowserWindow> {
  // If window already exists, focus it
  if (wizardWindow && !wizardWindow.isDestroyed()) {
    wizardWindow.focus();
    return wizardWindow;
  }

  const wizardHtmlPath = join(__dirname, 'renderer/onboarding/index.html');

  wizardWindow = new BrowserWindow({
    width: 700,
    height: 550,
    resizable: false,
    minimizable: false,
    maximizable: false,
    fullscreenable: false,
    title: 'Agent Harbor Setup',
    webPreferences: {
      preload: join(__dirname, 'renderer/preload.mjs'),
      nodeIntegration: false,
      contextIsolation: true,
    },
  });

  // Load the wizard HTML
  await wizardWindow.loadFile(wizardHtmlPath);

  // Handle window close
  wizardWindow.on('closed', () => {
    wizardWindow = null;
  });

  return wizardWindow;
}

/**
 * Show the wizard window
 */
export async function showWizard(): Promise<void> {
  // Get current status from API
  const status = await apiClient.getStatus();

  // Check if wizard should be shown
  if (!stateManager.shouldShowWizard(status)) {
    console.log('[wizard] Wizard already completed, skipping');
    return;
  }

  // Initialize wizard state
  await stateManager.initialize(
    status,
    await browserProfilesOrNone(),
    await apiClient.getAccountTheme(),
  );

  // Create and show window
  await createWizardWindow();
}

/**
 * Close the wizard window
 */
export function closeWizard(): void {
  if (wizardWindow && !wizardWindow.isDestroyed()) {
    wizardWindow.close();
  }
}

/**
 * Check if wizard should be shown on first launch
 */
export async function shouldShowWizardOnLaunch(): Promise<boolean> {
  try {
    const status = await apiClient.getStatus();
    return stateManager.shouldShowWizard(status);
  } catch (error) {
    console.error('[wizard] Failed to check if wizard should be shown:', error);
    return false;
  }
}

/**
 * Setup IPC handlers for wizard communication
 */
export function setupWizardIpcHandlers(): void {
  // Get initial wizard state
  ipcMain.handle('wizard:get-state', async () => {
    try {
      const status = await apiClient.getStatus();
      const browserProfiles = await browserProfilesOrNone();
      const state = await stateManager.initialize(
        status,
        browserProfiles,
        await apiClient.getAccountTheme(),
      );
      return { success: true, state, status, browserProfiles };
    } catch (error) {
      console.error('[wizard] Failed to get state:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Fleet-Connect M6: the two onboarding decisions.

  ipcMain.handle('wizard:sign-in', async (_event, server?: string) => {
    // The answer is the code to show while the grant is pending, not the
    // outcome: whether the machine signed in is learned by polling
    // `wizard:sign-in-status`.
    const prompt = await apiClient.signIn(server);
    stateManager.updateState({ signInAttempted: true });
    return prompt;
  });

  ipcMain.handle('wizard:sign-in-status', async () => {
    const connection = await apiClient.signInStatus();
    // Recorded as soon as it is known, so a wizard closed during the vault
    // pull resumes knowing the machine is signed in.
    if (connection.signedIn) {
      stateManager.updateState({
        signedIn: true,
        ...(connection.vaultSync
          ? {
              vaultSynced: connection.vaultSync.synced,
              syncedAgents: connection.vaultSync.syncedAgents,
              syncedServices: connection.vaultSync.syncedServices,
            }
          : {}),
      });
    }
    return connection;
  });

  ipcMain.handle('wizard:skip-sign-in', async () => {
    // Recorded so the next run does not ask again. Skipping is never
    // penalized: everything local keeps working.
    stateManager.updateState({ signInAttempted: true, signInSkipped: true });
    return stateManager.getState();
  });

  ipcMain.handle('wizard:set-mode', async (_event, mode: string, enabled: boolean) => {
    const modes = await apiClient.setMode(mode, enabled);
    // Record what the machine REPORTS, not what was asked for: a mode it
    // refused must not read back as on.
    stateManager.updateState({
      autostartEnabled: modes.autostart.enabled,
      acceptRemoteTasksEnabled: modes.acceptRemoteTasks.enabled,
      autostartAvailable: modes.autostart.available,
      acceptRemoteTasksAvailable: modes.acceptRemoteTasks.available,
    });
    return modes;
  });

  // The Theme step's choice (User-Onboarding.md § Step 3: Theme): kept in the
  // run's state, so the wizard stays drawn in it, and written to the account
  // best-effort (Themes.md THM-8f: a failure never holds the wizard).
  ipcMain.handle('wizard:set-theme', async (_event, theme: string) => {
    try {
      if (!knownAccountTheme(theme)) {
        return { success: false, error: `Unknown theme: ${String(theme)}` };
      }
      stateManager.updateState({ themeSetting: theme });
      const saved = await apiClient.setAccountTheme(theme);
      if (saved) stateManager.updateState({ accountTheme: theme });
      else console.warn('[wizard] The theme was not written to the account; it stays local');
      return { success: true, savedToAccount: saved, state: stateManager.getState() };
    } catch (error) {
      console.error('[wizard] Failed to save the theme:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Navigate to next step
  ipcMain.handle('wizard:next-step', async () => {
    try {
      const state = stateManager.getState();
      if (!state) {
        throw new Error('Wizard not initialized');
      }

      const nextStep = stateManager.getNextStep(state.currentStep, state);
      if (!nextStep) {
        return { success: false, error: 'No next step available' };
      }

      stateManager.updateState({ currentStep: nextStep });
      // The whole state, so the renderer sees what the step just saved (the
      // agent selection the completion screen lists, for one).
      return { success: true, step: nextStep, state: stateManager.getState() };
    } catch (error) {
      console.error('[wizard] Failed to navigate to next step:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Navigate to previous step
  ipcMain.handle('wizard:previous-step', async () => {
    try {
      const state = stateManager.getState();
      if (!state) {
        throw new Error('Wizard not initialized');
      }

      const prevStep = stateManager.getPreviousStep(state.currentStep, state);
      if (!prevStep) {
        return { success: false, error: 'No previous step available' };
      }

      stateManager.updateState({ currentStep: prevStep });
      // The whole state, so the renderer sees what the step just saved (the
      // agent selection the completion screen lists, for one).
      return { success: true, step: prevStep, state: stateManager.getState() };
    } catch (error) {
      console.error('[wizard] Failed to navigate to previous step:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Perform system setup
  ipcMain.handle(
    'wizard:system-setup',
    async (_, installDaemon: boolean, createSymlink: boolean) => {
      try {
        const result = await apiClient.systemSetup({
          install_daemon: installDaemon,
          create_cli_symlink: createSymlink,
        });

        stateManager.updateState({
          daemonInstallAttempted: installDaemon,
          daemonInstallSucceeded: result.daemon_installed,
          cliSymlinkAttempted: createSymlink,
          cliSymlinkSucceeded: result.cli_symlink_created,
        });

        return { success: true, result };
      } catch (error) {
        console.error('[wizard] System setup failed:', error);
        return {
          success: false,
          error: error instanceof Error ? error.message : 'Unknown error',
        };
      }
    },
  );

  // Enable FSKit extension via REST API
  ipcMain.handle('wizard:enable-fskit', async () => {
    try {
      return await apiClient.enableFskit();
    } catch (error) {
      console.error('[wizard] Failed to enable FSKit extension:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Update FSKit activation status
  ipcMain.handle('wizard:fskit-activated', async (_, activated: boolean) => {
    try {
      stateManager.updateState({
        fskitActivationAttempted: true,
        fskitActivated: activated,
      });
      return { success: true };
    } catch (error) {
      console.error('[wizard] Failed to update FSKit status:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Save agent selections
  ipcMain.handle(
    'wizard:save-agents',
    async (_, multiplexer: string | undefined, agents: string[]) => {
      try {
        const result = await apiClient.selectTools({
          multiplexer,
          agents,
        });

        stateManager.updateState({
          selectedAgents: agents,
          selectedMultiplexer: multiplexer,
          agentSetupComplete: true,
        });

        return { success: true, result };
      } catch (error) {
        console.error('[wizard] Failed to save agent selections:', error);
        return {
          success: false,
          error: error instanceof Error ? error.message : 'Unknown error',
        };
      }
    },
  );

  // Import credentials
  ipcMain.handle('wizard:import-credentials', async (_, agent: string, accountName: string) => {
    try {
      const result = await apiClient.importCredentials({
        agent,
        account_name: accountName,
      });

      return { success: true, result };
    } catch (error) {
      console.error('[wizard] Failed to import credentials:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Re-authenticate an agent through its provider's web login
  ipcMain.handle(
    'wizard:reauth-provider',
    async (_, agent: string, accountName: string, browserProfile?: string) => {
      try {
        const result = await apiClient.reauthProvider({
          agent,
          account_name: accountName,
          browser_profile: browserProfile,
        });
        return { success: true, result };
      } catch (error) {
        console.error('[wizard] Failed to authenticate agent:', error);
        return {
          success: false,
          error: error instanceof Error ? error.message : 'Unknown error',
        };
      }
    },
  );

  // Migrate the unsynced AI sessions of the chosen local browser profiles
  ipcMain.handle('wizard:migrate-cookies', async (_, profilePaths: string[]) => {
    try {
      const result = await apiClient.migrateCookies(profilePaths);
      return { success: true, result };
    } catch (error) {
      console.error('[wizard] Failed to migrate browser sessions:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Persist third-party session import preference from Advanced settings
  ipcMain.handle(
    'wizard:set-session-import',
    async (_, sessionImport: { enabled: boolean; agents: string[] }) => {
      try {
        stateManager.updateState({
          sessionImport: {
            enabled: Boolean(sessionImport?.enabled),
            agents: Array.isArray(sessionImport?.agents) ? [...sessionImport.agents] : [],
          },
        });
        return { success: true, state: stateManager.getState() };
      } catch (error) {
        console.error('[wizard] Failed to save session import settings:', error);
        return {
          success: false,
          error: error instanceof Error ? error.message : 'Unknown error',
        };
      }
    },
  );

  // Mark wizard as complete
  ipcMain.handle('wizard:complete', async () => {
    try {
      const sessionImport = stateManager.getState()?.sessionImport;
      const result = await apiClient.complete(sessionImport);
      stateManager.markComplete();
      return { success: true, result };
    } catch (error) {
      console.error('[wizard] Failed to mark wizard complete:', error);
      return {
        success: false,
        error: error instanceof Error ? error.message : 'Unknown error',
      };
    }
  });

  // Close wizard window
  ipcMain.handle('wizard:close', async () => {
    closeWizard();
    return { success: true };
  });
}

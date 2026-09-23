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
import { WizardStateManager } from './wizard-state';
import { WizardApiClient } from './wizard-api-client';

// ES module equivalent of __dirname
const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

let wizardWindow: BrowserWindow | null = null;
const stateManager = new WizardStateManager();
const apiClient = new WizardApiClient();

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
  await stateManager.initialize(status);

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
      const state = await stateManager.initialize(status);
      return { success: true, state, status };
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
    const connection = await apiClient.signIn(server);
    stateManager.updateState({
      signInAttempted: true,
      signedIn: connection.signedIn,
    });
    return connection;
  });

  ipcMain.handle('wizard:sign-in-status', async () => apiClient.signInStatus());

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
      return { success: true, step: nextStep };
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
      return { success: true, step: prevStep };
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

  // Mark wizard as complete
  ipcMain.handle('wizard:complete', async () => {
    try {
      await apiClient.complete();
      stateManager.markComplete();
      return { success: true };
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

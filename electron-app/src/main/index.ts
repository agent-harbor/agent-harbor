/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { app, BrowserWindow, ipcMain } from 'electron';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import Store from 'electron-store';
import guiCore from '@agent-harbor/gui-core';
import { automationShell } from './browser-automation/automation-shell';
import { startAutomationRpcServer } from './automation-rpc';
import {
  startAhWebui,
  stopAhWebui,
  onStatusUpdate,
  getWebuiStatus,
  requestRestartAhWebui,
} from './ah-webui-subprocess';
import {
  getWebuiConfig,
  getWebuiConfigValue,
  setWebuiConfigValue,
  resetWebuiConfig,
  type WebuiConfig,
} from './config';
const { helloFromRust, getPlatform } = guiCore;

// Expose automation shell for Playwright-driven automation (used by JS driver)
(globalThis as any).automationShell = automationShell;

// ES module equivalent of __dirname
const __dirname = dirname(fileURLToPath(import.meta.url));

// Check for automation mode flag
// When --automation-mode is present, the app runs as an RPC server over stdio
// and does not create the normal GUI window.
const isAutomationMode = process.argv.includes('--automation-mode');

// Parse profile path from command line for automation mode
// Format: --profile-path=/path/to/profile
function getProfilePathFromArgs(): string | null {
  const profileArg = process.argv.find(arg => arg.startsWith('--profile-path='));
  if (profileArg) {
    return profileArg.substring('--profile-path='.length);
  }
  return null;
}

// Initialize electron-store for persistent configuration (skip in automation mode)
let store: Store | null = null;
if (!isAutomationMode) {
  store = new Store();
}

// Keep a global reference of the window object
let mainWindow: BrowserWindow | null = null;

// Application constants
const APP_NAME = 'Agent Harbor';
const WINDOW_WIDTH = 1200;
const WINDOW_HEIGHT = 800;

// Window state management
interface WindowState {
  width: number;
  height: number;
  x?: number;
  y?: number;
  isMaximized: boolean;
}

function saveWindowState(window: BrowserWindow): void {
  if (!store) return; // Skip in automation mode

  const bounds = window.getBounds();
  const isMaximized = window.isMaximized();

  const state: WindowState = {
    width: bounds.width,
    height: bounds.height,
    x: bounds.x,
    y: bounds.y,
    isMaximized,
  };

  store.set('windowState', state);
}

function restoreWindowState(): WindowState | null {
  if (!store) return null; // Skip in automation mode
  return store.get('windowState') as WindowState | null;
}

function createMainWindow(): void {
  // Restore previous window state
  const windowState = restoreWindowState();

  // Create the browser window
  mainWindow = new BrowserWindow({
    width: windowState?.width || WINDOW_WIDTH,
    height: windowState?.height || WINDOW_HEIGHT,
    x: windowState?.x,
    y: windowState?.y,
    title: APP_NAME,
    titleBarStyle: process.platform === 'darwin' ? 'hiddenInset' : 'default',
    webPreferences: {
      nodeIntegration: false,
      contextIsolation: true,
      preload: join(__dirname, 'renderer/preload.mjs'),
    },
    show: false, // Don't show until ready-to-show
  });

  // Restore maximized state
  if (windowState?.isMaximized) {
    mainWindow.maximize();
  }

  // Load the WebUI
  // Priority: WEBUI_URL env var > ah webui subprocess (if autoStart enabled) > waiting page
  const loadWebUI = async () => {
    let webuiUrl: string | null = null;

    if (process.env.WEBUI_URL) {
      // Development override: use provided URL (e.g., mock server)
      webuiUrl = process.env.WEBUI_URL;
      console.log(`[main] Using WEBUI_URL override: ${webuiUrl}`);
    } else {
      // Check if autoStart is enabled in config
      const autoStart = getWebuiConfigValue('autoStart');

      if (!autoStart) {
        // AutoStart disabled - show waiting page with manual start option
        console.log('[main] WebUI autoStart is disabled, showing waiting page');
        if (mainWindow) {
          mainWindow.loadURL(`data:text/html,
            <html>
              <head><title>${APP_NAME}</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center;">
                <h1>${APP_NAME}</h1>
                <p>WebUI auto-start is disabled.</p>
                <p>Use the menu or IPC to start the WebUI manually.</p>
                <p style="margin-top: 20px; color: #666;">
                  <em>To enable auto-start, set <code>webui.autoStart: true</code> in config.</em>
                </p>
              </body>
            </html>
          `);
        }
        return;
      }

      // Production: start ah webui subprocess
      try {
        console.log('[main] Starting ah webui subprocess...');
        webuiUrl = await startAhWebui();
        console.log(`[main] WebUI ready at: ${webuiUrl}`);
      } catch (error) {
        console.error('[main] Failed to start ah webui:', error);
        // Show error page
        if (mainWindow) {
          mainWindow.loadURL(`data:text/html,
            <html>
              <head><title>${APP_NAME} - Error</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center;">
                <h1>${APP_NAME}</h1>
                <p style="color: red;">Failed to start the WebUI server</p>
                <p><em>The bundled 'ah' binary could not be started.</em></p>
                <pre style="text-align: left; background: #f5f5f5; padding: 10px; max-width: 600px; margin: 20px auto; overflow-x: auto;">${error}</pre>
                <p style="margin-top: 20px;">
                  <strong>Troubleshooting:</strong><br>
                  - Ensure the app is properly installed<br>
                  - Check Console.app for detailed error logs<br>
                  - Try running 'ah webui' from Terminal
                </p>
              </body>
            </html>
          `);
        }
        return;
      }
    }

    // Load the WebUI URL
    if (webuiUrl) {
      mainWindow?.loadURL(webuiUrl).catch(err => {
        console.error('Failed to load WebUI:', err);
        if (mainWindow) {
          mainWindow.loadURL(`data:text/html,
            <html>
              <head><title>${APP_NAME} - Error</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center;">
                <h1>${APP_NAME}</h1>
                <p style="color: red;">Failed to load WebUI from ${webuiUrl}</p>
                <p><em>The server started but the page could not be loaded.</em></p>
                <pre style="text-align: left; background: #f5f5f5; padding: 10px;">${err}</pre>
              </body>
            </html>
          `);
        }
      });
    }
  };

  loadWebUI();

  // Show window when ready to prevent visual flash
  mainWindow.once('ready-to-show', () => {
    if (mainWindow) {
      mainWindow.show();
    }
  });

  // Handle window state changes
  mainWindow.on('resize', () => {
    if (mainWindow && !mainWindow.isMaximized()) {
      saveWindowState(mainWindow);
    }
  });

  mainWindow.on('move', () => {
    if (mainWindow && !mainWindow.isMaximized()) {
      saveWindowState(mainWindow);
    }
  });

  mainWindow.on('maximize', () => {
    if (mainWindow) {
      saveWindowState(mainWindow);
    }
  });

  mainWindow.on('unmaximize', () => {
    if (mainWindow) {
      saveWindowState(mainWindow);
    }
  });

  // Handle window closed
  mainWindow.on('closed', () => {
    mainWindow = null;
  });

  // Open DevTools in development
  if (process.env.NODE_ENV === 'development') {
    mainWindow.webContents.openDevTools();
  }
}

// Test native addon functionality on startup (skip verbose logging in automation mode)
if (!isAutomationMode) {
  console.log('Testing native addon...');
  try {
    const helloMessage = helloFromRust();
    const rustPlatform = getPlatform();
    console.log('Native addon test:', { helloMessage, rustPlatform });
  } catch (error) {
    console.error('Native addon test failed:', error);
  }
}

// IPC handlers for renderer process communication
ipcMain.handle('get-app-version', () => {
  return app.getVersion();
});

ipcMain.handle('get-platform', () => {
  return process.platform;
});

ipcMain.handle('test-native-addon', () => {
  try {
    return {
      success: true,
      helloMessage: helloFromRust(),
      rustPlatform: getPlatform(),
    };
  } catch (error) {
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

ipcMain.handle('minimize-window', () => {
  if (mainWindow) {
    mainWindow.minimize();
  }
});

ipcMain.handle('maximize-window', () => {
  if (mainWindow) {
    if (mainWindow.isMaximized()) {
      mainWindow.unmaximize();
    } else {
      mainWindow.maximize();
    }
  }
});

ipcMain.handle('close-window', () => {
  if (mainWindow) {
    mainWindow.close();
  }
});

// Automation window IPC: show/hide the hidden automation shell used by Playwright
ipcMain.handle('automation-show', async () => {
  await automationShell.ensureWindow({ show: true });
  automationShell.show();
});

ipcMain.handle('automation-hide', () => {
  automationShell.hide();
});

ipcMain.handle(
  'automation-create',
  async (_evt, opts: { width?: number; height?: number; show?: boolean }) => {
    const win = await automationShell.ensureWindow(opts);
    return win.id;
  },
);

ipcMain.handle('automation-load', async (_evt, url: string) => {
  await automationShell.loadTarget(url);
});

ipcMain.handle('automation-id', () => automationShell.id());

// ============================================================================
// WebUI Configuration IPC Handlers (M3)
// ============================================================================

/**
 * Handle renderer request for complete webui configuration.
 * Returns all webui settings with defaults applied.
 */
ipcMain.handle('webui-config-get', () => {
  try {
    return { success: true, config: getWebuiConfig() };
  } catch (error) {
    console.error('[main] Failed to get webui config:', error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

/**
 * Handle renderer request to get a single webui config value.
 * @param key - The config key to retrieve
 */
ipcMain.handle('webui-config-get-value', (_evt, key: keyof WebuiConfig) => {
  try {
    return { success: true, value: getWebuiConfigValue(key) };
  } catch (error) {
    console.error(`[main] Failed to get webui config value '${key}':`, error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

/**
 * Handle renderer request to set a single webui config value.
 * @param key - The config key to update
 * @param value - The new value
 */
ipcMain.handle(
  'webui-config-set-value',
  <K extends keyof WebuiConfig>(_evt: unknown, key: K, value: WebuiConfig[K]) => {
    try {
      setWebuiConfigValue(key, value);
      console.log(`[main] WebUI config '${key}' set to:`, value);
      return { success: true };
    } catch (error) {
      console.error(`[main] Failed to set webui config value '${key}':`, error);
      return {
        success: false,
        error: error instanceof Error ? error.message : String(error),
      };
    }
  },
);

/**
 * Handle renderer request to reset webui config to defaults.
 */
ipcMain.handle('webui-config-reset', () => {
  try {
    resetWebuiConfig();
    console.log('[main] WebUI config reset to defaults');
    return { success: true, config: getWebuiConfig() };
  } catch (error) {
    console.error('[main] Failed to reset webui config:', error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

// ============================================================================
// WebUI Status IPC Handlers (M2)
// ============================================================================

/**
 * Handle renderer request for current webui status.
 * Returns the current status from the subprocess manager.
 */
ipcMain.handle('webui-status-request', () => {
  return getWebuiStatus();
});

/**
 * Handle renderer request to restart the webui subprocess.
 * Returns the new URL on success, or throws on error.
 */
ipcMain.handle('webui-restart', async () => {
  try {
    const url = await requestRestartAhWebui();
    return { success: true, url };
  } catch (error) {
    console.error('[main] WebUI restart failed:', error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

/**
 * Subscribe to webui status updates and forward them to all renderer windows.
 * This is set up once at module load time (skip in automation mode).
 */
if (!isAutomationMode) {
  onStatusUpdate(update => {
    // Forward status updates to all open BrowserWindows
    for (const window of BrowserWindow.getAllWindows()) {
      if (!window.isDestroyed()) {
        window.webContents.send('webui-status-update', update);
      }
    }
  });
}

// App event handlers
app.whenReady().then(async () => {
  if (isAutomationMode) {
    // Automation mode: set profile path if provided, then start RPC server
    const profilePath = getProfilePathFromArgs();
    if (profilePath) {
      // Set user data path for profile isolation before any windows are created
      // This ensures all Electron storage (cookies, localStorage, etc.) is isolated
      app.setPath('userData', profilePath);
    }

    // Start the JSON-RPC server over stdio
    try {
      await startAutomationRpcServer();
      // Server is now running and listening on stdin
    } catch (error) {
      console.error('[Automation Mode] Failed to start RPC server:', error);
      app.quit();
    }
  } else {
    // Normal mode: create the main window
    createMainWindow();

    app.on('activate', () => {
      // On macOS it's common to re-create a window in the app when the
      // dock icon is clicked and there are no other windows open
      if (BrowserWindow.getAllWindows().length === 0) {
        createMainWindow();
      }
    });
  }
});

// Quit when all windows are closed, except on macOS
// In automation mode, we stay alive even with no windows (RPC server keeps running)
app.on('window-all-closed', () => {
  if (!isAutomationMode && process.platform !== 'darwin') {
    app.quit();
  }
});

// Clean up ah webui subprocess before quitting
app.on('before-quit', () => {
  console.log('[main] App quitting, stopping ah webui subprocess...');
  stopAhWebui();
});

// Also handle will-quit for extra safety
app.on('will-quit', () => {
  stopAhWebui();
});

// Security: Prevent new window creation
app.on('web-contents-created', (_event, contents) => {
  contents.setWindowOpenHandler(() => {
    // Prevent new window creation
    return { action: 'deny' };
  });
});

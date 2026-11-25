/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Health window and its IPC (M9, HLTH-AREQ3; `specs/Agent-Harbor-GUI.md` § "Health
 * Page"). A local renderer window like the onboarding wizard, not a WebUI route: it must
 * open when the daemon is stopped, unreachable or of another build.
 *
 * The IPC surface is three calls, each validated here:
 * - `health:snapshot` runs `ah health --checks all --json`;
 * - `health:fix` takes an issue id and runs that issue's allow-listed fix;
 * - `health:open-settings` opens the System Settings pane of a listed issue's fix.
 * The renderer never names a command. Only the window's own web contents may call them.
 */

import { BrowserWindow, app, ipcMain, shell } from 'electron';
import type { IpcMainEvent, IpcMainInvokeEvent } from 'electron';
import { appVersionString } from '../app-version';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

import { getAhBinaryPath } from '../ah-webui-subprocess';
import { HealthController, type FixResult, type HealthSnapshot } from './health-model';
import { spawnHealthCommand } from './command-runner';

// ES module equivalent of __dirname
const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

/** The longest issue id the page sends back. Matches the id cap of the reply. */
const MAX_ISSUE_ID_LENGTH = 128;

let healthWindow: BrowserWindow | null = null;
let controller: HealthController | null = null;

/** The controller, created on first use so `ah` is located when it is first needed. */
function healthController(): HealthController {
  controller ??= new HealthController({
    ahBinary: getAhBinaryPath(),
    appVersion: appVersionString(app.getVersion(), app.getAppPath()),
    start: spawnHealthCommand,
  });
  return controller;
}

/** Whether `event` comes from the Health window and not from any other web content. */
function fromHealthWindow(event: IpcMainEvent | IpcMainInvokeEvent): boolean {
  return (
    healthWindow !== null &&
    !healthWindow.isDestroyed() &&
    event.sender.id === healthWindow.webContents.id
  );
}

/** A plain issue id, as the registry prints it. Anything else is refused. */
function isIssueId(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length > 0 &&
    value.length <= MAX_ISSUE_ID_LENGTH &&
    /^[a-z0-9][a-z0-9._-]*$/i.test(value)
  );
}

/** Register the Health IPC handlers. Called once at startup. */
export function setupHealthIpcHandlers(): void {
  ipcMain.handle('health:snapshot', async (event): Promise<HealthSnapshot | null> => {
    if (!fromHealthWindow(event)) {
      return null;
    }
    return healthController().snapshot();
  });

  ipcMain.handle('health:fix', async (event, issueId: unknown): Promise<FixResult | null> => {
    if (!fromHealthWindow(event) || !isIssueId(issueId)) {
      return null;
    }
    return healthController().fix(issueId);
  });

  ipcMain.handle('health:open-settings', async (event, issueId: unknown): Promise<boolean> => {
    if (!fromHealthWindow(event) || !isIssueId(issueId)) {
      return false;
    }
    const url = healthController().settingsUrl(issueId);
    if (url === null) {
      return false;
    }
    await shell.openExternal(url);
    return true;
  });
}

/** Show the Health window, or focus it when it is open. */
export function openHealthWindow(): BrowserWindow {
  if (healthWindow && !healthWindow.isDestroyed()) {
    healthWindow.focus();
    return healthWindow;
  }

  const window = new BrowserWindow({
    width: 640,
    height: 600,
    title: 'Agent Harbor Health',
    autoHideMenuBar: true,
    webPreferences: {
      preload: join(__dirname, 'renderer/health-preload.mjs'),
      nodeIntegration: false,
      contextIsolation: true,
      sandbox: true,
    },
  });
  healthWindow = window;
  window.on('closed', () => {
    if (healthWindow === window) {
      healthWindow = null;
    }
  });
  void window.loadFile(join(__dirname, 'renderer/health/index.html'));
  return window;
}

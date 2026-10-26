/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Application menu configuration
 */

import { Menu, shell, app } from 'electron';
import { showWizard } from './onboarding-wizard/wizard-window';

/** The id of the "Account limits" menu item, for tests and lookups. */
export const ACCOUNT_LIMITS_MENU_ITEM_ID = 'account-limits';

/** What the application menu's own entries do. */
export interface ApplicationMenuActions {
  /**
   * Show the main window on the account limits dashboard
   * (`specs/Account-Limits-Dashboard.md` § Electron app, AL21).
   */
  openAccountLimits: () => void;
}

export function createApplicationMenu(actions: ApplicationMenuActions): void {
  const isMac = process.platform === 'darwin';

  const template: Electron.MenuItemConstructorOptions[] = [
    // App menu (macOS only)
    ...(isMac
      ? [
          {
            label: app.name,
            submenu: [
              { role: 'about' as const },
              { type: 'separator' as const },
              { role: 'services' as const },
              { type: 'separator' as const },
              { role: 'hide' as const },
              { role: 'hideOthers' as const },
              { role: 'unhide' as const },
              { type: 'separator' as const },
              { role: 'quit' as const },
            ],
          },
        ]
      : []),

    // Edit menu
    {
      label: 'Edit',
      submenu: [
        { role: 'undo' as const },
        { role: 'redo' as const },
        { type: 'separator' as const },
        { role: 'cut' as const },
        { role: 'copy' as const },
        { role: 'paste' as const },
        ...(isMac
          ? [
              { role: 'pasteAndMatchStyle' as const },
              { role: 'delete' as const },
              { role: 'selectAll' as const },
            ]
          : [
              { role: 'delete' as const },
              { type: 'separator' as const },
              { role: 'selectAll' as const },
            ]),
      ],
    },

    // View menu
    {
      label: 'View',
      submenu: [
        // The dashboard of every agent account's usage limits (AL21).
        {
          id: ACCOUNT_LIMITS_MENU_ITEM_ID,
          label: 'Account limits',
          click: () => actions.openAccountLimits(),
        },
        { type: 'separator' as const },
        { role: 'reload' as const },
        { role: 'forceReload' as const },
        { role: 'toggleDevTools' as const },
        { type: 'separator' as const },
        { role: 'resetZoom' as const },
        { role: 'zoomIn' as const },
        { role: 'zoomOut' as const },
        { type: 'separator' as const },
        { role: 'togglefullscreen' as const },
      ],
    },

    // Window menu
    {
      label: 'Window',
      submenu: [
        { role: 'minimize' as const },
        { role: 'zoom' as const },
        ...(isMac
          ? [
              { type: 'separator' as const },
              { role: 'front' as const },
              { type: 'separator' as const },
              { role: 'window' as const },
            ]
          : [{ role: 'close' as const }]),
      ],
    },

    // Help menu
    {
      label: 'Help',
      submenu: [
        {
          label: 'Documentation',
          click: async () => {
            await shell.openExternal('https://agent-harbor.com/docs');
          },
        },
        {
          label: 'Run Setup Wizard',
          click: async () => {
            try {
              await showWizard();
            } catch (error) {
              console.error('[menu] Failed to show wizard:', error);
            }
          },
        },
        { type: 'separator' as const },
        {
          label: 'Report Issue',
          click: async () => {
            await shell.openExternal('https://github.com/agent-harbor/agent-harbor/issues');
          },
        },
      ],
    },
  ];

  const menu = Menu.buildFromTemplate(template);
  Menu.setApplicationMenu(menu);
}

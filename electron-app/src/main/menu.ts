/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Application menu configuration
 */

import { Menu, shell, app } from 'electron';
import { BACKGROUND_PROCESS_STATUS_MENU_LABEL } from './background-process-status';
import { REPORT_ISSUE_URL } from './external-links';
import { showWizard } from './onboarding-wizard/wizard-window';
import type { UpdateMenuItem } from './windows-updater';

/** The id of the "Account limits" menu item, for tests and lookups. */
export const ACCOUNT_LIMITS_MENU_ITEM_ID = 'account-limits';

/** The id of the View menu's "Health…" item, for tests and lookups. */
export const HEALTH_MENU_ITEM_ID = 'health';

/** The id of the Help menu's "Background Process Status…" item. */
export const BACKGROUND_PROCESS_STATUS_MENU_ITEM_ID = 'background-process-status';

/** The id of the Help menu's Windows update item. */
export const UPDATE_MENU_ITEM_ID = 'windows-update';

/** What the application menu's own entries do. */
export interface ApplicationMenuActions {
  /**
   * Show the main window on the account limits dashboard
   * (`specs/Account-Limits-Dashboard.md` § Electron app, AL21).
   */
  openAccountLimits: () => void;
  /**
   * Open the Background Process status dialog
   * (`specs/Agent-Harbor-GUI.md` § "Background Process Problems"). Only a
   * packaged app has one; without it the Help menu has no such item.
   */
  showBackgroundProcessStatus?: () => void;
  /**
   * Open the Health window (`specs/Agent-Harbor-GUI.md` § "Health Page", M9). Optional
   * so a caller without the window still gets a menu; the item is then left out.
   */
  openHealth?: () => void;
  /**
   * The Windows updater's item ("Install Agent Harbor <ver>…", or why updates
   * cannot install now; specs/Packaging.md § "Windows Updates"), read each
   * time the menu is built. Absent, or returning `null`, leaves it out.
   */
  updateMenuItem?: () => UpdateMenuItem | null;
}

export function createApplicationMenu(actions: ApplicationMenuActions): void {
  const isMac = process.platform === 'darwin';
  const update = actions.updateMenuItem?.() ?? null;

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
        // The Health window: what `ah health` reports, with a fix per issue (M9).
        ...(actions.openHealth
          ? [
              {
                id: HEALTH_MENU_ITEM_ID,
                label: 'Health…',
                click: () => actions.openHealth?.(),
              },
            ]
          : []),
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
        ...(update
          ? [
              {
                id: UPDATE_MENU_ITEM_ID,
                label: update.label,
                enabled: update.enabled,
                click: () => update.click?.(),
              },
              { type: 'separator' as const },
            ]
          : []),
        ...(actions.showBackgroundProcessStatus
          ? [
              {
                id: BACKGROUND_PROCESS_STATUS_MENU_ITEM_ID,
                label: BACKGROUND_PROCESS_STATUS_MENU_LABEL,
                click: actions.showBackgroundProcessStatus,
              },
            ]
          : []),
        {
          label: 'Report Issue',
          click: async () => {
            await shell.openExternal(REPORT_ISSUE_URL);
          },
        },
      ],
    },
  ];

  const menu = Menu.buildFromTemplate(template);
  Menu.setApplicationMenu(menu);
}

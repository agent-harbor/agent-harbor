/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Native OS Notifications module for the Electron app (M6).
 *
 * This module provides notification functionality for:
 * - WebUI crash/restart events
 * - Significant task completion (via IPC from WebUI)
 *
 * Uses Electron's Notification API which integrates with the native
 * OS notification system (Notification Center on macOS, etc.).
 *
 * @see https://www.electronjs.org/docs/latest/api/notification
 */

import { Notification, app, BrowserWindow } from 'electron';

// ============================================================================
// Constants
// ============================================================================

/** Application name used in notification titles */
const APP_NAME = 'Agent Harbor';

// ============================================================================
// Types
// ============================================================================

/**
 * Options for creating a notification.
 */
export interface NotificationOptions {
  /** The title of the notification */
  title: string;
  /** The body text of the notification */
  body: string;
  /** Whether the notification should be silent (no sound) */
  silent?: boolean;
  /** Optional urgency level (Linux only) */
  urgency?: 'normal' | 'critical' | 'low';
  /**
   * What clicking the notification does. Defaults to focusing the app
   * window; a feedback notification opens the request instead.
   */
  onClick?: () => void;
}

/**
 * Result of attempting to show a notification.
 */
export interface NotificationResult {
  /** Whether the notification was shown successfully */
  success: boolean;
  /** Error message if the notification failed to show */
  error?: string;
}

// ============================================================================
// Helper Functions
// ============================================================================

/**
 * Focus the main application window when a notification is clicked.
 * This brings the app to the foreground and restores/focuses the window.
 * Exported for notifications with their own click action that also bring the
 * app forward (the Background Process status, `background-process-status.ts`).
 */
export function focusAppWindow(): void {
  // Get all windows and find the main one (typically the first non-destroyed window)
  const windows = BrowserWindow.getAllWindows();
  const mainWindow = windows.find(w => !w.isDestroyed());

  if (mainWindow) {
    // Restore if minimized
    if (mainWindow.isMinimized()) {
      mainWindow.restore();
    }
    // Show and focus
    mainWindow.show();
    mainWindow.focus();
  }

  // On macOS, also bring the app to the foreground
  if (process.platform === 'darwin') {
    app.focus({ steal: true });
  }
}

// ============================================================================
// Core Notification Function
// ============================================================================

/**
 * Create and display a native OS notification.
 *
 * This function checks if notifications are supported on the current platform
 * and handles the common notification logic including click-to-focus behavior.
 *
 * @param options - The notification options (title, body, etc.)
 * @returns A NotificationResult indicating success or failure
 */
export function showNotification(options: NotificationOptions): NotificationResult {
  // Check if notifications are supported on this platform
  // This can return false in certain environments (e.g., some CI systems, old macOS versions)
  if (!Notification.isSupported()) {
    console.warn('[notifications] Native notifications are not supported on this platform');
    return {
      success: false,
      error: 'Native notifications are not supported on this platform',
    };
  }

  try {
    const notification = new Notification({
      title: options.title,
      body: options.body,
      silent: options.silent ?? false,
      urgency: options.urgency ?? 'normal',
    });

    // Handle notification click - focus the app window
    notification.on('click', () => {
      if (options.onClick) {
        console.log('[notifications] Notification clicked, running its action');
        options.onClick();
        return;
      }
      console.log('[notifications] Notification clicked, focusing app window');
      focusAppWindow();
    });

    // Log notification events for debugging
    notification.on('show', () => {
      console.log(`[notifications] Notification shown: ${options.title}`);
    });

    notification.on('close', () => {
      console.log(`[notifications] Notification closed: ${options.title}`);
    });

    notification.on('failed', (_event, error) => {
      console.error(`[notifications] Notification failed: ${options.title}`, error);
    });

    // Show the notification
    notification.show();

    return { success: true };
  } catch (error) {
    const errorMessage = error instanceof Error ? error.message : String(error);
    console.error('[notifications] Failed to create notification:', errorMessage);
    return {
      success: false,
      error: errorMessage,
    };
  }
}

// ============================================================================
// WebUI Crash/Restart Notifications
// ============================================================================

/**
 * Show a notification when the WebUI crashes.
 *
 * This notifies the user that the WebUI process has crashed and that
 * a restart attempt is being made (if auto-restart is enabled).
 *
 * @param restartAttempt - The current restart attempt number (1-based)
 * @param maxAttempts - The maximum number of restart attempts configured
 * @returns A NotificationResult indicating success or failure
 */
export function showWebuiCrashNotification(
  restartAttempt?: number,
  maxAttempts?: number,
): NotificationResult {
  let body = 'The WebUI process has crashed.';

  if (restartAttempt !== undefined && maxAttempts !== undefined) {
    body += ` Attempting restart (${restartAttempt}/${maxAttempts})...`;
  } else {
    body += ' Attempting restart...';
  }

  return showNotification({
    title: `${APP_NAME} WebUI Crashed`,
    body,
    urgency: 'critical',
  });
}

/**
 * Show a notification when the WebUI has been successfully restarted.
 *
 * This notifies the user that the WebUI is back online after a crash
 * or manual restart.
 *
 * @returns A NotificationResult indicating success or failure
 */
export function showWebuiRestartNotification(): NotificationResult {
  return showNotification({
    title: `${APP_NAME} WebUI Restarted`,
    body: 'The WebUI is back online.',
    urgency: 'normal',
  });
}

/**
 * Show a notification when the WebUI encounters a persistent error.
 *
 * This is shown when the WebUI fails to start after multiple attempts
 * or encounters an unrecoverable error.
 *
 * @param error - A description of the error that occurred
 * @returns A NotificationResult indicating success or failure
 */
export function showWebuiErrorNotification(error: string): NotificationResult {
  return showNotification({
    title: `${APP_NAME} WebUI Error`,
    body: error || 'Failed to start WebUI after multiple attempts.',
    urgency: 'critical',
  });
}

// ============================================================================
// Task Completion Notifications
// ============================================================================

/**
 * Show a notification when a significant task has completed.
 *
 * This is triggered via IPC from the WebUI when an agent task completes.
 * The WebUI determines which tasks are "significant" enough to warrant
 * a notification.
 *
 * @param taskId - The identifier of the completed task
 * @param title - Optional custom title for the notification
 * @returns A NotificationResult indicating success or failure
 */
export function showTaskCompletionNotification(taskId: string, title?: string): NotificationResult {
  return showNotification({
    title: title ?? 'Task Completed',
    body: taskId,
    urgency: 'normal',
  });
}

// ============================================================================
// IPC Handler Setup
// ============================================================================

/**
 * Set up the IPC handler for task completion notifications.
 *
 * This should be called during app initialization to register the IPC
 * channel that the renderer/WebUI can use to trigger notifications.
 *
 * @param ipcMain - The Electron ipcMain module
 */
export function setupNotificationIpcHandlers(ipcMain: Electron.IpcMain): void {
  /**
   * Handle 'notify-task-completion' IPC requests from the renderer.
   *
   * The renderer (via preload.ts) can invoke this to show a task completion
   * notification when significant tasks complete.
   *
   * @param taskId - The identifier of the completed task
   * @param title - Optional custom title for the notification
   * @returns The NotificationResult
   */
  ipcMain.handle(
    'notify-task-completion',
    (_event, taskId: string, title?: string): NotificationResult => {
      console.log(`[notifications] Task completion notification requested: ${taskId}`);
      return showTaskCompletionNotification(taskId, title);
    },
  );
}

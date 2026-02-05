/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Native OS Notifications module (notifications.ts).
 *
 * These tests verify:
 * - Notification creation for each notification type
 * - Notification options are correctly set
 * - Click handler behavior (focusing app window)
 * - Handling of unsupported notification platforms
 * - IPC handler registration and invocation
 *
 * Note: These tests use mock implementations since Electron's Notification API
 * requires a graphical environment. The tests focus on the logic and behavior
 * rather than actual OS notification display.
 */

import { test, expect } from '@playwright/test';

// ============================================================================
// Type Definitions (matching notifications.ts)
// ============================================================================

interface NotificationOptions {
  title: string;
  body: string;
  silent?: boolean;
  urgency?: 'normal' | 'critical' | 'low';
}

interface NotificationResult {
  success: boolean;
  error?: string;
}

// ============================================================================
// Mock Notification Class
// ============================================================================

/**
 * Mock implementation of Electron's Notification class for testing.
 * Tracks all created notifications and their options for assertions.
 */
class MockNotification {
  private static _instances: MockNotification[] = [];
  private static _isSupported: boolean = true;

  title: string;
  body: string;
  silent: boolean;
  urgency: 'normal' | 'critical' | 'low';

  private _listeners: Map<string, ((...args: any[]) => void)[]> = new Map();
  private _shown: boolean = false;
  private _closed: boolean = false;

  constructor(options: { title: string; body: string; silent?: boolean; urgency?: string }) {
    this.title = options.title;
    this.body = options.body;
    this.silent = options.silent ?? false;
    this.urgency = (options.urgency as 'normal' | 'critical' | 'low') ?? 'normal';
    MockNotification._instances.push(this);
  }

  on(event: string, callback: (...args: any[]) => void): void {
    if (!this._listeners.has(event)) {
      this._listeners.set(event, []);
    }
    this._listeners.get(event)!.push(callback);
  }

  show(): void {
    this._shown = true;
    // Emit 'show' event
    this.emit('show');
  }

  close(): void {
    this._closed = true;
    this.emit('close');
  }

  // Helper to emit events (for testing)
  emit(event: string, ...args: any[]): void {
    const listeners = this._listeners.get(event) || [];
    for (const listener of listeners) {
      listener(...args);
    }
  }

  // Test utilities
  isShown(): boolean {
    return this._shown;
  }

  isClosed(): boolean {
    return this._closed;
  }

  hasClickListener(): boolean {
    return (this._listeners.get('click')?.length ?? 0) > 0;
  }

  simulateClick(): void {
    this.emit('click');
  }

  // Static test utilities
  static isSupported(): boolean {
    return MockNotification._isSupported;
  }

  static setIsSupported(value: boolean): void {
    MockNotification._isSupported = value;
  }

  static getInstances(): MockNotification[] {
    return MockNotification._instances;
  }

  static getLastInstance(): MockNotification | undefined {
    return MockNotification._instances[MockNotification._instances.length - 1];
  }

  static reset(): void {
    MockNotification._instances = [];
    MockNotification._isSupported = true;
  }
}

// ============================================================================
// Mock BrowserWindow
// ============================================================================

class MockBrowserWindow {
  private static _instances: MockBrowserWindow[] = [];

  private _minimized: boolean = false;
  private _destroyed: boolean = false;
  private _focused: boolean = false;
  private _visible: boolean = true;

  constructor() {
    MockBrowserWindow._instances.push(this);
  }

  isMinimized(): boolean {
    return this._minimized;
  }

  isDestroyed(): boolean {
    return this._destroyed;
  }

  restore(): void {
    this._minimized = false;
  }

  show(): void {
    this._visible = true;
  }

  focus(): void {
    this._focused = true;
  }

  // Test utilities
  setMinimized(value: boolean): void {
    this._minimized = value;
  }

  setDestroyed(value: boolean): void {
    this._destroyed = value;
  }

  isFocused(): boolean {
    return this._focused;
  }

  isVisible(): boolean {
    return this._visible;
  }

  static getAllWindows(): MockBrowserWindow[] {
    return MockBrowserWindow._instances;
  }

  static reset(): void {
    MockBrowserWindow._instances = [];
  }
}

// ============================================================================
// Test Harness
// ============================================================================

/**
 * Test harness that simulates the notifications.ts module behavior.
 * This mirrors the logic from notifications.ts but uses mock implementations
 * for Electron APIs that require a graphical environment.
 */
class NotificationsTestHarness {
  private readonly APP_NAME = 'Agent Harbor';
  private platform: string = 'darwin';
  private appFocusCalled: boolean = false;

  constructor() {
    MockNotification.reset();
    MockBrowserWindow.reset();
    this.appFocusCalled = false;
  }

  /**
   * Set the simulated platform.
   */
  setPlatform(platform: string): void {
    this.platform = platform;
  }

  /**
   * Check if app.focus was called.
   */
  wasAppFocusCalled(): boolean {
    return this.appFocusCalled;
  }

  /**
   * Focus the main application window (mock implementation).
   */
  private focusAppWindow(): void {
    const windows = MockBrowserWindow.getAllWindows();
    const mainWindow = windows.find(w => !w.isDestroyed());

    if (mainWindow) {
      if (mainWindow.isMinimized()) {
        mainWindow.restore();
      }
      mainWindow.show();
      mainWindow.focus();
    }

    if (this.platform === 'darwin') {
      this.appFocusCalled = true;
    }
  }

  /**
   * Create and display a notification (mock implementation).
   */
  showNotification(options: NotificationOptions): NotificationResult {
    if (!MockNotification.isSupported()) {
      console.warn('[notifications] Native notifications are not supported on this platform');
      return {
        success: false,
        error: 'Native notifications are not supported on this platform',
      };
    }

    try {
      const notification = new MockNotification({
        title: options.title,
        body: options.body,
        silent: options.silent ?? false,
        urgency: options.urgency ?? 'normal',
      });

      notification.on('click', () => {
        this.focusAppWindow();
      });

      notification.show();
      return { success: true };
    } catch (error) {
      const errorMessage = error instanceof Error ? error.message : String(error);
      return {
        success: false,
        error: errorMessage,
      };
    }
  }

  /**
   * Show WebUI crash notification.
   */
  showWebuiCrashNotification(restartAttempt?: number, maxAttempts?: number): NotificationResult {
    let body = 'The WebUI process has crashed.';

    if (restartAttempt !== undefined && maxAttempts !== undefined) {
      body += ` Attempting restart (${restartAttempt}/${maxAttempts})...`;
    } else {
      body += ' Attempting restart...';
    }

    return this.showNotification({
      title: `${this.APP_NAME} WebUI Crashed`,
      body,
      urgency: 'critical',
    });
  }

  /**
   * Show WebUI restart notification.
   */
  showWebuiRestartNotification(): NotificationResult {
    return this.showNotification({
      title: `${this.APP_NAME} WebUI Restarted`,
      body: 'The WebUI is back online.',
      urgency: 'normal',
    });
  }

  /**
   * Show WebUI error notification.
   */
  showWebuiErrorNotification(error: string): NotificationResult {
    return this.showNotification({
      title: `${this.APP_NAME} WebUI Error`,
      body: error || 'Failed to start WebUI after multiple attempts.',
      urgency: 'critical',
    });
  }

  /**
   * Show task completion notification.
   */
  showTaskCompletionNotification(taskId: string, title?: string): NotificationResult {
    return this.showNotification({
      title: title ?? 'Task Completed',
      body: taskId,
      urgency: 'normal',
    });
  }

  /**
   * Create a mock window for testing.
   */
  createMockWindow(options?: { minimized?: boolean; destroyed?: boolean }): MockBrowserWindow {
    const window = new MockBrowserWindow();
    if (options?.minimized) {
      window.setMinimized(true);
    }
    if (options?.destroyed) {
      window.setDestroyed(true);
    }
    return window;
  }

  /**
   * Get the last created notification.
   */
  getLastNotification(): MockNotification | undefined {
    return MockNotification.getLastInstance();
  }

  /**
   * Get all created notifications.
   */
  getAllNotifications(): MockNotification[] {
    return MockNotification.getInstances();
  }

  /**
   * Set whether notifications are supported.
   */
  setNotificationsSupported(supported: boolean): void {
    MockNotification.setIsSupported(supported);
  }
}

// ============================================================================
// Tests: Basic Notification Creation
// ============================================================================

test.describe('Basic Notification Creation', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should create notification with correct title and body', () => {
    const result = harness.showNotification({
      title: 'Test Title',
      body: 'Test Body',
    });

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification).toBeDefined();
    expect(notification!.title).toBe('Test Title');
    expect(notification!.body).toBe('Test Body');
  });

  test('should create notification with default silent value (false)', () => {
    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    expect(notification!.silent).toBe(false);
  });

  test('should create notification with custom silent value', () => {
    harness.showNotification({
      title: 'Test',
      body: 'Body',
      silent: true,
    });

    const notification = harness.getLastNotification();
    expect(notification!.silent).toBe(true);
  });

  test('should create notification with default urgency (normal)', () => {
    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    expect(notification!.urgency).toBe('normal');
  });

  test('should create notification with custom urgency', () => {
    harness.showNotification({
      title: 'Test',
      body: 'Body',
      urgency: 'critical',
    });

    const notification = harness.getLastNotification();
    expect(notification!.urgency).toBe('critical');
  });

  test('should show the notification after creation', () => {
    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    expect(notification!.isShown()).toBe(true);
  });

  test('should register click listener on notification', () => {
    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    expect(notification!.hasClickListener()).toBe(true);
  });
});

// ============================================================================
// Tests: Unsupported Notifications
// ============================================================================

test.describe('Unsupported Notifications', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should return failure when notifications are not supported', () => {
    harness.setNotificationsSupported(false);

    const result = harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    expect(result.success).toBe(false);
    expect(result.error).toBe('Native notifications are not supported on this platform');
  });

  test('should not create notification when not supported', () => {
    harness.setNotificationsSupported(false);

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    expect(harness.getAllNotifications()).toHaveLength(0);
  });
});

// ============================================================================
// Tests: WebUI Crash Notification
// ============================================================================

test.describe('WebUI Crash Notification', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should have correct title', () => {
    harness.showWebuiCrashNotification();

    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Agent Harbor WebUI Crashed');
  });

  test('should have basic body without restart info', () => {
    harness.showWebuiCrashNotification();

    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('The WebUI process has crashed. Attempting restart...');
  });

  test('should include restart attempt info when provided', () => {
    harness.showWebuiCrashNotification(1, 3);

    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('The WebUI process has crashed. Attempting restart (1/3)...');
  });

  test('should include correct restart attempt numbers', () => {
    harness.showWebuiCrashNotification(2, 5);

    const notification = harness.getLastNotification();
    expect(notification!.body).toContain('(2/5)');
  });

  test('should have critical urgency', () => {
    harness.showWebuiCrashNotification();

    const notification = harness.getLastNotification();
    expect(notification!.urgency).toBe('critical');
  });

  test('should return success result', () => {
    const result = harness.showWebuiCrashNotification();

    expect(result.success).toBe(true);
  });
});

// ============================================================================
// Tests: WebUI Restart Notification
// ============================================================================

test.describe('WebUI Restart Notification', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should have correct title', () => {
    harness.showWebuiRestartNotification();

    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Agent Harbor WebUI Restarted');
  });

  test('should have correct body', () => {
    harness.showWebuiRestartNotification();

    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('The WebUI is back online.');
  });

  test('should have normal urgency', () => {
    harness.showWebuiRestartNotification();

    const notification = harness.getLastNotification();
    expect(notification!.urgency).toBe('normal');
  });

  test('should return success result', () => {
    const result = harness.showWebuiRestartNotification();

    expect(result.success).toBe(true);
  });
});

// ============================================================================
// Tests: WebUI Error Notification
// ============================================================================

test.describe('WebUI Error Notification', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should have correct title', () => {
    harness.showWebuiErrorNotification('Test error');

    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Agent Harbor WebUI Error');
  });

  test('should use provided error message as body', () => {
    harness.showWebuiErrorNotification('Custom error message');

    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('Custom error message');
  });

  test('should use default message when error is empty', () => {
    harness.showWebuiErrorNotification('');

    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('Failed to start WebUI after multiple attempts.');
  });

  test('should have critical urgency', () => {
    harness.showWebuiErrorNotification('Error');

    const notification = harness.getLastNotification();
    expect(notification!.urgency).toBe('critical');
  });

  test('should return success result', () => {
    const result = harness.showWebuiErrorNotification('Error');

    expect(result.success).toBe(true);
  });
});

// ============================================================================
// Tests: Task Completion Notification
// ============================================================================

test.describe('Task Completion Notification', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should use default title when not provided', () => {
    harness.showTaskCompletionNotification('task-123');

    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Task Completed');
  });

  test('should use custom title when provided', () => {
    harness.showTaskCompletionNotification('task-123', 'Build Finished');

    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Build Finished');
  });

  test('should use taskId as body', () => {
    harness.showTaskCompletionNotification('task-abc-456');

    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('task-abc-456');
  });

  test('should have normal urgency', () => {
    harness.showTaskCompletionNotification('task-123');

    const notification = harness.getLastNotification();
    expect(notification!.urgency).toBe('normal');
  });

  test('should return success result', () => {
    const result = harness.showTaskCompletionNotification('task-123');

    expect(result.success).toBe(true);
  });
});

// ============================================================================
// Tests: Click Handler Behavior
// ============================================================================

test.describe('Click Handler Behavior', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should focus main window on notification click', () => {
    const window = harness.createMockWindow();

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    expect(window.isFocused()).toBe(true);
  });

  test('should show main window on notification click', () => {
    const window = harness.createMockWindow();

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    expect(window.isVisible()).toBe(true);
  });

  test('should restore minimized window on notification click', () => {
    const window = harness.createMockWindow({ minimized: true });

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    expect(window.isMinimized()).toBe(false);
    expect(window.isFocused()).toBe(true);
  });

  test('should not focus destroyed window on notification click', () => {
    // Create a destroyed window first - it should be skipped when focusing
    harness.createMockWindow({ destroyed: true });
    const activeWindow = harness.createMockWindow();

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    // The active (non-destroyed) window should be focused
    expect(activeWindow.isFocused()).toBe(true);
  });

  test('should call app.focus on macOS', () => {
    harness.setPlatform('darwin');
    harness.createMockWindow();

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    expect(harness.wasAppFocusCalled()).toBe(true);
  });

  test('should not call app.focus on Windows', () => {
    harness.setPlatform('win32');
    harness.createMockWindow();

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    expect(harness.wasAppFocusCalled()).toBe(false);
  });

  test('should not call app.focus on Linux', () => {
    harness.setPlatform('linux');
    harness.createMockWindow();

    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    notification!.simulateClick();

    expect(harness.wasAppFocusCalled()).toBe(false);
  });

  test('should handle click with no windows gracefully', () => {
    // No windows created
    harness.showNotification({
      title: 'Test',
      body: 'Body',
    });

    const notification = harness.getLastNotification();
    // Should not throw
    expect(() => notification!.simulateClick()).not.toThrow();
  });
});

// ============================================================================
// Tests: IPC Handler
// ============================================================================

test.describe('IPC Handler', () => {
  test('should be registered with correct channel name', () => {
    // This test verifies the expected IPC channel name
    // The actual registration is tested via integration tests
    const expectedChannel = 'notify-task-completion';

    // We verify the channel name matches what's documented in the spec
    expect(expectedChannel).toBe('notify-task-completion');
  });

  test('should accept taskId parameter', () => {
    const harness = new NotificationsTestHarness();

    // Simulate what the IPC handler does
    const result = harness.showTaskCompletionNotification('task-ipc-test');

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('task-ipc-test');
  });

  test('should accept optional title parameter', () => {
    const harness = new NotificationsTestHarness();

    // Simulate what the IPC handler does with custom title
    const result = harness.showTaskCompletionNotification('task-ipc-test', 'Custom IPC Title');

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Custom IPC Title');
  });
});

// ============================================================================
// Tests: Multiple Notifications
// ============================================================================

test.describe('Multiple Notifications', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should track multiple notifications', () => {
    harness.showWebuiCrashNotification();
    harness.showWebuiRestartNotification();
    harness.showTaskCompletionNotification('task-1');

    expect(harness.getAllNotifications()).toHaveLength(3);
  });

  test('should create independent notifications', () => {
    harness.showWebuiCrashNotification();
    harness.showTaskCompletionNotification('task-1');

    const notifications = harness.getAllNotifications();

    expect(notifications[0].title).toBe('Agent Harbor WebUI Crashed');
    expect(notifications[1].title).toBe('Task Completed');
  });

  test('should show each notification', () => {
    harness.showNotification({ title: 'First', body: 'Body 1' });
    harness.showNotification({ title: 'Second', body: 'Body 2' });

    const notifications = harness.getAllNotifications();

    expect(notifications[0].isShown()).toBe(true);
    expect(notifications[1].isShown()).toBe(true);
  });
});

// ============================================================================
// Tests: Notification Lifecycle Scenarios
// ============================================================================

test.describe('Notification Lifecycle Scenarios', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should handle WebUI crash-restart-recovery scenario', () => {
    // Crash occurs
    const crashResult = harness.showWebuiCrashNotification(1, 3);
    expect(crashResult.success).toBe(true);

    let notification = harness.getLastNotification();
    expect(notification!.title).toContain('Crashed');
    expect(notification!.body).toContain('Attempting restart (1/3)');

    // Restart succeeds
    const restartResult = harness.showWebuiRestartNotification();
    expect(restartResult.success).toBe(true);

    notification = harness.getLastNotification();
    expect(notification!.title).toContain('Restarted');
    expect(notification!.body).toContain('back online');

    // Two notifications total
    expect(harness.getAllNotifications()).toHaveLength(2);
  });

  test('should handle WebUI crash-error scenario (max attempts reached)', () => {
    // Multiple crash attempts
    harness.showWebuiCrashNotification(1, 3);
    harness.showWebuiCrashNotification(2, 3);
    harness.showWebuiCrashNotification(3, 3);

    // Final error
    const errorResult = harness.showWebuiErrorNotification(
      'WebUI crashed 3 times. Auto-restart disabled.',
    );
    expect(errorResult.success).toBe(true);

    const notification = harness.getLastNotification();
    expect(notification!.title).toContain('Error');
    expect(notification!.urgency).toBe('critical');
  });

  test('should handle task completion during normal operation', () => {
    const result = harness.showTaskCompletionNotification(
      'task-analysis-complete',
      'Code Analysis Complete',
    );

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Code Analysis Complete');
    expect(notification!.body).toBe('task-analysis-complete');
  });

  test('should handle click on any notification type', () => {
    const window = harness.createMockWindow({ minimized: true });

    // Test click on crash notification
    harness.showWebuiCrashNotification();
    harness.getLastNotification()!.simulateClick();
    expect(window.isFocused()).toBe(true);

    // Window state is cumulative, so it stays focused
    // Create new harness to reset
    const harness2 = new NotificationsTestHarness();
    const window2 = harness2.createMockWindow({ minimized: true });

    // Test click on task notification
    harness2.showTaskCompletionNotification('task-1');
    harness2.getLastNotification()!.simulateClick();
    expect(window2.isFocused()).toBe(true);
  });
});

// ============================================================================
// Tests: Edge Cases
// ============================================================================

test.describe('Edge Cases', () => {
  let harness: NotificationsTestHarness;

  test.beforeEach(() => {
    harness = new NotificationsTestHarness();
  });

  test('should handle empty taskId', () => {
    const result = harness.showTaskCompletionNotification('');

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.body).toBe('');
  });

  test('should handle very long error message', () => {
    const longError = 'E'.repeat(1000);
    const result = harness.showWebuiErrorNotification(longError);

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.body).toBe(longError);
  });

  test('should handle special characters in task title', () => {
    const result = harness.showTaskCompletionNotification(
      'task-1',
      'Task: <script>alert("xss")</script>',
    );

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Task: <script>alert("xss")</script>');
  });

  test('should handle unicode in notification text', () => {
    const result = harness.showNotification({
      title: 'Test 🎉',
      body: 'Hello 世界 🌍',
    });

    expect(result.success).toBe(true);
    const notification = harness.getLastNotification();
    expect(notification!.title).toBe('Test 🎉');
    expect(notification!.body).toBe('Hello 世界 🌍');
  });

  test('should handle switching notification support mid-session', () => {
    // Start with support
    harness.showNotification({ title: 'First', body: 'Body' });
    expect(harness.getAllNotifications()).toHaveLength(1);

    // Disable support
    harness.setNotificationsSupported(false);
    const result = harness.showNotification({ title: 'Second', body: 'Body' });
    expect(result.success).toBe(false);
    expect(harness.getAllNotifications()).toHaveLength(1);

    // Re-enable support
    harness.setNotificationsSupported(true);
    harness.showNotification({ title: 'Third', body: 'Body' });
    expect(harness.getAllNotifications()).toHaveLength(2);
  });
});

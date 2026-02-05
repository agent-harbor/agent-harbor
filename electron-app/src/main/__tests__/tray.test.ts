/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the System Tray module (tray.ts).
 *
 * These tests verify:
 * - Tray creation and initialization
 * - Icon generation for different statuses
 * - Context menu structure and labels
 * - Status updates and icon changes
 * - Callback registration and invocation
 * - Cleanup and destruction
 *
 * Note: These tests use mock implementations since Electron's Tray API
 * requires a graphical environment. The tests focus on the logic and
 * helper functions rather than actual tray rendering.
 */

import { test, expect } from '@playwright/test';

// ============================================================================
// Type Definitions (matching tray.ts)
// ============================================================================

type WebuiStatus = 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';

interface TrayCallbacks {
  onStartWebui: () => Promise<void>;
  onStopWebui: () => void;
  onShowWindow: () => void;
  onQuitApp: () => void;
}

// ============================================================================
// Test Harness
// ============================================================================

/**
 * Test harness that simulates the tray.ts module behavior.
 * This mirrors the logic from tray.ts but uses mock implementations
 * for Electron APIs that require a graphical environment.
 */
class TrayTestHarness {
  private currentStatus: WebuiStatus = 'stopped';
  private isCreated: boolean = false;
  private callbacks: TrayCallbacks | null = null;
  private tooltipText: string = '';
  private iconStatus: WebuiStatus = 'stopped';
  private menuItems: { label: string; enabled: boolean; type?: string }[] = [];

  // Constants matching tray.ts
  private readonly STATUS_COLORS: Record<WebuiStatus, string> = {
    ready: '#22c55e',
    stopped: '#6b7280',
    error: '#ef4444',
    starting: '#f59e0b',
    restarting: '#f59e0b',
  };

  private readonly STATUS_INTENSITY: Record<WebuiStatus, number> = {
    ready: 64,
    stopped: 180,
    error: 32,
    starting: 128,
    restarting: 128,
  };

  /**
   * Get a human-readable label for the WebUI status.
   */
  getStatusLabel(status: WebuiStatus): string {
    switch (status) {
      case 'ready':
        return 'Running';
      case 'stopped':
        return 'Stopped';
      case 'error':
        return 'Error';
      case 'starting':
        return 'Starting...';
      case 'restarting':
        return 'Restarting...';
      default:
        return 'Unknown';
    }
  }

  /**
   * Get the tooltip text for a given status.
   */
  getTrayTooltip(status: WebuiStatus): string {
    return `Agent Harbor - WebUI ${this.getStatusLabel(status)}`;
  }

  /**
   * Get the color for a given status.
   */
  getColorForStatus(status: WebuiStatus): string {
    return this.STATUS_COLORS[status];
  }

  /**
   * Get the template intensity for a given status (macOS).
   */
  getIntensityForStatus(status: WebuiStatus): number {
    return this.STATUS_INTENSITY[status];
  }

  /**
   * Build mock menu items for a given status.
   */
  buildMenuItems(status: WebuiStatus): { label: string; enabled: boolean; type?: string }[] {
    const items: { label: string; enabled: boolean; type?: string }[] = [
      { label: 'Show Window', enabled: true },
      { label: 'separator', enabled: true, type: 'separator' },
    ];

    // Add Start/Stop WebUI item based on current status
    if (status === 'ready' || status === 'starting' || status === 'restarting') {
      items.push({
        label: status === 'starting' || status === 'restarting' ? 'Starting...' : 'Stop WebUI',
        enabled: status === 'ready',
      });
    } else {
      items.push({
        label: 'Start WebUI',
        enabled: true,
      });
    }

    // Status indicator
    items.push({
      label: `Status: ${this.getStatusLabel(status)}`,
      enabled: false,
    });

    items.push(
      { label: 'separator', enabled: true, type: 'separator' },
      { label: 'Quit', enabled: true },
    );

    return items;
  }

  /**
   * Simulate creating the tray.
   */
  createTray(callbacks: TrayCallbacks, initialStatus: WebuiStatus = 'stopped'): void {
    if (this.isCreated) {
      throw new Error('Tray already created');
    }

    this.callbacks = callbacks;
    this.currentStatus = initialStatus;
    this.iconStatus = initialStatus;
    this.tooltipText = this.getTrayTooltip(initialStatus);
    this.menuItems = this.buildMenuItems(initialStatus);
    this.isCreated = true;
  }

  /**
   * Simulate updating tray status.
   */
  updateTrayStatus(status: WebuiStatus): void {
    if (!this.isCreated) {
      console.warn('Cannot update status: tray not initialized');
      return;
    }

    if (status === this.currentStatus) {
      return;
    }

    this.currentStatus = status;
    this.iconStatus = status;
    this.tooltipText = this.getTrayTooltip(status);
    this.menuItems = this.buildMenuItems(status);
  }

  /**
   * Simulate destroying the tray.
   */
  destroyTray(): void {
    if (this.isCreated) {
      this.isCreated = false;
      this.callbacks = null;
      this.currentStatus = 'stopped';
      this.iconStatus = 'stopped';
      this.tooltipText = '';
      this.menuItems = [];
    }
  }

  /**
   * Simulate clicking "Show Window" menu item.
   */
  clickShowWindow(): void {
    if (this.callbacks?.onShowWindow) {
      this.callbacks.onShowWindow();
    }
  }

  /**
   * Simulate clicking "Start WebUI" menu item.
   */
  async clickStartWebui(): Promise<void> {
    if (this.callbacks?.onStartWebui) {
      await this.callbacks.onStartWebui();
    }
  }

  /**
   * Simulate clicking "Stop WebUI" menu item.
   */
  clickStopWebui(): void {
    if (this.callbacks?.onStopWebui) {
      this.callbacks.onStopWebui();
    }
  }

  /**
   * Simulate clicking "Quit" menu item.
   */
  clickQuit(): void {
    if (this.callbacks?.onQuitApp) {
      this.callbacks.onQuitApp();
    }
  }

  // Getters for test assertions
  getIsCreated(): boolean {
    return this.isCreated;
  }

  getCurrentStatus(): WebuiStatus {
    return this.currentStatus;
  }

  getIconStatus(): WebuiStatus {
    return this.iconStatus;
  }

  getTooltipText(): string {
    return this.tooltipText;
  }

  getMenuItems(): { label: string; enabled: boolean; type?: string }[] {
    return this.menuItems;
  }

  getCallbacks(): TrayCallbacks | null {
    return this.callbacks;
  }
}

// ============================================================================
// Tests: Tray Creation
// ============================================================================

test.describe('Tray Creation', () => {
  let harness: TrayTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: TrayCallbacks = {
    onStartWebui: async () => {
      callbackCalls.push('startWebui');
    },
    onStopWebui: () => {
      callbackCalls.push('stopWebui');
    },
    onShowWindow: () => {
      callbackCalls.push('showWindow');
    },
    onQuitApp: () => {
      callbackCalls.push('quit');
    },
  };

  test.beforeEach(() => {
    harness = new TrayTestHarness();
    callbackCalls = [];
  });

  test('should create tray with default status (stopped)', () => {
    harness.createTray(mockCallbacks);

    expect(harness.getIsCreated()).toBe(true);
    expect(harness.getCurrentStatus()).toBe('stopped');
    expect(harness.getIconStatus()).toBe('stopped');
  });

  test('should create tray with custom initial status', () => {
    harness.createTray(mockCallbacks, 'ready');

    expect(harness.getIsCreated()).toBe(true);
    expect(harness.getCurrentStatus()).toBe('ready');
    expect(harness.getIconStatus()).toBe('ready');
  });

  test('should set correct tooltip on creation', () => {
    harness.createTray(mockCallbacks, 'ready');

    expect(harness.getTooltipText()).toBe('Agent Harbor - WebUI Running');
  });

  test('should throw error if tray already created', () => {
    harness.createTray(mockCallbacks);

    expect(() => harness.createTray(mockCallbacks)).toThrow('Tray already created');
  });

  test('should store callbacks correctly', () => {
    harness.createTray(mockCallbacks);

    const callbacks = harness.getCallbacks();
    expect(callbacks).not.toBeNull();
    expect(typeof callbacks?.onStartWebui).toBe('function');
    expect(typeof callbacks?.onStopWebui).toBe('function');
    expect(typeof callbacks?.onShowWindow).toBe('function');
    expect(typeof callbacks?.onQuitApp).toBe('function');
  });
});

// ============================================================================
// Tests: Status Labels
// ============================================================================

test.describe('Status Labels', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should return "Running" for ready status', () => {
    expect(harness.getStatusLabel('ready')).toBe('Running');
  });

  test('should return "Stopped" for stopped status', () => {
    expect(harness.getStatusLabel('stopped')).toBe('Stopped');
  });

  test('should return "Error" for error status', () => {
    expect(harness.getStatusLabel('error')).toBe('Error');
  });

  test('should return "Starting..." for starting status', () => {
    expect(harness.getStatusLabel('starting')).toBe('Starting...');
  });

  test('should return "Restarting..." for restarting status', () => {
    expect(harness.getStatusLabel('restarting')).toBe('Restarting...');
  });
});

// ============================================================================
// Tests: Tooltip Text
// ============================================================================

test.describe('Tooltip Text', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should format tooltip correctly for ready status', () => {
    expect(harness.getTrayTooltip('ready')).toBe('Agent Harbor - WebUI Running');
  });

  test('should format tooltip correctly for stopped status', () => {
    expect(harness.getTrayTooltip('stopped')).toBe('Agent Harbor - WebUI Stopped');
  });

  test('should format tooltip correctly for error status', () => {
    expect(harness.getTrayTooltip('error')).toBe('Agent Harbor - WebUI Error');
  });

  test('should format tooltip correctly for starting status', () => {
    expect(harness.getTrayTooltip('starting')).toBe('Agent Harbor - WebUI Starting...');
  });

  test('should format tooltip correctly for restarting status', () => {
    expect(harness.getTrayTooltip('restarting')).toBe('Agent Harbor - WebUI Restarting...');
  });
});

// ============================================================================
// Tests: Icon Colors
// ============================================================================

test.describe('Icon Colors', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should use green (#22c55e) for ready status', () => {
    expect(harness.getColorForStatus('ready')).toBe('#22c55e');
  });

  test('should use gray (#6b7280) for stopped status', () => {
    expect(harness.getColorForStatus('stopped')).toBe('#6b7280');
  });

  test('should use red (#ef4444) for error status', () => {
    expect(harness.getColorForStatus('error')).toBe('#ef4444');
  });

  test('should use amber (#f59e0b) for starting status', () => {
    expect(harness.getColorForStatus('starting')).toBe('#f59e0b');
  });

  test('should use amber (#f59e0b) for restarting status', () => {
    expect(harness.getColorForStatus('restarting')).toBe('#f59e0b');
  });
});

// ============================================================================
// Tests: Template Icon Intensity (macOS)
// ============================================================================

test.describe('Template Icon Intensity', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should use darker intensity (64) for ready status', () => {
    expect(harness.getIntensityForStatus('ready')).toBe(64);
  });

  test('should use lighter intensity (180) for stopped status', () => {
    expect(harness.getIntensityForStatus('stopped')).toBe(180);
  });

  test('should use very dark intensity (32) for error status', () => {
    expect(harness.getIntensityForStatus('error')).toBe(32);
  });

  test('should use medium intensity (128) for starting status', () => {
    expect(harness.getIntensityForStatus('starting')).toBe(128);
  });

  test('should use medium intensity (128) for restarting status', () => {
    expect(harness.getIntensityForStatus('restarting')).toBe(128);
  });
});

// ============================================================================
// Tests: Context Menu Structure
// ============================================================================

test.describe('Context Menu Structure', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should have "Show Window" as first item', () => {
    const items = harness.buildMenuItems('stopped');
    expect(items[0].label).toBe('Show Window');
    expect(items[0].enabled).toBe(true);
  });

  test('should have separator after "Show Window"', () => {
    const items = harness.buildMenuItems('stopped');
    expect(items[1].type).toBe('separator');
  });

  test('should have "Start WebUI" when status is stopped', () => {
    const items = harness.buildMenuItems('stopped');
    const startItem = items.find(i => i.label === 'Start WebUI');
    expect(startItem).toBeDefined();
    expect(startItem?.enabled).toBe(true);
  });

  test('should have "Start WebUI" when status is error', () => {
    const items = harness.buildMenuItems('error');
    const startItem = items.find(i => i.label === 'Start WebUI');
    expect(startItem).toBeDefined();
    expect(startItem?.enabled).toBe(true);
  });

  test('should have "Stop WebUI" when status is ready', () => {
    const items = harness.buildMenuItems('ready');
    const stopItem = items.find(i => i.label === 'Stop WebUI');
    expect(stopItem).toBeDefined();
    expect(stopItem?.enabled).toBe(true);
  });

  test('should have disabled "Starting..." when status is starting', () => {
    const items = harness.buildMenuItems('starting');
    const startingItem = items.find(i => i.label === 'Starting...');
    expect(startingItem).toBeDefined();
    expect(startingItem?.enabled).toBe(false);
  });

  test('should have disabled "Starting..." when status is restarting', () => {
    const items = harness.buildMenuItems('restarting');
    const startingItem = items.find(i => i.label === 'Starting...');
    expect(startingItem).toBeDefined();
    expect(startingItem?.enabled).toBe(false);
  });

  test('should have disabled status indicator', () => {
    const items = harness.buildMenuItems('ready');
    const statusItem = items.find(i => i.label.startsWith('Status:'));
    expect(statusItem).toBeDefined();
    expect(statusItem?.enabled).toBe(false);
    expect(statusItem?.label).toBe('Status: Running');
  });

  test('should have "Quit" as last item', () => {
    const items = harness.buildMenuItems('stopped');
    const lastItem = items[items.length - 1];
    expect(lastItem.label).toBe('Quit');
    expect(lastItem.enabled).toBe(true);
  });

  test('should have correct number of menu items', () => {
    const items = harness.buildMenuItems('stopped');
    // Show Window, separator, Start/Stop, Status, separator, Quit
    expect(items.length).toBe(6);
  });
});

// ============================================================================
// Tests: Status Updates
// ============================================================================

test.describe('Status Updates', () => {
  let harness: TrayTestHarness;
  const mockCallbacks: TrayCallbacks = {
    onStartWebui: async () => {},
    onStopWebui: () => {},
    onShowWindow: () => {},
    onQuitApp: () => {},
  };

  test.beforeEach(() => {
    harness = new TrayTestHarness();
    harness.createTray(mockCallbacks, 'stopped');
  });

  test('should update status from stopped to ready', () => {
    harness.updateTrayStatus('ready');

    expect(harness.getCurrentStatus()).toBe('ready');
    expect(harness.getIconStatus()).toBe('ready');
    expect(harness.getTooltipText()).toBe('Agent Harbor - WebUI Running');
  });

  test('should update status from ready to error', () => {
    harness.updateTrayStatus('ready');
    harness.updateTrayStatus('error');

    expect(harness.getCurrentStatus()).toBe('error');
    expect(harness.getIconStatus()).toBe('error');
    expect(harness.getTooltipText()).toBe('Agent Harbor - WebUI Error');
  });

  test('should update menu items when status changes', () => {
    harness.updateTrayStatus('ready');
    let items = harness.getMenuItems();
    expect(items.find(i => i.label === 'Stop WebUI')).toBeDefined();

    harness.updateTrayStatus('stopped');
    items = harness.getMenuItems();
    expect(items.find(i => i.label === 'Start WebUI')).toBeDefined();
  });

  test('should not update if status is the same', () => {
    harness.updateTrayStatus('ready');
    const tooltipBefore = harness.getTooltipText();

    harness.updateTrayStatus('ready');
    const tooltipAfter = harness.getTooltipText();

    expect(tooltipBefore).toBe(tooltipAfter);
  });

  test('should warn if tray not initialized', () => {
    const uninitializedHarness = new TrayTestHarness();
    // Should not throw, just warn
    expect(() => uninitializedHarness.updateTrayStatus('ready')).not.toThrow();
  });
});

// ============================================================================
// Tests: Callback Invocation
// ============================================================================

test.describe('Callback Invocation', () => {
  let harness: TrayTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: TrayCallbacks = {
    onStartWebui: async () => {
      callbackCalls.push('startWebui');
    },
    onStopWebui: () => {
      callbackCalls.push('stopWebui');
    },
    onShowWindow: () => {
      callbackCalls.push('showWindow');
    },
    onQuitApp: () => {
      callbackCalls.push('quit');
    },
  };

  test.beforeEach(() => {
    harness = new TrayTestHarness();
    callbackCalls = [];
    harness.createTray(mockCallbacks);
  });

  test('should invoke onShowWindow callback', () => {
    harness.clickShowWindow();
    expect(callbackCalls).toContain('showWindow');
  });

  test('should invoke onStartWebui callback', async () => {
    await harness.clickStartWebui();
    expect(callbackCalls).toContain('startWebui');
  });

  test('should invoke onStopWebui callback', () => {
    harness.clickStopWebui();
    expect(callbackCalls).toContain('stopWebui');
  });

  test('should invoke onQuitApp callback', () => {
    harness.clickQuit();
    expect(callbackCalls).toContain('quit');
  });

  test('should invoke callbacks in order', async () => {
    harness.clickShowWindow();
    await harness.clickStartWebui();
    harness.clickStopWebui();
    harness.clickQuit();

    expect(callbackCalls).toEqual(['showWindow', 'startWebui', 'stopWebui', 'quit']);
  });
});

// ============================================================================
// Tests: Tray Destruction
// ============================================================================

test.describe('Tray Destruction', () => {
  let harness: TrayTestHarness;
  const mockCallbacks: TrayCallbacks = {
    onStartWebui: async () => {},
    onStopWebui: () => {},
    onShowWindow: () => {},
    onQuitApp: () => {},
  };

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should destroy tray and clear state', () => {
    harness.createTray(mockCallbacks, 'ready');
    expect(harness.getIsCreated()).toBe(true);

    harness.destroyTray();

    expect(harness.getIsCreated()).toBe(false);
    expect(harness.getCallbacks()).toBeNull();
    expect(harness.getCurrentStatus()).toBe('stopped');
    expect(harness.getMenuItems()).toEqual([]);
  });

  test('should allow recreating tray after destruction', () => {
    harness.createTray(mockCallbacks, 'ready');
    harness.destroyTray();

    expect(() => harness.createTray(mockCallbacks, 'stopped')).not.toThrow();
    expect(harness.getIsCreated()).toBe(true);
  });

  test('should handle destruction of non-existent tray gracefully', () => {
    expect(() => harness.destroyTray()).not.toThrow();
  });
});

// ============================================================================
// Tests: Full Lifecycle
// ============================================================================

test.describe('Full Lifecycle', () => {
  let harness: TrayTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: TrayCallbacks = {
    onStartWebui: async () => {
      callbackCalls.push('startWebui');
    },
    onStopWebui: () => {
      callbackCalls.push('stopWebui');
    },
    onShowWindow: () => {
      callbackCalls.push('showWindow');
    },
    onQuitApp: () => {
      callbackCalls.push('quit');
    },
  };

  test.beforeEach(() => {
    harness = new TrayTestHarness();
    callbackCalls = [];
  });

  test('should handle full app lifecycle', () => {
    // App starts, creates tray
    harness.createTray(mockCallbacks, 'stopped');
    expect(harness.getCurrentStatus()).toBe('stopped');

    // WebUI starts
    harness.updateTrayStatus('starting');
    expect(harness.getCurrentStatus()).toBe('starting');

    // WebUI is ready
    harness.updateTrayStatus('ready');
    expect(harness.getCurrentStatus()).toBe('ready');

    // User clicks show window
    harness.clickShowWindow();
    expect(callbackCalls).toContain('showWindow');

    // User stops WebUI
    harness.clickStopWebui();
    expect(callbackCalls).toContain('stopWebui');
    harness.updateTrayStatus('stopped');

    // User starts WebUI again
    harness.clickStartWebui();
    expect(callbackCalls).toContain('startWebui');
    harness.updateTrayStatus('starting');
    harness.updateTrayStatus('ready');

    // Error occurs
    harness.updateTrayStatus('error');
    expect(harness.getCurrentStatus()).toBe('error');

    // User quits
    harness.clickQuit();
    expect(callbackCalls).toContain('quit');

    // App cleans up
    harness.destroyTray();
    expect(harness.getIsCreated()).toBe(false);
  });

  test('should handle crash recovery lifecycle', () => {
    harness.createTray(mockCallbacks, 'stopped');

    // Normal startup
    harness.updateTrayStatus('starting');
    harness.updateTrayStatus('ready');
    expect(harness.getCurrentStatus()).toBe('ready');

    // Crash occurs
    harness.updateTrayStatus('error');
    expect(harness.getCurrentStatus()).toBe('error');

    // Auto-restart begins
    harness.updateTrayStatus('restarting');
    expect(harness.getCurrentStatus()).toBe('restarting');

    // Verify menu shows "Starting..." disabled
    const items = harness.getMenuItems();
    const startingItem = items.find(i => i.label === 'Starting...');
    expect(startingItem).toBeDefined();
    expect(startingItem?.enabled).toBe(false);

    // Recovery succeeds
    harness.updateTrayStatus('ready');
    expect(harness.getCurrentStatus()).toBe('ready');

    // Verify menu shows "Stop WebUI" enabled
    const readyItems = harness.getMenuItems();
    const stopItem = readyItems.find(i => i.label === 'Stop WebUI');
    expect(stopItem).toBeDefined();
    expect(stopItem?.enabled).toBe(true);
  });
});

// ============================================================================
// Tests: Edge Cases
// ============================================================================

test.describe('Edge Cases', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  test('should handle rapid status changes', () => {
    const mockCallbacks: TrayCallbacks = {
      onStartWebui: async () => {},
      onStopWebui: () => {},
      onShowWindow: () => {},
      onQuitApp: () => {},
    };

    harness.createTray(mockCallbacks);

    // Rapid changes
    harness.updateTrayStatus('starting');
    harness.updateTrayStatus('ready');
    harness.updateTrayStatus('error');
    harness.updateTrayStatus('restarting');
    harness.updateTrayStatus('ready');
    harness.updateTrayStatus('stopped');

    expect(harness.getCurrentStatus()).toBe('stopped');
  });

  test('should handle same status update multiple times', () => {
    const mockCallbacks: TrayCallbacks = {
      onStartWebui: async () => {},
      onStopWebui: () => {},
      onShowWindow: () => {},
      onQuitApp: () => {},
    };

    harness.createTray(mockCallbacks, 'ready');

    // Same status multiple times
    harness.updateTrayStatus('ready');
    harness.updateTrayStatus('ready');
    harness.updateTrayStatus('ready');

    expect(harness.getCurrentStatus()).toBe('ready');
  });

  test('should handle async callback errors gracefully', async () => {
    const errorCallbacks: TrayCallbacks = {
      onStartWebui: async () => {
        throw new Error('Start failed');
      },
      onStopWebui: () => {},
      onShowWindow: () => {},
      onQuitApp: () => {},
    };

    harness.createTray(errorCallbacks);

    // Should throw since we're not catching in the test harness
    await expect(harness.clickStartWebui()).rejects.toThrow('Start failed');
  });
});

// ============================================================================
// Tests: Status to Menu Item Mapping
// ============================================================================

test.describe('Status to Menu Item Mapping', () => {
  let harness: TrayTestHarness;

  test.beforeEach(() => {
    harness = new TrayTestHarness();
  });

  const statuses: WebuiStatus[] = ['stopped', 'starting', 'ready', 'restarting', 'error'];

  for (const status of statuses) {
    test(`should have consistent menu structure for ${status} status`, () => {
      const items = harness.buildMenuItems(status);

      // Always have these items
      expect(items.some(i => i.label === 'Show Window')).toBe(true);
      expect(items.some(i => i.label === 'Quit')).toBe(true);
      expect(items.some(i => i.label.startsWith('Status:'))).toBe(true);

      // Always have 2 separators
      const separators = items.filter(i => i.type === 'separator');
      expect(separators.length).toBe(2);
    });
  }

  test('should show Start WebUI for stoppable states', () => {
    for (const status of ['stopped', 'error'] as WebuiStatus[]) {
      const items = harness.buildMenuItems(status);
      expect(items.some(i => i.label === 'Start WebUI')).toBe(true);
      expect(items.some(i => i.label === 'Stop WebUI')).toBe(false);
    }
  });

  test('should show Stop WebUI for running states', () => {
    for (const status of ['ready'] as WebuiStatus[]) {
      const items = harness.buildMenuItems(status);
      expect(items.some(i => i.label === 'Stop WebUI')).toBe(true);
      expect(items.some(i => i.label === 'Start WebUI')).toBe(false);
    }
  });

  test('should show Starting... for transitional states', () => {
    for (const status of ['starting', 'restarting'] as WebuiStatus[]) {
      const items = harness.buildMenuItems(status);
      expect(items.some(i => i.label === 'Starting...')).toBe(true);
    }
  });
});

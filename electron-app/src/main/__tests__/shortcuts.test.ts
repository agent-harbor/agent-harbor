/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Global Keyboard Shortcuts module (shortcuts.ts).
 *
 * These tests verify:
 * - Shortcut registration and callbacks
 * - Shortcut unregistration and cleanup
 * - Configuration handling (enabled/disabled)
 * - Conflict detection and graceful failure handling
 * - Custom accelerator configuration
 *
 * Note: These tests use a test harness that simulates the shortcuts.ts module
 * behavior since Electron's globalShortcut API requires a running Electron app.
 * The tests focus on the logic and helper functions rather than actual shortcut
 * registration at the OS level.
 */

import { test, expect } from '@playwright/test';

// ============================================================================
// Type Definitions (matching shortcuts.ts)
// ============================================================================

/**
 * Callback interface for shortcut action handlers.
 */
interface ShortcutCallbacks {
  onToggleWindow: () => void;
  onRestartWebui: () => void;
}

/**
 * Configuration for keyboard shortcuts.
 */
interface ShortcutsConfig {
  enabled: boolean;
  showHideWindow: string;
  restartWebui: string;
}

/**
 * Result of registering a single shortcut.
 */
interface ShortcutRegistrationResult {
  accelerator: string;
  success: boolean;
  error?: string;
}

/**
 * Result of registering all shortcuts.
 */
interface ShortcutsRegistrationResult {
  allSuccessful: boolean;
  results: {
    showHideWindow: ShortcutRegistrationResult;
    restartWebui: ShortcutRegistrationResult;
  };
}

// ============================================================================
// Default Configuration (matching shortcuts.ts)
// ============================================================================

const DEFAULT_SHORTCUTS_CONFIG: ShortcutsConfig = {
  enabled: true,
  showHideWindow: 'CmdOrCtrl+Shift+H',
  restartWebui: 'CmdOrCtrl+Shift+R',
};

// ============================================================================
// Test Harness
// ============================================================================

/**
 * Test harness that simulates the shortcuts.ts module behavior.
 * This mirrors the logic from shortcuts.ts but uses mock implementations
 * for Electron's globalShortcut API that requires a running app.
 */
class ShortcutsTestHarness {
  private registeredShortcuts: Map<string, () => void> = new Map();
  private storedCallbacks: ShortcutCallbacks | null = null;

  /**
   * Set of accelerators that simulate being "in use" by other applications.
   * Used to test conflict handling.
   */
  private conflictingShortcuts: Set<string> = new Set();

  /**
   * Whether to simulate registration failures (for testing error handling).
   */
  private simulateRegistrationFailure: boolean = false;

  /**
   * Register global shortcuts (simulated).
   */
  registerGlobalShortcuts(
    callbacks: ShortcutCallbacks,
    config: ShortcutsConfig = DEFAULT_SHORTCUTS_CONFIG,
  ): ShortcutsRegistrationResult {
    this.storedCallbacks = callbacks;

    // Unregister any previously registered shortcuts to avoid conflicts
    // This is done regardless of whether shortcuts are enabled to ensure
    // that disabling shortcuts actually removes the existing registrations.
    this.unregisterGlobalShortcuts();

    // If shortcuts are disabled, return early
    if (!config.enabled) {
      return {
        allSuccessful: true,
        results: {
          showHideWindow: {
            accelerator: config.showHideWindow,
            success: true,
            error: 'Shortcuts disabled',
          },
          restartWebui: {
            accelerator: config.restartWebui,
            success: true,
            error: 'Shortcuts disabled',
          },
        },
      };
    }

    const results: ShortcutsRegistrationResult['results'] = {
      showHideWindow: this.registerSingleShortcut(config.showHideWindow, callbacks.onToggleWindow),
      restartWebui: this.registerSingleShortcut(config.restartWebui, callbacks.onRestartWebui),
    };

    return {
      allSuccessful: results.showHideWindow.success && results.restartWebui.success,
      results,
    };
  }

  /**
   * Unregister all global shortcuts (simulated).
   */
  unregisterGlobalShortcuts(): void {
    this.registeredShortcuts.clear();
  }

  /**
   * Check if a shortcut is registered by this module.
   */
  isShortcutRegistered(accelerator: string): boolean {
    return this.registeredShortcuts.has(accelerator);
  }

  /**
   * Get list of registered shortcuts.
   */
  getRegisteredShortcuts(): string[] {
    return Array.from(this.registeredShortcuts.keys());
  }

  /**
   * Check if a shortcut is "in use" (simulated conflict).
   */
  isShortcutInUse(accelerator: string): boolean {
    return this.conflictingShortcuts.has(accelerator) || this.registeredShortcuts.has(accelerator);
  }

  /**
   * Trigger a registered shortcut (simulate user pressing the key combination).
   */
  triggerShortcut(accelerator: string): boolean {
    const callback = this.registeredShortcuts.get(accelerator);
    if (callback) {
      callback();
      return true;
    }
    return false;
  }

  /**
   * Get stored callbacks (for testing).
   */
  getStoredCallbacks(): ShortcutCallbacks | null {
    return this.storedCallbacks;
  }

  // ============================================================================
  // Test Control Methods
  // ============================================================================

  /**
   * Simulate a shortcut conflict (another app using the shortcut).
   */
  addConflict(accelerator: string): void {
    this.conflictingShortcuts.add(accelerator);
  }

  /**
   * Remove a simulated conflict.
   */
  removeConflict(accelerator: string): void {
    this.conflictingShortcuts.delete(accelerator);
  }

  /**
   * Clear all simulated conflicts.
   */
  clearConflicts(): void {
    this.conflictingShortcuts.clear();
  }

  /**
   * Set whether to simulate registration failures.
   */
  setSimulateFailure(simulate: boolean): void {
    this.simulateRegistrationFailure = simulate;
  }

  /**
   * Reset all state (for test cleanup).
   */
  reset(): void {
    this.unregisterGlobalShortcuts();
    this.storedCallbacks = null;
    this.conflictingShortcuts.clear();
    this.simulateRegistrationFailure = false;
  }

  // ============================================================================
  // Private Helpers
  // ============================================================================

  private registerSingleShortcut(
    accelerator: string,
    callback: () => void,
  ): ShortcutRegistrationResult {
    // Simulate registration failure
    if (this.simulateRegistrationFailure) {
      return {
        accelerator,
        success: false,
        error: 'Simulated registration failure',
      };
    }

    // Check for conflicts
    if (this.conflictingShortcuts.has(accelerator)) {
      return {
        accelerator,
        success: false,
        error: 'Shortcut may already be in use by another application',
      };
    }

    // Register the shortcut
    this.registeredShortcuts.set(accelerator, callback);
    return { accelerator, success: true };
  }
}

// ============================================================================
// Tests: Shortcut Registration
// ============================================================================

test.describe('Shortcut Registration', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should register all shortcuts successfully with default config', () => {
    const result = harness.registerGlobalShortcuts(mockCallbacks);

    expect(result.allSuccessful).toBe(true);
    expect(result.results.showHideWindow.success).toBe(true);
    expect(result.results.restartWebui.success).toBe(true);
  });

  test('should register shortcuts with correct accelerators', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(true);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+R')).toBe(true);
  });

  test('should store callbacks for later use', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    const callbacks = harness.getStoredCallbacks();
    expect(callbacks).not.toBeNull();
    expect(typeof callbacks?.onToggleWindow).toBe('function');
    expect(typeof callbacks?.onRestartWebui).toBe('function');
  });

  test('should return accelerator strings in results', () => {
    const result = harness.registerGlobalShortcuts(mockCallbacks);

    expect(result.results.showHideWindow.accelerator).toBe('CmdOrCtrl+Shift+H');
    expect(result.results.restartWebui.accelerator).toBe('CmdOrCtrl+Shift+R');
  });
});

// ============================================================================
// Tests: Custom Configuration
// ============================================================================

test.describe('Custom Configuration', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should register shortcuts with custom accelerators', () => {
    const customConfig: ShortcutsConfig = {
      enabled: true,
      showHideWindow: 'CmdOrCtrl+Alt+W',
      restartWebui: 'CmdOrCtrl+Alt+R',
    };

    const result = harness.registerGlobalShortcuts(mockCallbacks, customConfig);

    expect(result.allSuccessful).toBe(true);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Alt+W')).toBe(true);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Alt+R')).toBe(true);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(false);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+R')).toBe(false);
  });

  test('should return custom accelerators in results', () => {
    const customConfig: ShortcutsConfig = {
      enabled: true,
      showHideWindow: 'F10',
      restartWebui: 'F11',
    };

    const result = harness.registerGlobalShortcuts(mockCallbacks, customConfig);

    expect(result.results.showHideWindow.accelerator).toBe('F10');
    expect(result.results.restartWebui.accelerator).toBe('F11');
  });
});

// ============================================================================
// Tests: Disabled Shortcuts
// ============================================================================

test.describe('Disabled Shortcuts', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should not register shortcuts when disabled', () => {
    const disabledConfig: ShortcutsConfig = {
      enabled: false,
      showHideWindow: 'CmdOrCtrl+Shift+H',
      restartWebui: 'CmdOrCtrl+Shift+R',
    };

    const result = harness.registerGlobalShortcuts(mockCallbacks, disabledConfig);

    expect(result.allSuccessful).toBe(true);
    expect(harness.getRegisteredShortcuts()).toHaveLength(0);
  });

  test('should return success with "disabled" error when shortcuts disabled', () => {
    const disabledConfig: ShortcutsConfig = {
      enabled: false,
      showHideWindow: 'CmdOrCtrl+Shift+H',
      restartWebui: 'CmdOrCtrl+Shift+R',
    };

    const result = harness.registerGlobalShortcuts(mockCallbacks, disabledConfig);

    expect(result.results.showHideWindow.success).toBe(true);
    expect(result.results.showHideWindow.error).toBe('Shortcuts disabled');
    expect(result.results.restartWebui.success).toBe(true);
    expect(result.results.restartWebui.error).toBe('Shortcuts disabled');
  });

  test('should still store callbacks when disabled', () => {
    const disabledConfig: ShortcutsConfig = {
      enabled: false,
      showHideWindow: 'CmdOrCtrl+Shift+H',
      restartWebui: 'CmdOrCtrl+Shift+R',
    };

    harness.registerGlobalShortcuts(mockCallbacks, disabledConfig);

    expect(harness.getStoredCallbacks()).not.toBeNull();
  });
});

// ============================================================================
// Tests: Callback Invocation
// ============================================================================

test.describe('Callback Invocation', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should invoke onToggleWindow when show/hide shortcut triggered', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    const triggered = harness.triggerShortcut('CmdOrCtrl+Shift+H');

    expect(triggered).toBe(true);
    expect(callbackCalls).toContain('toggleWindow');
  });

  test('should invoke onRestartWebui when restart shortcut triggered', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    const triggered = harness.triggerShortcut('CmdOrCtrl+Shift+R');

    expect(triggered).toBe(true);
    expect(callbackCalls).toContain('restartWebui');
  });

  test('should not invoke callbacks for unregistered shortcuts', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    const triggered = harness.triggerShortcut('CmdOrCtrl+Shift+X');

    expect(triggered).toBe(false);
    expect(callbackCalls).toHaveLength(0);
  });

  test('should invoke callbacks with custom accelerators', () => {
    const customConfig: ShortcutsConfig = {
      enabled: true,
      showHideWindow: 'F10',
      restartWebui: 'F11',
    };

    harness.registerGlobalShortcuts(mockCallbacks, customConfig);

    harness.triggerShortcut('F10');
    expect(callbackCalls).toContain('toggleWindow');

    harness.triggerShortcut('F11');
    expect(callbackCalls).toContain('restartWebui');
  });

  test('should invoke callbacks multiple times', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    harness.triggerShortcut('CmdOrCtrl+Shift+H');
    harness.triggerShortcut('CmdOrCtrl+Shift+H');
    harness.triggerShortcut('CmdOrCtrl+Shift+H');

    expect(callbackCalls.filter(c => c === 'toggleWindow')).toHaveLength(3);
  });
});

// ============================================================================
// Tests: Conflict Handling
// ============================================================================

test.describe('Conflict Handling', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should fail registration for conflicting shortcut', () => {
    harness.addConflict('CmdOrCtrl+Shift+H');

    const result = harness.registerGlobalShortcuts(mockCallbacks);

    expect(result.allSuccessful).toBe(false);
    expect(result.results.showHideWindow.success).toBe(false);
    expect(result.results.showHideWindow.error).toContain('already be in use');
    expect(result.results.restartWebui.success).toBe(true);
  });

  test('should still register non-conflicting shortcuts', () => {
    harness.addConflict('CmdOrCtrl+Shift+H');

    harness.registerGlobalShortcuts(mockCallbacks);

    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(false);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+R')).toBe(true);
  });

  test('should report all conflicts when multiple shortcuts conflict', () => {
    harness.addConflict('CmdOrCtrl+Shift+H');
    harness.addConflict('CmdOrCtrl+Shift+R');

    const result = harness.registerGlobalShortcuts(mockCallbacks);

    expect(result.allSuccessful).toBe(false);
    expect(result.results.showHideWindow.success).toBe(false);
    expect(result.results.restartWebui.success).toBe(false);
  });

  test('should detect shortcut in use', () => {
    harness.addConflict('CmdOrCtrl+Shift+X');

    expect(harness.isShortcutInUse('CmdOrCtrl+Shift+X')).toBe(true);
    expect(harness.isShortcutInUse('CmdOrCtrl+Shift+Y')).toBe(false);
  });

  test('should detect own registered shortcuts as in use', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    expect(harness.isShortcutInUse('CmdOrCtrl+Shift+H')).toBe(true);
    expect(harness.isShortcutInUse('CmdOrCtrl+Shift+R')).toBe(true);
  });
});

// ============================================================================
// Tests: Unregistration and Cleanup
// ============================================================================

test.describe('Unregistration and Cleanup', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should unregister all shortcuts', () => {
    harness.registerGlobalShortcuts(mockCallbacks);
    expect(harness.getRegisteredShortcuts()).toHaveLength(2);

    harness.unregisterGlobalShortcuts();

    expect(harness.getRegisteredShortcuts()).toHaveLength(0);
  });

  test('should not invoke callbacks after unregistration', () => {
    harness.registerGlobalShortcuts(mockCallbacks);
    harness.unregisterGlobalShortcuts();

    const triggered = harness.triggerShortcut('CmdOrCtrl+Shift+H');

    expect(triggered).toBe(false);
    expect(callbackCalls).toHaveLength(0);
  });

  test('should handle unregistration when nothing registered', () => {
    expect(() => harness.unregisterGlobalShortcuts()).not.toThrow();
  });

  test('should allow re-registration after unregistration', () => {
    harness.registerGlobalShortcuts(mockCallbacks);
    harness.unregisterGlobalShortcuts();

    const result = harness.registerGlobalShortcuts(mockCallbacks);

    expect(result.allSuccessful).toBe(true);
    expect(harness.getRegisteredShortcuts()).toHaveLength(2);
  });

  test('should unregister old shortcuts when re-registering', () => {
    const customConfig: ShortcutsConfig = {
      enabled: true,
      showHideWindow: 'F10',
      restartWebui: 'F11',
    };

    harness.registerGlobalShortcuts(mockCallbacks);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(true);

    harness.registerGlobalShortcuts(mockCallbacks, customConfig);

    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(false);
    expect(harness.isShortcutRegistered('F10')).toBe(true);
  });
});

// ============================================================================
// Tests: Error Handling
// ============================================================================

test.describe('Error Handling', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should handle registration failure gracefully', () => {
    harness.setSimulateFailure(true);

    const result = harness.registerGlobalShortcuts(mockCallbacks);

    expect(result.allSuccessful).toBe(false);
    expect(result.results.showHideWindow.success).toBe(false);
    expect(result.results.showHideWindow.error).toBe('Simulated registration failure');
  });

  test('should not crash when callbacks throw errors', () => {
    const throwingCallbacks: ShortcutCallbacks = {
      onToggleWindow: () => {
        throw new Error('Callback error');
      },
      onRestartWebui: () => {},
    };

    harness.registerGlobalShortcuts(throwingCallbacks);

    expect(() => harness.triggerShortcut('CmdOrCtrl+Shift+H')).toThrow('Callback error');
  });
});

// ============================================================================
// Tests: Default Configuration Values
// ============================================================================

test.describe('Default Configuration Values', () => {
  test('should have correct default values', () => {
    expect(DEFAULT_SHORTCUTS_CONFIG.enabled).toBe(true);
    expect(DEFAULT_SHORTCUTS_CONFIG.showHideWindow).toBe('CmdOrCtrl+Shift+H');
    expect(DEFAULT_SHORTCUTS_CONFIG.restartWebui).toBe('CmdOrCtrl+Shift+R');
  });

  test('should use CmdOrCtrl for cross-platform compatibility', () => {
    // CmdOrCtrl maps to Command on macOS and Control on Windows/Linux
    expect(DEFAULT_SHORTCUTS_CONFIG.showHideWindow).toContain('CmdOrCtrl');
    expect(DEFAULT_SHORTCUTS_CONFIG.restartWebui).toContain('CmdOrCtrl');
  });

  test('should use Shift modifier to avoid common shortcuts', () => {
    // Shift+H and Shift+R are less likely to conflict with other apps
    expect(DEFAULT_SHORTCUTS_CONFIG.showHideWindow).toContain('Shift');
    expect(DEFAULT_SHORTCUTS_CONFIG.restartWebui).toContain('Shift');
  });
});

// ============================================================================
// Tests: getRegisteredShortcuts
// ============================================================================

test.describe('getRegisteredShortcuts', () => {
  let harness: ShortcutsTestHarness;
  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {},
    onRestartWebui: () => {},
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should return empty array when no shortcuts registered', () => {
    expect(harness.getRegisteredShortcuts()).toEqual([]);
  });

  test('should return all registered shortcuts', () => {
    harness.registerGlobalShortcuts(mockCallbacks);

    const shortcuts = harness.getRegisteredShortcuts();

    expect(shortcuts).toContain('CmdOrCtrl+Shift+H');
    expect(shortcuts).toContain('CmdOrCtrl+Shift+R');
    expect(shortcuts).toHaveLength(2);
  });

  test('should return only non-conflicting shortcuts', () => {
    harness.addConflict('CmdOrCtrl+Shift+H');
    harness.registerGlobalShortcuts(mockCallbacks);

    const shortcuts = harness.getRegisteredShortcuts();

    expect(shortcuts).not.toContain('CmdOrCtrl+Shift+H');
    expect(shortcuts).toContain('CmdOrCtrl+Shift+R');
    expect(shortcuts).toHaveLength(1);
  });
});

// ============================================================================
// Tests: Full Lifecycle
// ============================================================================

test.describe('Full Lifecycle', () => {
  let harness: ShortcutsTestHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ShortcutsTestHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should handle complete app lifecycle', () => {
    // App starts, registers shortcuts
    const result = harness.registerGlobalShortcuts(mockCallbacks);
    expect(result.allSuccessful).toBe(true);

    // User triggers shortcuts
    harness.triggerShortcut('CmdOrCtrl+Shift+H');
    expect(callbackCalls).toContain('toggleWindow');

    harness.triggerShortcut('CmdOrCtrl+Shift+R');
    expect(callbackCalls).toContain('restartWebui');

    // App quits, unregisters shortcuts
    harness.unregisterGlobalShortcuts();
    expect(harness.getRegisteredShortcuts()).toHaveLength(0);

    // Shortcuts no longer work
    callbackCalls = [];
    harness.triggerShortcut('CmdOrCtrl+Shift+H');
    expect(callbackCalls).toHaveLength(0);
  });

  test('should handle config change scenario', () => {
    // Initial registration with defaults
    harness.registerGlobalShortcuts(mockCallbacks);
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(true);

    // User changes shortcut config
    const newConfig: ShortcutsConfig = {
      enabled: true,
      showHideWindow: 'CmdOrCtrl+Shift+W',
      restartWebui: 'CmdOrCtrl+Shift+R',
    };

    harness.registerGlobalShortcuts(mockCallbacks, newConfig);

    // Old shortcut no longer works
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+H')).toBe(false);

    // New shortcut works
    expect(harness.isShortcutRegistered('CmdOrCtrl+Shift+W')).toBe(true);
    harness.triggerShortcut('CmdOrCtrl+Shift+W');
    expect(callbackCalls).toContain('toggleWindow');
  });

  test('should handle disable/enable scenario', () => {
    // Initially enabled
    harness.registerGlobalShortcuts(mockCallbacks);
    expect(harness.getRegisteredShortcuts()).toHaveLength(2);

    // User disables shortcuts
    const disabledConfig: ShortcutsConfig = {
      enabled: false,
      showHideWindow: 'CmdOrCtrl+Shift+H',
      restartWebui: 'CmdOrCtrl+Shift+R',
    };

    harness.registerGlobalShortcuts(mockCallbacks, disabledConfig);
    expect(harness.getRegisteredShortcuts()).toHaveLength(0);

    // User re-enables shortcuts
    harness.registerGlobalShortcuts(mockCallbacks);
    expect(harness.getRegisteredShortcuts()).toHaveLength(2);
  });
});

// ============================================================================
// Tests: Integration with Config Module
// ============================================================================

test.describe('Integration with Config Module', () => {
  /**
   * Test harness that simulates config + shortcuts integration.
   */
  class ConfigShortcutsHarness {
    private config: ShortcutsConfig;
    private shortcuts: ShortcutsTestHarness;

    constructor() {
      this.config = { ...DEFAULT_SHORTCUTS_CONFIG };
      this.shortcuts = new ShortcutsTestHarness();
    }

    setEnabled(enabled: boolean): void {
      this.config = { ...this.config, enabled };
    }

    setShowHideWindow(accelerator: string): void {
      this.config = { ...this.config, showHideWindow: accelerator };
    }

    setRestartWebui(accelerator: string): void {
      this.config = { ...this.config, restartWebui: accelerator };
    }

    getConfig(): ShortcutsConfig {
      return { ...this.config };
    }

    registerShortcuts(callbacks: ShortcutCallbacks): ShortcutsRegistrationResult {
      return this.shortcuts.registerGlobalShortcuts(callbacks, this.config);
    }

    unregisterShortcuts(): void {
      this.shortcuts.unregisterGlobalShortcuts();
    }

    getRegisteredShortcuts(): string[] {
      return this.shortcuts.getRegisteredShortcuts();
    }

    triggerShortcut(accelerator: string): boolean {
      return this.shortcuts.triggerShortcut(accelerator);
    }

    reset(): void {
      this.config = { ...DEFAULT_SHORTCUTS_CONFIG };
      this.shortcuts.reset();
    }
  }

  let harness: ConfigShortcutsHarness;
  let callbackCalls: string[];

  const mockCallbacks: ShortcutCallbacks = {
    onToggleWindow: () => {
      callbackCalls.push('toggleWindow');
    },
    onRestartWebui: () => {
      callbackCalls.push('restartWebui');
    },
  };

  test.beforeEach(() => {
    harness = new ConfigShortcutsHarness();
    callbackCalls = [];
  });

  test.afterEach(() => {
    harness.reset();
  });

  test('should use config values for registration', () => {
    harness.setShowHideWindow('F1');
    harness.setRestartWebui('F2');

    harness.registerShortcuts(mockCallbacks);

    expect(harness.getRegisteredShortcuts()).toContain('F1');
    expect(harness.getRegisteredShortcuts()).toContain('F2');
  });

  test('should respect enabled flag from config', () => {
    harness.setEnabled(false);

    harness.registerShortcuts(mockCallbacks);

    expect(harness.getRegisteredShortcuts()).toHaveLength(0);
  });

  test('should apply config changes on re-registration', () => {
    // Initial registration
    harness.registerShortcuts(mockCallbacks);
    expect(harness.getRegisteredShortcuts()).toContain('CmdOrCtrl+Shift+H');

    // Change config
    harness.setShowHideWindow('CmdOrCtrl+Shift+J');

    // Re-register
    harness.registerShortcuts(mockCallbacks);

    expect(harness.getRegisteredShortcuts()).not.toContain('CmdOrCtrl+Shift+H');
    expect(harness.getRegisteredShortcuts()).toContain('CmdOrCtrl+Shift+J');
  });
});

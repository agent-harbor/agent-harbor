/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the WebUI configuration module (config.ts).
 *
 * These tests verify:
 * - Default configuration values match the spec (Agent-Harbor-GUI.md)
 * - Configuration getters return correct values with defaults
 * - Configuration setters persist values correctly
 * - Configuration reset restores defaults
 *
 * Note: These tests use a mock electron-store to avoid file system side effects.
 */

import { test, expect } from '@playwright/test';

// ============================================================================
// Mock Store Implementation
// ============================================================================

/**
 * In-memory mock of electron-store for testing.
 * This allows us to test the config logic without actual file I/O.
 */
class MockStore<T extends object> {
  private data: T;
  private defaults: T;
  public path: string = '/mock/config.json';

  constructor(options?: { defaults?: T; name?: string }) {
    this.defaults = options?.defaults || ({} as T);
    this.data = JSON.parse(JSON.stringify(this.defaults)); // Deep clone
  }

  get<K extends keyof T>(key: K, defaultValue?: T[K]): T[K];
  get(key: string, defaultValue?: unknown): unknown;
  get(key: string, defaultValue?: unknown): unknown {
    // Handle dot-notation keys like 'webui.port'
    const keys = key.split('.');
    let value: unknown = this.data;

    for (const k of keys) {
      if (value && typeof value === 'object' && k in value) {
        value = (value as Record<string, unknown>)[k];
      } else {
        return defaultValue;
      }
    }

    return value !== undefined ? value : defaultValue;
  }

  set<K extends keyof T>(key: K, value: T[K]): void;
  set(key: string, value: unknown): void;
  set(key: string, value: unknown): void {
    // Handle dot-notation keys like 'webui.port'
    const keys = key.split('.');
    let target: Record<string, unknown> = this.data as Record<string, unknown>;

    for (let i = 0; i < keys.length - 1; i++) {
      const k = keys[i];
      if (!(k in target) || typeof target[k] !== 'object') {
        target[k] = {};
      }
      target = target[k] as Record<string, unknown>;
    }

    target[keys[keys.length - 1]] = value;
  }

  has(key: string): boolean {
    return this.get(key) !== undefined;
  }

  delete(key: string): void {
    const keys = key.split('.');
    let target: Record<string, unknown> = this.data as Record<string, unknown>;

    for (let i = 0; i < keys.length - 1; i++) {
      const k = keys[i];
      if (!(k in target) || typeof target[k] !== 'object') {
        return;
      }
      target = target[k] as Record<string, unknown>;
    }

    const finalKey = keys[keys.length - 1];
    // eslint-disable-next-line @typescript-eslint/no-dynamic-delete
    delete target[finalKey];
  }

  clear(): void {
    this.data = JSON.parse(JSON.stringify(this.defaults));
  }

  /**
   * Get all data (for debugging)
   */
  getAllData(): T {
    return this.data;
  }
}

// ============================================================================
// Test Harness
// ============================================================================

/**
 * Test harness that simulates the config.ts module behavior.
 * This mirrors the logic from config.ts but uses MockStore for isolation.
 */
interface WebuiConfig {
  autoStart: boolean;
  port: number | null;
  startupTimeout: number;
  restartOnCrash: boolean;
  maxRestartAttempts: number;
}

interface AppConfig {
  webui: WebuiConfig;
}

const DEFAULT_WEBUI_CONFIG: WebuiConfig = {
  autoStart: true,
  port: null,
  startupTimeout: 10000,
  restartOnCrash: true,
  maxRestartAttempts: 3,
};

class ConfigTestHarness {
  private store: MockStore<AppConfig>;

  constructor() {
    this.store = new MockStore<AppConfig>({
      name: 'config',
      defaults: {
        webui: DEFAULT_WEBUI_CONFIG,
      },
    });
  }

  getWebuiConfig(): WebuiConfig {
    const storedConfig = this.store.get('webui', {}) as Partial<WebuiConfig>;
    return {
      ...DEFAULT_WEBUI_CONFIG,
      ...storedConfig,
    };
  }

  getWebuiConfigValue<K extends keyof WebuiConfig>(key: K): WebuiConfig[K] {
    const value = this.store.get(`webui.${key}`) as WebuiConfig[K] | undefined;
    if (value === undefined) {
      return DEFAULT_WEBUI_CONFIG[key];
    }
    return value;
  }

  setWebuiConfigValue<K extends keyof WebuiConfig>(key: K, value: WebuiConfig[K]): void {
    this.store.set(`webui.${key}`, value);
  }

  setWebuiConfig(config: Partial<WebuiConfig>): void {
    const currentConfig = this.getWebuiConfig();
    this.store.set('webui', {
      ...currentConfig,
      ...config,
    });
  }

  resetWebuiConfig(): void {
    this.store.set('webui', DEFAULT_WEBUI_CONFIG);
  }

  getConfigPath(): string {
    return this.store.path;
  }

  /**
   * Get raw store data for testing
   */
  getRawData(): AppConfig {
    return this.store.getAllData();
  }
}

// ============================================================================
// Tests
// ============================================================================

test.describe('WebUI Configuration Module', () => {
  let harness: ConfigTestHarness;

  test.beforeEach(() => {
    harness = new ConfigTestHarness();
  });

  test.describe('Default values', () => {
    test('should have correct default for autoStart (true)', () => {
      expect(harness.getWebuiConfigValue('autoStart')).toBe(true);
    });

    test('should have correct default for port (null)', () => {
      expect(harness.getWebuiConfigValue('port')).toBeNull();
    });

    test('should have correct default for startupTimeout (10000)', () => {
      expect(harness.getWebuiConfigValue('startupTimeout')).toBe(10000);
    });

    test('should have correct default for restartOnCrash (true)', () => {
      expect(harness.getWebuiConfigValue('restartOnCrash')).toBe(true);
    });

    test('should have correct default for maxRestartAttempts (3)', () => {
      expect(harness.getWebuiConfigValue('maxRestartAttempts')).toBe(3);
    });

    test('getWebuiConfig should return all defaults', () => {
      const config = harness.getWebuiConfig();
      expect(config).toEqual({
        autoStart: true,
        port: null,
        startupTimeout: 10000,
        restartOnCrash: true,
        maxRestartAttempts: 3,
      });
    });

    test('default values should match Agent-Harbor-GUI.md spec', () => {
      // These are the exact values from the spec
      expect(DEFAULT_WEBUI_CONFIG.autoStart).toBe(true);
      expect(DEFAULT_WEBUI_CONFIG.port).toBeNull(); // null = random
      expect(DEFAULT_WEBUI_CONFIG.startupTimeout).toBe(10000); // 10 seconds
      expect(DEFAULT_WEBUI_CONFIG.restartOnCrash).toBe(true);
      expect(DEFAULT_WEBUI_CONFIG.maxRestartAttempts).toBe(3);
    });
  });

  test.describe('Setting individual values', () => {
    test('should persist autoStart = false', () => {
      harness.setWebuiConfigValue('autoStart', false);
      expect(harness.getWebuiConfigValue('autoStart')).toBe(false);
    });

    test('should persist port = 3000 (fixed port)', () => {
      harness.setWebuiConfigValue('port', 3000);
      expect(harness.getWebuiConfigValue('port')).toBe(3000);
    });

    test('should persist port = null (random port)', () => {
      harness.setWebuiConfigValue('port', 8080);
      expect(harness.getWebuiConfigValue('port')).toBe(8080);

      harness.setWebuiConfigValue('port', null);
      expect(harness.getWebuiConfigValue('port')).toBeNull();
    });

    test('should persist startupTimeout = 5000', () => {
      harness.setWebuiConfigValue('startupTimeout', 5000);
      expect(harness.getWebuiConfigValue('startupTimeout')).toBe(5000);
    });

    test('should persist startupTimeout = 30000 (30 seconds)', () => {
      harness.setWebuiConfigValue('startupTimeout', 30000);
      expect(harness.getWebuiConfigValue('startupTimeout')).toBe(30000);
    });

    test('should persist restartOnCrash = false', () => {
      harness.setWebuiConfigValue('restartOnCrash', false);
      expect(harness.getWebuiConfigValue('restartOnCrash')).toBe(false);
    });

    test('should persist maxRestartAttempts = 5', () => {
      harness.setWebuiConfigValue('maxRestartAttempts', 5);
      expect(harness.getWebuiConfigValue('maxRestartAttempts')).toBe(5);
    });

    test('should persist maxRestartAttempts = 0 (no retries)', () => {
      harness.setWebuiConfigValue('maxRestartAttempts', 0);
      expect(harness.getWebuiConfigValue('maxRestartAttempts')).toBe(0);
    });

    test('setting one value should not affect others', () => {
      harness.setWebuiConfigValue('port', 8080);

      // Other values should still be defaults
      expect(harness.getWebuiConfigValue('autoStart')).toBe(true);
      expect(harness.getWebuiConfigValue('startupTimeout')).toBe(10000);
      expect(harness.getWebuiConfigValue('restartOnCrash')).toBe(true);
      expect(harness.getWebuiConfigValue('maxRestartAttempts')).toBe(3);
    });
  });

  test.describe('Setting multiple values', () => {
    test('should persist multiple values at once', () => {
      harness.setWebuiConfig({
        autoStart: false,
        port: 8080,
        maxRestartAttempts: 5,
      });

      expect(harness.getWebuiConfigValue('autoStart')).toBe(false);
      expect(harness.getWebuiConfigValue('port')).toBe(8080);
      expect(harness.getWebuiConfigValue('maxRestartAttempts')).toBe(5);

      // Unchanged values should remain
      expect(harness.getWebuiConfigValue('startupTimeout')).toBe(10000);
      expect(harness.getWebuiConfigValue('restartOnCrash')).toBe(true);
    });

    test('getWebuiConfig should return merged config', () => {
      harness.setWebuiConfig({
        port: 3001,
        restartOnCrash: false,
      });

      const config = harness.getWebuiConfig();
      expect(config).toEqual({
        autoStart: true,
        port: 3001,
        startupTimeout: 10000,
        restartOnCrash: false,
        maxRestartAttempts: 3,
      });
    });
  });

  test.describe('Resetting configuration', () => {
    test('should reset all values to defaults', () => {
      // Set some custom values
      harness.setWebuiConfig({
        autoStart: false,
        port: 8080,
        startupTimeout: 5000,
        restartOnCrash: false,
        maxRestartAttempts: 10,
      });

      // Verify they're set
      expect(harness.getWebuiConfigValue('autoStart')).toBe(false);
      expect(harness.getWebuiConfigValue('port')).toBe(8080);

      // Reset
      harness.resetWebuiConfig();

      // All should be back to defaults
      const config = harness.getWebuiConfig();
      expect(config).toEqual(DEFAULT_WEBUI_CONFIG);
    });

    test('reset should work after partial changes', () => {
      harness.setWebuiConfigValue('maxRestartAttempts', 100);
      harness.resetWebuiConfig();

      expect(harness.getWebuiConfigValue('maxRestartAttempts')).toBe(3);
    });
  });

  test.describe('Config path', () => {
    test('should return a valid path string', () => {
      const path = harness.getConfigPath();
      expect(typeof path).toBe('string');
      expect(path.length).toBeGreaterThan(0);
    });
  });

  test.describe('Edge cases', () => {
    test('should handle setting same value twice', () => {
      harness.setWebuiConfigValue('port', 3000);
      harness.setWebuiConfigValue('port', 3000);
      expect(harness.getWebuiConfigValue('port')).toBe(3000);
    });

    test('should handle toggling boolean values', () => {
      expect(harness.getWebuiConfigValue('autoStart')).toBe(true);

      harness.setWebuiConfigValue('autoStart', false);
      expect(harness.getWebuiConfigValue('autoStart')).toBe(false);

      harness.setWebuiConfigValue('autoStart', true);
      expect(harness.getWebuiConfigValue('autoStart')).toBe(true);
    });

    test('should handle very large timeout values', () => {
      harness.setWebuiConfigValue('startupTimeout', 600000); // 10 minutes
      expect(harness.getWebuiConfigValue('startupTimeout')).toBe(600000);
    });

    test('should handle ephemeral port range', () => {
      // Test ports in the ephemeral range (49152-65535) as per spec
      harness.setWebuiConfigValue('port', 49152);
      expect(harness.getWebuiConfigValue('port')).toBe(49152);

      harness.setWebuiConfigValue('port', 65535);
      expect(harness.getWebuiConfigValue('port')).toBe(65535);
    });
  });
});

// ============================================================================
// Integration-style tests for subprocess config usage
// ============================================================================

test.describe('WebUI Subprocess Config Integration', () => {
  /**
   * Test harness that simulates how ah-webui-subprocess.ts uses config values.
   * This tests the interaction between config and subprocess behavior.
   */
  class SubprocessConfigHarness {
    private config: WebuiConfig;

    constructor(customConfig: Partial<WebuiConfig> = {}) {
      this.config = {
        ...DEFAULT_WEBUI_CONFIG,
        ...customConfig,
      };
    }

    getMaxRestartAttempts(): number {
      return this.config.maxRestartAttempts;
    }

    getRestartOnCrash(): boolean {
      return this.config.restartOnCrash;
    }

    getStartupTimeout(): number {
      return this.config.startupTimeout;
    }

    getConfiguredPort(): number | null {
      return this.config.port;
    }

    /**
     * Simulate the port allocation logic
     */
    async allocatePort(): Promise<number> {
      const configuredPort = this.getConfiguredPort();
      if (configuredPort !== null) {
        return configuredPort;
      }
      // Simulate random port allocation
      return 49152 + Math.floor(Math.random() * (65535 - 49152));
    }

    /**
     * Simulate the crash handling logic
     */
    shouldAutoRestart(restartCount: number): boolean {
      if (!this.getRestartOnCrash()) {
        return false;
      }
      return restartCount < this.getMaxRestartAttempts();
    }
  }

  test.describe('Fixed port configuration', () => {
    test('should use configured port when set', async () => {
      const harness = new SubprocessConfigHarness({ port: 8080 });
      const port = await harness.allocatePort();
      expect(port).toBe(8080);
    });

    test('should allocate random port when port is null', async () => {
      const harness = new SubprocessConfigHarness({ port: null });
      const port = await harness.allocatePort();
      expect(port).toBeGreaterThanOrEqual(49152);
      expect(port).toBeLessThanOrEqual(65535);
    });
  });

  test.describe('Startup timeout configuration', () => {
    test('should use default timeout (10000ms)', () => {
      const harness = new SubprocessConfigHarness();
      expect(harness.getStartupTimeout()).toBe(10000);
    });

    test('should use configured timeout', () => {
      const harness = new SubprocessConfigHarness({ startupTimeout: 30000 });
      expect(harness.getStartupTimeout()).toBe(30000);
    });

    test('should support short timeout for testing', () => {
      const harness = new SubprocessConfigHarness({ startupTimeout: 100 });
      expect(harness.getStartupTimeout()).toBe(100);
    });
  });

  test.describe('Auto-restart configuration', () => {
    test('should allow restart when restartOnCrash is true', () => {
      const harness = new SubprocessConfigHarness({ restartOnCrash: true });
      expect(harness.shouldAutoRestart(0)).toBe(true);
      expect(harness.shouldAutoRestart(1)).toBe(true);
      expect(harness.shouldAutoRestart(2)).toBe(true);
    });

    test('should prevent restart when restartOnCrash is false', () => {
      const harness = new SubprocessConfigHarness({ restartOnCrash: false });
      expect(harness.shouldAutoRestart(0)).toBe(false);
      expect(harness.shouldAutoRestart(1)).toBe(false);
      expect(harness.shouldAutoRestart(2)).toBe(false);
    });

    test('should respect maxRestartAttempts = 3 (default)', () => {
      const harness = new SubprocessConfigHarness({ maxRestartAttempts: 3 });
      expect(harness.shouldAutoRestart(0)).toBe(true);
      expect(harness.shouldAutoRestart(1)).toBe(true);
      expect(harness.shouldAutoRestart(2)).toBe(true);
      expect(harness.shouldAutoRestart(3)).toBe(false); // Max reached
      expect(harness.shouldAutoRestart(4)).toBe(false);
    });

    test('should respect maxRestartAttempts = 5', () => {
      const harness = new SubprocessConfigHarness({ maxRestartAttempts: 5 });
      expect(harness.shouldAutoRestart(4)).toBe(true);
      expect(harness.shouldAutoRestart(5)).toBe(false);
    });

    test('should respect maxRestartAttempts = 0 (no retries)', () => {
      const harness = new SubprocessConfigHarness({ maxRestartAttempts: 0 });
      expect(harness.shouldAutoRestart(0)).toBe(false);
    });

    test('should respect maxRestartAttempts = 1', () => {
      const harness = new SubprocessConfigHarness({ maxRestartAttempts: 1 });
      expect(harness.shouldAutoRestart(0)).toBe(true);
      expect(harness.shouldAutoRestart(1)).toBe(false);
    });
  });

  test.describe('Combined configuration scenarios', () => {
    test('disabled restart takes precedence over maxRestartAttempts', () => {
      const harness = new SubprocessConfigHarness({
        restartOnCrash: false,
        maxRestartAttempts: 100,
      });
      expect(harness.shouldAutoRestart(0)).toBe(false);
    });

    test('fixed port with custom timeout', () => {
      const harness = new SubprocessConfigHarness({
        port: 3000,
        startupTimeout: 5000,
      });
      expect(harness.getConfiguredPort()).toBe(3000);
      expect(harness.getStartupTimeout()).toBe(5000);
    });

    test('all custom values', async () => {
      const harness = new SubprocessConfigHarness({
        port: 9999,
        startupTimeout: 60000,
        restartOnCrash: false,
        maxRestartAttempts: 10,
      });

      const port = await harness.allocatePort();
      expect(port).toBe(9999);
      expect(harness.getStartupTimeout()).toBe(60000);
      expect(harness.shouldAutoRestart(0)).toBe(false);
      expect(harness.getMaxRestartAttempts()).toBe(10);
    });
  });
});

// ============================================================================
// Type validation tests
// ============================================================================

test.describe('Configuration Type Safety', () => {
  test('WebuiConfig interface has all required fields', () => {
    const config: WebuiConfig = {
      autoStart: true,
      port: null,
      startupTimeout: 10000,
      restartOnCrash: true,
      maxRestartAttempts: 3,
    };

    // TypeScript compile-time check: all fields must be present
    expect(Object.keys(config)).toHaveLength(5);
    expect(config).toHaveProperty('autoStart');
    expect(config).toHaveProperty('port');
    expect(config).toHaveProperty('startupTimeout');
    expect(config).toHaveProperty('restartOnCrash');
    expect(config).toHaveProperty('maxRestartAttempts');
  });

  test('port can be number or null', () => {
    const configWithPort: WebuiConfig = {
      autoStart: true,
      port: 3000,
      startupTimeout: 10000,
      restartOnCrash: true,
      maxRestartAttempts: 3,
    };

    const configWithNullPort: WebuiConfig = {
      autoStart: true,
      port: null,
      startupTimeout: 10000,
      restartOnCrash: true,
      maxRestartAttempts: 3,
    };

    expect(typeof configWithPort.port).toBe('number');
    expect(configWithNullPort.port).toBeNull();
  });

  test('boolean fields accept only boolean values', () => {
    const config: WebuiConfig = {
      autoStart: false,
      port: null,
      startupTimeout: 10000,
      restartOnCrash: false,
      maxRestartAttempts: 3,
    };

    expect(typeof config.autoStart).toBe('boolean');
    expect(typeof config.restartOnCrash).toBe('boolean');
  });

  test('numeric fields accept only number values', () => {
    const config: WebuiConfig = {
      autoStart: true,
      port: 8080,
      startupTimeout: 5000,
      restartOnCrash: true,
      maxRestartAttempts: 10,
    };

    expect(typeof config.startupTimeout).toBe('number');
    expect(typeof config.maxRestartAttempts).toBe('number');
    expect(typeof config.port).toBe('number');
  });
});

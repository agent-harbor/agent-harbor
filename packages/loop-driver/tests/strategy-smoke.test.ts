/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Smoke tests that ensure core strategy modules compile and construct.
 */

import { describe, expect, it } from 'vitest';
import { LoopDriver, createLoopDriver } from '../src/driver.js';
import { PlanningStrategy } from '../src/strategies/planning.js';

describe('strategy smoke tests', () => {
  it('constructs the planning strategy', () => {
    const strategy = new PlanningStrategy();

    expect(strategy.name).toBe('PLANNING');
  });

  it('constructs the loop driver with minimal config', () => {
    const driver = createLoopDriver({
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/tmp/workspace',
      prompt: 'Implement a feature',
    });

    expect(driver).toBeInstanceOf(LoopDriver);
  });
});

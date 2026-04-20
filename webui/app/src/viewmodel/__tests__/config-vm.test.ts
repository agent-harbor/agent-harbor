/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Configuration Management ViewModel Tests
 *
 * Comprehensive test suite for configuration ViewModel functions:
 * - getSourceBadgeColor: color mapping for config sources
 * - getSourceLabel: label mapping for config sources
 * - formatConfigValue: value formatting by type
 * - groupBySection: section grouping by dotted keys
 * - filterConfig: search filtering
 * - validateConfigValue: value validation by type
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getSourceBadgeColor,
  getSourceLabel,
  formatConfigValue,
  groupBySection,
  filterConfig,
  validateConfigValue,
  type ConfigEntry,
  ALL_CONFIG_SOURCES,
  ALL_CONFIG_TYPES,
} from '../config-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createEntry(overrides?: Partial<ConfigEntry>): ConfigEntry {
  return {
    key: 'database.pool-size',
    value: '10',
    source: 'user',
    editable: true,
    description: 'Maximum database pool size',
    type: 'number',
    ...overrides,
  };
}

const sampleEntries: ConfigEntry[] = [
  createEntry({
    key: 'database.pool-size',
    value: '10',
    type: 'number',
    description: 'Maximum pool size',
  }),
  createEntry({
    key: 'database.host',
    value: 'localhost',
    type: 'string',
    description: 'Server hostname',
  }),
  createEntry({
    key: 'auth.provider',
    value: 'oauth',
    type: 'enum',
    enumValues: ['oauth', 'saml', 'local'],
    description: 'Auth provider',
  }),
  createEntry({
    key: 'auth.timeout',
    value: '3600',
    type: 'number',
    description: 'Timeout in seconds',
  }),
  createEntry({ key: 'debug', value: 'false', type: 'boolean', description: 'Debug mode' }),
  createEntry({
    key: 'billing.currency',
    value: 'USD',
    type: 'string',
    description: 'Currency code',
  }),
];

// =============================================================================
// getSourceBadgeColor
// =============================================================================

describe('getSourceBadgeColor', () => {
  it('returns muted for default', () => {
    expect(getSourceBadgeColor('default')).toBe('muted');
  });

  it('returns error for system', () => {
    expect(getSourceBadgeColor('system')).toBe('error');
  });

  it('returns info for user', () => {
    expect(getSourceBadgeColor('user')).toBe('info');
  });

  it('returns success for repo', () => {
    expect(getSourceBadgeColor('repo')).toBe('success');
  });

  it('returns warning for env', () => {
    expect(getSourceBadgeColor('env')).toBe('warning');
  });

  it('returns a value for all valid sources', () => {
    for (const source of ALL_CONFIG_SOURCES) {
      expect(getSourceBadgeColor(source)).toBeTruthy();
    }
  });
});

// =============================================================================
// getSourceLabel
// =============================================================================

describe('getSourceLabel', () => {
  it('returns Default for default', () => {
    expect(getSourceLabel('default')).toBe('Default');
  });

  it('returns System for system', () => {
    expect(getSourceLabel('system')).toBe('System');
  });

  it('returns User for user', () => {
    expect(getSourceLabel('user')).toBe('User');
  });

  it('returns Repository for repo', () => {
    expect(getSourceLabel('repo')).toBe('Repository');
  });

  it('returns Environment for env', () => {
    expect(getSourceLabel('env')).toBe('Environment');
  });
});

// =============================================================================
// formatConfigValue
// =============================================================================

describe('formatConfigValue', () => {
  it('formats boolean true', () => {
    expect(formatConfigValue(createEntry({ type: 'boolean', value: 'true' }))).toBe('true');
  });

  it('formats boolean false', () => {
    expect(formatConfigValue(createEntry({ type: 'boolean', value: 'false' }))).toBe('false');
  });

  it('formats number values', () => {
    expect(formatConfigValue(createEntry({ type: 'number', value: '42' }))).toBe('42');
  });

  it('formats string values', () => {
    expect(formatConfigValue(createEntry({ type: 'string', value: 'hello' }))).toBe('hello');
  });

  it('formats enum values', () => {
    expect(formatConfigValue(createEntry({ type: 'enum', value: 'oauth' }))).toBe('oauth');
  });
});

// =============================================================================
// groupBySection
// =============================================================================

describe('groupBySection', () => {
  it('returns empty map for empty input', () => {
    const groups = groupBySection([]);
    expect(groups.size).toBe(0);
  });

  it('groups by first key segment', () => {
    const groups = groupBySection(sampleEntries);
    expect(groups.has('database')).toBe(true);
    expect(groups.has('auth')).toBe(true);
    expect(groups.has('billing')).toBe(true);
    expect(groups.get('database')!).toHaveLength(2);
    expect(groups.get('auth')!).toHaveLength(2);
  });

  it('puts undotted keys into general section', () => {
    const groups = groupBySection(sampleEntries);
    expect(groups.has('general')).toBe(true);
    expect(groups.get('general')![0].key).toBe('debug');
  });

  it('preserves all entries', () => {
    const groups = groupBySection(sampleEntries);
    let total = 0;
    for (const entries of groups.values()) {
      total += entries.length;
    }
    expect(total).toBe(sampleEntries.length);
  });
});

// =============================================================================
// filterConfig
// =============================================================================

describe('filterConfig', () => {
  it('returns all entries for empty query', () => {
    expect(filterConfig(sampleEntries, '')).toEqual(sampleEntries);
  });

  it('returns all entries for whitespace query', () => {
    expect(filterConfig(sampleEntries, '   ')).toEqual(sampleEntries);
  });

  it('filters by key', () => {
    const result = filterConfig(sampleEntries, 'pool');
    expect(result).toHaveLength(1);
    expect(result[0].key).toBe('database.pool-size');
  });

  it('filters by value', () => {
    const result = filterConfig(sampleEntries, 'localhost');
    expect(result).toHaveLength(1);
    expect(result[0].key).toBe('database.host');
  });

  it('filters by description', () => {
    const result = filterConfig(sampleEntries, 'pool size');
    expect(result).toHaveLength(1);
    expect(result[0].key).toBe('database.pool-size');
  });

  it('is case-insensitive', () => {
    const result = filterConfig(sampleEntries, 'DATABASE');
    expect(result).toHaveLength(2);
  });

  it('returns empty for non-matching query', () => {
    const result = filterConfig(sampleEntries, 'zzz-nonexistent');
    expect(result).toHaveLength(0);
  });
});

// =============================================================================
// validateConfigValue
// =============================================================================

describe('validateConfigValue', () => {
  it('accepts any string for string type', () => {
    const result = validateConfigValue(createEntry({ type: 'string' }), 'anything');
    expect(result.valid).toBe(true);
  });

  it('accepts valid number', () => {
    const result = validateConfigValue(createEntry({ type: 'number' }), '42');
    expect(result.valid).toBe(true);
  });

  it('rejects non-numeric for number type', () => {
    const result = validateConfigValue(createEntry({ type: 'number' }), 'abc');
    expect(result.valid).toBe(false);
    expect(result.error).toBeDefined();
  });

  it('rejects empty string for number type', () => {
    const result = validateConfigValue(createEntry({ type: 'number' }), '');
    expect(result.valid).toBe(false);
  });

  it('accepts true for boolean type', () => {
    const result = validateConfigValue(createEntry({ type: 'boolean' }), 'true');
    expect(result.valid).toBe(true);
  });

  it('accepts false for boolean type', () => {
    const result = validateConfigValue(createEntry({ type: 'boolean' }), 'false');
    expect(result.valid).toBe(true);
  });

  it('rejects other values for boolean type', () => {
    const result = validateConfigValue(createEntry({ type: 'boolean' }), 'yes');
    expect(result.valid).toBe(false);
  });

  it('accepts valid enum value', () => {
    const entry = createEntry({ type: 'enum', enumValues: ['a', 'b', 'c'] });
    const result = validateConfigValue(entry, 'b');
    expect(result.valid).toBe(true);
  });

  it('rejects invalid enum value', () => {
    const entry = createEntry({ type: 'enum', enumValues: ['a', 'b', 'c'] });
    const result = validateConfigValue(entry, 'd');
    expect(result.valid).toBe(false);
    expect(result.error).toContain('a, b, c');
  });

  it('accepts enum value when no enumValues defined', () => {
    const entry = createEntry({ type: 'enum' });
    const result = validateConfigValue(entry, 'anything');
    expect(result.valid).toBe(true);
  });
});

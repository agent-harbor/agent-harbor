/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 13: Configuration Management ViewModel
 *
 * Pure presentation ViewModel for the configuration panel. Handles source
 * badge colors, labels, value formatting, section grouping, search filtering,
 * and value validation.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: specs/Public/Configuration.md
 *
 * **Usage**:
 * ```typescript
 * getSourceBadgeColor('user');                // 'info'
 * getSourceLabel('env');                      // 'Environment'
 * formatConfigValue(entry);                   // 'true' or '42'
 * groupBySection(entries);                    // Map<string, ConfigEntry[]>
 * filterConfig(entries, 'pool');              // filtered entries
 * validateConfigValue(entry, 'abc');          // { valid: false, error: '...' }
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Source scope of a configuration value.
 */
export type ConfigSource = 'default' | 'system' | 'user' | 'repo' | 'env';

/**
 * Data type of a configuration entry.
 */
export type ConfigType = 'string' | 'number' | 'boolean' | 'enum';

/**
 * A single configuration entry.
 */
export interface ConfigEntry {
  key: string;
  value: string;
  source: ConfigSource;
  editable: boolean;
  description?: string;
  type: ConfigType;
  enumValues?: string[];
}

/**
 * Result of validating a configuration value.
 */
export interface ValidationResult {
  valid: boolean;
  error?: string;
}

// =============================================================================
// Constants
// =============================================================================

/** All valid config sources, ordered by precedence (lowest to highest) */
export const ALL_CONFIG_SOURCES: readonly ConfigSource[] = [
  'default',
  'system',
  'user',
  'repo',
  'env',
] as const;

/** All valid config types */
export const ALL_CONFIG_TYPES: readonly ConfigType[] = [
  'string',
  'number',
  'boolean',
  'enum',
] as const;

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns a semantic color name for a configuration source badge.
 *
 * @param source - Configuration source
 * @returns Semantic color name
 */
export function getSourceBadgeColor(source: ConfigSource): string {
  switch (source) {
    case 'default':
      return 'muted';
    case 'system':
      return 'error';
    case 'user':
      return 'info';
    case 'repo':
      return 'success';
    case 'env':
      return 'warning';
    default:
      return 'muted';
  }
}

/**
 * Returns a human-readable label for a configuration source.
 *
 * @param source - Configuration source
 * @returns Display label
 */
export function getSourceLabel(source: ConfigSource): string {
  switch (source) {
    case 'default':
      return 'Default';
    case 'system':
      return 'System';
    case 'user':
      return 'User';
    case 'repo':
      return 'Repository';
    case 'env':
      return 'Environment';
    default:
      return 'Unknown';
  }
}

/**
 * Formats a configuration entry's value for display.
 *
 * Booleans are displayed as "true"/"false", numbers as-is, enum values as-is,
 * and strings are returned unchanged.
 *
 * @param entry - Configuration entry
 * @returns Formatted value string
 */
export function formatConfigValue(entry: ConfigEntry): string {
  switch (entry.type) {
    case 'boolean':
      return entry.value === 'true' ? 'true' : 'false';
    case 'number':
      return entry.value;
    case 'enum':
      return entry.value;
    case 'string':
    default:
      return entry.value;
  }
}

/**
 * Groups configuration entries by section (the first part of the dotted key).
 *
 * For example, "database.pool-size" goes into the "database" section.
 * Keys without a dot go into the "general" section.
 *
 * @param entries - Array of configuration entries
 * @returns Map of section name to entries in that section
 */
export function groupBySection(entries: ConfigEntry[]): Map<string, ConfigEntry[]> {
  const groups = new Map<string, ConfigEntry[]>();

  for (const entry of entries) {
    const dotIndex = entry.key.indexOf('.');
    const section = dotIndex >= 0 ? entry.key.slice(0, dotIndex) : 'general';

    const existing = groups.get(section);
    if (existing) {
      existing.push(entry);
    } else {
      groups.set(section, [entry]);
    }
  }

  return groups;
}

/**
 * Filters configuration entries by a search query.
 *
 * Matches against the key, value, and description (case-insensitive).
 *
 * @param entries - Array of configuration entries
 * @param query - Search query string
 * @returns Filtered array of matching entries
 */
export function filterConfig(entries: ConfigEntry[], query: string): ConfigEntry[] {
  if (!query.trim()) {
    return entries;
  }

  const lowerQuery = query.toLowerCase();

  return entries.filter(entry => {
    return (
      entry.key.toLowerCase().includes(lowerQuery) ||
      entry.value.toLowerCase().includes(lowerQuery) ||
      (entry.description && entry.description.toLowerCase().includes(lowerQuery))
    );
  });
}

/**
 * Validates a value for a given configuration entry.
 *
 * @param entry - Configuration entry with type information
 * @param value - Value to validate
 * @returns Validation result with optional error message
 */
export function validateConfigValue(entry: ConfigEntry, value: string): ValidationResult {
  switch (entry.type) {
    case 'number': {
      const num = Number(value);
      if (value.trim() === '' || isNaN(num)) {
        return { valid: false, error: 'Value must be a number' };
      }
      return { valid: true };
    }
    case 'boolean': {
      if (value !== 'true' && value !== 'false') {
        return { valid: false, error: 'Value must be "true" or "false"' };
      }
      return { valid: true };
    }
    case 'enum': {
      if (entry.enumValues && !entry.enumValues.includes(value)) {
        return {
          valid: false,
          error: `Value must be one of: ${entry.enumValues.join(', ')}`,
        };
      }
      return { valid: true };
    }
    case 'string':
    default:
      return { valid: true };
  }
}

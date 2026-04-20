/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Memory ViewModel Tests
 *
 * Pure unit tests for memory-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { MemoryFile, MemoryType } from '@agent-harbor/rest-client';
import {
  getMemoryTypeIcon,
  getMemoryTypeLabel,
  getMemoryTypeColor,
  formatFileSize,
  groupByType,
  filterMemoryFiles,
} from '../memory-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createMemoryFile(overrides: Partial<MemoryFile> = {}): MemoryFile {
  return {
    path: 'preferences.md',
    name: 'preferences.md',
    type: 'preference',
    size: 1024,
    lastModified: '2026-04-10T10:00:00Z',
    ...overrides,
  };
}

// =============================================================================
// getMemoryTypeIcon
// =============================================================================

describe('getMemoryTypeIcon', () => {
  it('returns icon for preference', () => {
    expect(getMemoryTypeIcon('preference')).toBe('sliders');
  });

  it('returns icon for decision', () => {
    expect(getMemoryTypeIcon('decision')).toBe('scale');
  });

  it('returns icon for procedure', () => {
    expect(getMemoryTypeIcon('procedure')).toBe('list-checks');
  });

  it('returns icon for episode', () => {
    expect(getMemoryTypeIcon('episode')).toBe('clock');
  });

  it('returns icon for context', () => {
    expect(getMemoryTypeIcon('context')).toBe('info');
  });
});

// =============================================================================
// getMemoryTypeLabel
// =============================================================================

describe('getMemoryTypeLabel', () => {
  it('returns label for preference', () => {
    expect(getMemoryTypeLabel('preference')).toBe('Preference');
  });

  it('returns label for decision', () => {
    expect(getMemoryTypeLabel('decision')).toBe('Decision');
  });

  it('returns label for procedure', () => {
    expect(getMemoryTypeLabel('procedure')).toBe('Procedure');
  });

  it('returns label for episode', () => {
    expect(getMemoryTypeLabel('episode')).toBe('Episode');
  });

  it('returns label for context', () => {
    expect(getMemoryTypeLabel('context')).toBe('Context');
  });
});

// =============================================================================
// getMemoryTypeColor
// =============================================================================

describe('getMemoryTypeColor', () => {
  it('returns color for preference', () => {
    expect(getMemoryTypeColor('preference')).toBe('cyan');
  });

  it('returns color for decision', () => {
    expect(getMemoryTypeColor('decision')).toBe('amber');
  });

  it('returns color for procedure', () => {
    expect(getMemoryTypeColor('procedure')).toBe('green');
  });

  it('returns color for episode', () => {
    expect(getMemoryTypeColor('episode')).toBe('purple');
  });

  it('returns color for context', () => {
    expect(getMemoryTypeColor('context')).toBe('blue');
  });
});

// =============================================================================
// formatFileSize
// =============================================================================

describe('formatFileSize', () => {
  it('formats bytes', () => {
    expect(formatFileSize(340)).toBe('340 B');
  });

  it('formats zero bytes', () => {
    expect(formatFileSize(0)).toBe('0 B');
  });

  it('formats exact kilobytes', () => {
    expect(formatFileSize(1024)).toBe('1 KB');
  });

  it('formats fractional kilobytes', () => {
    expect(formatFileSize(1229)).toBe('1.2 KB');
  });

  it('formats large kilobytes', () => {
    expect(formatFileSize(512 * 1024)).toBe('512 KB');
  });

  it('formats exact megabytes', () => {
    expect(formatFileSize(1024 * 1024)).toBe('1 MB');
  });

  it('formats fractional megabytes', () => {
    expect(formatFileSize(2.5 * 1024 * 1024)).toBe('2.5 MB');
  });

  it('formats 1023 bytes as bytes', () => {
    expect(formatFileSize(1023)).toBe('1023 B');
  });
});

// =============================================================================
// groupByType
// =============================================================================

describe('groupByType', () => {
  it('groups files by their type', () => {
    const files = [
      createMemoryFile({ name: 'pref1.md', type: 'preference' }),
      createMemoryFile({ name: 'dec1.md', type: 'decision' }),
      createMemoryFile({ name: 'pref2.md', type: 'preference' }),
      createMemoryFile({ name: 'proc1.md', type: 'procedure' }),
    ];

    const groups = groupByType(files);
    expect(groups.preference).toHaveLength(2);
    expect(groups.decision).toHaveLength(1);
    expect(groups.procedure).toHaveLength(1);
    expect(groups.episode).toHaveLength(0);
    expect(groups.context).toHaveLength(0);
  });

  it('returns empty arrays for all types when given empty input', () => {
    const groups = groupByType([]);
    const allTypes: MemoryType[] = ['preference', 'decision', 'procedure', 'episode', 'context'];
    for (const type of allTypes) {
      expect(groups[type]).toEqual([]);
    }
  });

  it('preserves file order within groups', () => {
    const files = [
      createMemoryFile({ name: 'b.md', type: 'preference' }),
      createMemoryFile({ name: 'a.md', type: 'preference' }),
    ];

    const groups = groupByType(files);
    expect(groups.preference[0]!.name).toBe('b.md');
    expect(groups.preference[1]!.name).toBe('a.md');
  });
});

// =============================================================================
// filterMemoryFiles
// =============================================================================

describe('filterMemoryFiles', () => {
  const files = [
    createMemoryFile({ name: 'coding-preferences.md', type: 'preference' }),
    createMemoryFile({ name: 'auth-architecture-decision.md', type: 'decision' }),
    createMemoryFile({ name: 'release-procedure.md', type: 'procedure' }),
    createMemoryFile({ name: '2026-03-15-auth-refactor.md', type: 'episode' }),
    createMemoryFile({ name: 'project-context.md', type: 'context' }),
  ];

  it('returns all files when query is empty and no type filter', () => {
    expect(filterMemoryFiles(files, '')).toHaveLength(5);
  });

  it('filters by query (case-insensitive)', () => {
    const result = filterMemoryFiles(files, 'auth');
    expect(result).toHaveLength(2);
    expect(result[0]!.name).toBe('auth-architecture-decision.md');
    expect(result[1]!.name).toBe('2026-03-15-auth-refactor.md');
  });

  it('filters by type', () => {
    const result = filterMemoryFiles(files, '', 'procedure');
    expect(result).toHaveLength(1);
    expect(result[0]!.name).toBe('release-procedure.md');
  });

  it('filters by both query and type', () => {
    const result = filterMemoryFiles(files, 'auth', 'decision');
    expect(result).toHaveLength(1);
    expect(result[0]!.name).toBe('auth-architecture-decision.md');
  });

  it('returns empty when query matches nothing', () => {
    expect(filterMemoryFiles(files, 'nonexistent')).toHaveLength(0);
  });

  it('trims whitespace from query', () => {
    const result = filterMemoryFiles(files, '  release  ');
    expect(result).toHaveLength(1);
    expect(result[0]!.name).toBe('release-procedure.md');
  });
});

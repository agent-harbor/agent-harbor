/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context Files Panel ViewModel Tests
 *
 * Covers:
 * - applyEvent with 'added', 'removed', 'snapshot' kinds
 * - grouped property groups files by reason
 * - totalCount tracks the file count
 * - formatFileCount formatting
 * - groupByReason helper
 * - Edge cases: empty, single file, duplicate paths, unknown kind
 */

import { describe, it, expect } from 'vitest';
import {
  ContextFilesVM,
  formatFileCount,
  groupByReason,
  type ContextFileInfo,
} from '@agent-harbor/webui-shared/viewmodel/context-files-vm';

// =============================================================================
// Fixtures
// =============================================================================

function makeFile(overrides?: Partial<ContextFileInfo>): ContextFileInfo {
  return {
    path: 'src/main.ts',
    contentHash: 'abc123',
    reason: 'requested',
    ...overrides,
  };
}

// =============================================================================
// formatFileCount
// =============================================================================

describe('formatFileCount', () => {
  it('returns "No files" for zero', () => {
    expect(formatFileCount(0)).toBe('No files');
  });

  it('returns "1 file" for one', () => {
    expect(formatFileCount(1)).toBe('1 file');
  });

  it('returns plural for multiple files', () => {
    expect(formatFileCount(5)).toBe('5 files');
    expect(formatFileCount(100)).toBe('100 files');
  });
});

// =============================================================================
// groupByReason
// =============================================================================

describe('groupByReason', () => {
  it('returns empty groups for empty input', () => {
    const result = groupByReason([]);
    expect(result.agentsMd).toEqual([]);
    expect(result.referencedGuides).toEqual([]);
    expect(result.requested).toEqual([]);
  });

  it('groups files correctly by reason', () => {
    const files: ContextFileInfo[] = [
      makeFile({ path: 'AGENTS.md', reason: 'agents_md' }),
      makeFile({ path: 'docs/guide.md', reason: 'referenced_guide' }),
      makeFile({ path: 'src/main.ts', reason: 'requested' }),
      makeFile({ path: 'CLAUDE.md', reason: 'agents_md' }),
    ];

    const result = groupByReason(files);
    expect(result.agentsMd).toHaveLength(2);
    expect(result.referencedGuides).toHaveLength(1);
    expect(result.requested).toHaveLength(1);
  });

  it('handles single reason type', () => {
    const files = [
      makeFile({ path: 'a.md', reason: 'agents_md' }),
      makeFile({ path: 'b.md', reason: 'agents_md' }),
    ];

    const result = groupByReason(files);
    expect(result.agentsMd).toHaveLength(2);
    expect(result.referencedGuides).toHaveLength(0);
    expect(result.requested).toHaveLength(0);
  });
});

// =============================================================================
// ContextFilesVM
// =============================================================================

describe('ContextFilesVM', () => {
  describe('initial state', () => {
    it('starts empty', () => {
      const vm = new ContextFilesVM();
      expect(vm.totalCount).toBe(0);
      expect(vm.allFiles).toEqual([]);
      expect(vm.countText).toBe('No files');
    });
  });

  describe('applyEvent - added', () => {
    it('adds files to the map', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts' }), makeFile({ path: 'src/b.ts' })]);

      expect(vm.totalCount).toBe(2);
      expect(vm.allFiles.map(f => f.path)).toEqual(['src/a.ts', 'src/b.ts']);
    });

    it('updates existing file on duplicate path', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts', contentHash: 'hash1' })]);
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts', contentHash: 'hash2' })]);

      expect(vm.totalCount).toBe(1);
      expect(vm.allFiles[0]!.contentHash).toBe('hash2');
    });

    it('accumulates across multiple events', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts' })]);
      vm.applyEvent('added', [makeFile({ path: 'src/b.ts' })]);

      expect(vm.totalCount).toBe(2);
    });
  });

  describe('applyEvent - removed', () => {
    it('removes files by path', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [
        makeFile({ path: 'src/a.ts' }),
        makeFile({ path: 'src/b.ts' }),
        makeFile({ path: 'src/c.ts' }),
      ]);

      vm.applyEvent('removed', [makeFile({ path: 'src/b.ts' })]);

      expect(vm.totalCount).toBe(2);
      expect(vm.allFiles.map(f => f.path)).toEqual(['src/a.ts', 'src/c.ts']);
    });

    it('ignores removal of non-existent path', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts' })]);
      vm.applyEvent('removed', [makeFile({ path: 'src/nonexistent.ts' })]);

      expect(vm.totalCount).toBe(1);
    });

    it('handles removing all files', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts' })]);
      vm.applyEvent('removed', [makeFile({ path: 'src/a.ts' })]);

      expect(vm.totalCount).toBe(0);
      expect(vm.countText).toBe('No files');
    });
  });

  describe('applyEvent - snapshot', () => {
    it('replaces all files', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/old.ts' })]);

      vm.applyEvent('snapshot', [
        makeFile({ path: 'src/new-a.ts' }),
        makeFile({ path: 'src/new-b.ts' }),
      ]);

      expect(vm.totalCount).toBe(2);
      expect(vm.allFiles.map(f => f.path)).toEqual(['src/new-a.ts', 'src/new-b.ts']);
    });

    it('snapshot with empty array clears all files', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts' })]);
      vm.applyEvent('snapshot', []);

      expect(vm.totalCount).toBe(0);
    });
  });

  describe('applyEvent - unknown kind', () => {
    it('ignores unknown event kinds', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [makeFile({ path: 'src/a.ts' })]);
      vm.applyEvent('unknown_kind', [makeFile({ path: 'src/b.ts' })]);

      expect(vm.totalCount).toBe(1);
    });
  });

  describe('grouped', () => {
    it('groups files by reason', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [
        makeFile({ path: 'AGENTS.md', reason: 'agents_md' }),
        makeFile({ path: 'docs/arch.md', reason: 'referenced_guide' }),
        makeFile({ path: 'specs/api.md', reason: 'referenced_guide' }),
        makeFile({ path: 'src/main.ts', reason: 'requested' }),
      ]);

      const g = vm.grouped;
      expect(g.agentsMd).toHaveLength(1);
      expect(g.referencedGuides).toHaveLength(2);
      expect(g.requested).toHaveLength(1);
    });

    it('returns empty groups when no files', () => {
      const vm = new ContextFilesVM();
      const g = vm.grouped;
      expect(g.agentsMd).toEqual([]);
      expect(g.referencedGuides).toEqual([]);
      expect(g.requested).toEqual([]);
    });
  });

  describe('countText', () => {
    it('formats correctly for various counts', () => {
      const vm = new ContextFilesVM();
      expect(vm.countText).toBe('No files');

      vm.applyEvent('added', [makeFile({ path: 'a.ts' })]);
      expect(vm.countText).toBe('1 file');

      vm.applyEvent('added', [makeFile({ path: 'b.ts' }), makeFile({ path: 'c.ts' })]);
      expect(vm.countText).toBe('3 files');
    });
  });

  describe('allFiles sorting', () => {
    it('returns files sorted by path', () => {
      const vm = new ContextFilesVM();
      vm.applyEvent('added', [
        makeFile({ path: 'z/last.ts' }),
        makeFile({ path: 'a/first.ts' }),
        makeFile({ path: 'm/middle.ts' }),
      ]);

      expect(vm.allFiles.map(f => f.path)).toEqual(['a/first.ts', 'm/middle.ts', 'z/last.ts']);
    });
  });
});

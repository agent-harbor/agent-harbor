/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context Files Panel Component Tests
 *
 * Tests rendering with mock data: empty state, files grouped by reason,
 * expand/collapse behavior.
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { ContextFilesPanel } from '@agent-harbor/webui-shared/components/task-details/ContextFilesPanel';
import type { ContextFilesGrouped } from '@agent-harbor/webui-shared/viewmodel/context-files-vm';

describe('ContextFilesPanel', () => {
  afterEach(() => {
    cleanup();
  });

  const emptyGrouped: ContextFilesGrouped = {
    agentsMd: [],
    referencedGuides: [],
    requested: [],
  };

  const populatedGrouped: ContextFilesGrouped = {
    agentsMd: [
      { path: 'AGENTS.md', contentHash: 'h1', reason: 'agents_md' },
      { path: 'CLAUDE.md', contentHash: 'h2', reason: 'agents_md' },
    ],
    referencedGuides: [
      { path: 'docs/architecture.md', contentHash: 'h3', reason: 'referenced_guide' },
    ],
    requested: [
      { path: 'specs/api.md', contentHash: 'h4', reason: 'requested' },
      { path: 'specs/auth.md', contentHash: 'h5', reason: 'requested' },
    ],
  };

  describe('collapsed state (default)', () => {
    it('renders the panel with data-testid', () => {
      render(() => <ContextFilesPanel grouped={emptyGrouped} totalCount={0} />);

      expect(screen.getByTestId('context-files-panel')).toBeTruthy();
    });

    it('shows "Context Files" header text', () => {
      render(() => <ContextFilesPanel grouped={emptyGrouped} totalCount={0} />);

      expect(screen.getByText('Context Files')).toBeTruthy();
    });

    it('shows file count text for zero files', () => {
      render(() => <ContextFilesPanel grouped={emptyGrouped} totalCount={0} />);

      expect(screen.getByText('No files')).toBeTruthy();
    });

    it('shows the count once, as "N files", when files exist', () => {
      render(() => <ContextFilesPanel grouped={populatedGrouped} totalCount={5} />);

      expect(screen.queryByText('5')).toBeNull();
      expect(screen.getByText('5 files')).toBeTruthy();
    });

    it('does not show file list when collapsed', () => {
      render(() => <ContextFilesPanel grouped={populatedGrouped} totalCount={5} />);

      expect(screen.queryByTestId('context-files-body')).toBeNull();
    });
  });

  describe('expand/collapse', () => {
    it('expands when header is clicked', async () => {
      render(() => <ContextFilesPanel grouped={populatedGrouped} totalCount={5} />);

      const header = screen.getByText('Context Files').closest('button')!;
      await fireEvent.click(header);

      expect(screen.getByTestId('context-files-body')).toBeTruthy();
    });

    it('collapses when header is clicked twice', async () => {
      render(() => <ContextFilesPanel grouped={populatedGrouped} totalCount={5} />);

      const header = screen.getByText('Context Files').closest('button')!;
      await fireEvent.click(header);
      expect(screen.getByTestId('context-files-body')).toBeTruthy();

      await fireEvent.click(header);
      expect(screen.queryByTestId('context-files-body')).toBeNull();
    });
  });

  describe('expanded with files', () => {
    it('shows file paths when expanded', async () => {
      render(() => <ContextFilesPanel grouped={populatedGrouped} totalCount={5} />);

      const header = screen.getByText('Context Files').closest('button')!;
      await fireEvent.click(header);

      expect(screen.getByText('AGENTS.md')).toBeTruthy();
      expect(screen.getByText('CLAUDE.md')).toBeTruthy();
      expect(screen.getByText('docs/architecture.md')).toBeTruthy();
      expect(screen.getByText('specs/api.md')).toBeTruthy();
      expect(screen.getByText('specs/auth.md')).toBeTruthy();
    });

    it('shows section headers', async () => {
      render(() => <ContextFilesPanel grouped={populatedGrouped} totalCount={5} />);

      const header = screen.getByText('Context Files').closest('button')!;
      await fireEvent.click(header);

      expect(screen.getByText('Agent Instructions')).toBeTruthy();
      expect(screen.getByText('Referenced Guides')).toBeTruthy();
      expect(screen.getByText('Requested Files')).toBeTruthy();
    });
  });

  describe('expanded empty state', () => {
    it('shows empty message when no files', async () => {
      render(() => <ContextFilesPanel grouped={emptyGrouped} totalCount={0} />);

      const header = screen.getByText('Context Files').closest('button')!;
      await fireEvent.click(header);

      expect(screen.getByText('No context files loaded')).toBeTruthy();
    });
  });
});

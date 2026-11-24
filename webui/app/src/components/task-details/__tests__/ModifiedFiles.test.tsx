/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ModifiedFiles } from '@agent-harbor/webui-shared/components/task-details/ModifiedFiles';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('ModifiedFiles', () => {
  afterEach(() => cleanup());

  it('renders a supplied workspace-pending message instead of the generic empty state', () => {
    const message = 'Workspace inspection will be available when the session workspace is ready.';
    const logPath = writeTestLog('modified-files-empty-pending', `message=${message}`);

    render(() => (
      <ModifiedFiles
        files={[]}
        searchQuery=""
        onSearchChange={() => undefined}
        statusFilter="all"
        onStatusFilterChange={() => undefined}
        onFileSelect={() => undefined}
        emptyMessage={message}
        emptyTone="muted"
      />
    ));

    const state = screen.getByTestId('modified-files-empty-state');
    expect(state.textContent, `log: ${logPath}`).toBe(message);
    expect(state.className, `log: ${logPath}`).toContain('text-muted');
    expect(screen.queryByText('No files match the current filters'), `log: ${logPath}`).toBeNull();
  });

  it('shows comparison context above dirty worktree file lists', () => {
    const note =
      'Compared with HEAD and worktree; dirty in-place sessions can include changes that existed before this session.';
    const logPath = writeTestLog('modified-files-comparison-note', `note=${note}`);

    render(() => (
      <ModifiedFiles
        files={[
          {
            path: '.ah/backlog.md',
            status: 'modified',
            linesAdded: 110,
            linesRemoved: 41,
          },
        ]}
        searchQuery=""
        onSearchChange={() => undefined}
        statusFilter="all"
        onStatusFilterChange={() => undefined}
        onFileSelect={() => undefined}
        comparisonNote={note}
      />
    ));

    expect(screen.getByText(note).textContent, `log: ${logPath}`).toBe(note);
    expect(screen.getByText('.ah/backlog.md'), `log: ${logPath}`).toBeTruthy();
  });

  it('keeps the file list constrained inside the sidebar section', () => {
    const logPath = writeTestLog(
      'modified-files-constrained-layout',
      'expected flex column root with hidden overflow and scrollable list',
    );

    render(() => (
      <ModifiedFiles
        files={Array.from({ length: 12 }, (_, index) => ({
          path: `crates/example/src/file_${index}.rs`,
          status: 'modified',
          linesAdded: index + 1,
          linesRemoved: index,
        }))}
        searchQuery=""
        onSearchChange={() => undefined}
        statusFilter="all"
        onStatusFilterChange={() => undefined}
        onFileSelect={() => undefined}
      />
    ));

    const panel = screen.getByTestId('modified-files-panel');
    expect(panel.className, `log: ${logPath}`).toContain('flex');
    expect(panel.className, `log: ${logPath}`).toContain('overflow-hidden');

    const list = screen.getByText('crates/example/src/file_0.rs').closest('.overflow-y-auto');
    expect(list?.className, `log: ${logPath}`).toContain('min-h-0');
    expect(list?.className, `log: ${logPath}`).toContain('flex-1');
  });
});

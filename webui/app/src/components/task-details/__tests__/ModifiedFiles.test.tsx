/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ModifiedFiles } from '../ModifiedFiles';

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
});

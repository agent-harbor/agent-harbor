/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

import { fileInspectionEmptyState } from '../session-inspection-errors';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('fileInspectionEmptyState', () => {
  it('shows inspection progress while files are loading', () => {
    const logPath = writeTestLog('file-inspection-loading', 'loading=true');

    const state = fileInspectionEmptyState(null, true);

    expect(state.message, `log: ${logPath}`).toBe('Inspecting session files...');
    expect(state.tone, `log: ${logPath}`).toBe('muted');
  });

  it('treats remote executor routing gaps as a pending workspace state', () => {
    const rawError =
      "session 'abc' uses remote workspace provider 'remote-devcontainer' on 'unknown host'; cannot inspect files or diffs without a live executor route";
    const logPath = writeTestLog('file-inspection-remote-pending', `rawError=${rawError}`);

    const state = fileInspectionEmptyState(rawError);

    expect(state.message, `log: ${logPath}`).toBe(
      'Workspace inspection will be available when the session workspace is ready.',
    );
    expect(state.tone, `log: ${logPath}`).toBe('muted');
    expect(state.message, `log: ${logPath}`).not.toContain('unknown host');
  });

  it('keeps unexpected inspection failures visible', () => {
    const rawError = "session 'abc' file 'Cargo.toml' was not found";
    const logPath = writeTestLog('file-inspection-unexpected-error', `rawError=${rawError}`);

    const state = fileInspectionEmptyState(rawError);

    expect(state.message, `log: ${logPath}`).toBe(rawError);
    expect(state.tone, `log: ${logPath}`).toBe('warning');
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

import {
  FLEET_FILES_UNAVAILABLE_MESSAGE,
  fileInspectionEmptyState,
  isFleetSession,
  sessionFilesErrorText,
} from '../session-inspection-errors';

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

  it('says no file changed, not a filter result, when there are no files at all', () => {
    expect(fileInspectionEmptyState(null, false, false).message).toBe('No files changed yet');
    expect(fileInspectionEmptyState(null, false, true).message).toBe(
      'No files match the current filters',
    );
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

describe('a fleet session whose files this daemon does not relay', () => {
  it('plb_areq7_a_fleet_sessions_files_are_a_muted_notice_not_a_warning', () => {
    expect(isFleetSession({ 'agentHarbor.server': 'hub' })).toBe(true);
    expect(isFleetSession({})).toBe(false);
    expect(isFleetSession(undefined)).toBe(false);
    const fleet = { 'agentHarbor.server': 'hub' };
    const other = () => "Session with ID 'x' not found";
    // A 404 on a fleet session is the relay missing; on a local session it is a real miss.
    expect(sessionFilesErrorText(404, fleet, other)).toBe(FLEET_FILES_UNAVAILABLE_MESSAGE);
    expect(sessionFilesErrorText(404, {}, other)).toBe(other());
    expect(sessionFilesErrorText(500, fleet, other)).toBe(other());
    expect(fileInspectionEmptyState(FLEET_FILES_UNAVAILABLE_MESSAGE)).toEqual({
      message: FLEET_FILES_UNAVAILABLE_MESSAGE,
      tone: 'muted',
    });
  });
});

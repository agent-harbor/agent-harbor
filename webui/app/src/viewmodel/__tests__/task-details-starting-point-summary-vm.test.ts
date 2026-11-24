/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

import { buildTaskDetailsStartingPointSummary } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-summary-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('Task Details starting-point summary VM', () => {
  it('builds image-backed selected artifact metadata', () => {
    const summary = buildTaskDetailsStartingPointSummary({
      baseSnapshot: {
        kind: 'starting-point-image',
        id: 'sp-m66-layer4-clean',
        contentId: 'sha256:m66-layer4-selected',
      },
      startingPointSelection: {
        kind: 'image-backed',
        startingPointId: 'sp-m66-layer4-clean',
        selectedArtifactIdentity: 'sha256:m66-layer4-selected',
        fallbackReason: 'clean launch reused the tracked branch Layer-4 artifact',
      },
      startingPointFallbackReason: 'clean launch reused the tracked branch Layer-4 artifact',
    });
    const logPath = writeTestLog(
      'task-details-starting-point-summary-image',
      JSON.stringify(summary),
    );

    expect(summary, `log: ${logPath}`).toEqual({
      kind: 'starting-point-summary',
      title: 'Starting point',
      selectionKind: 'image-backed',
      snapshotKind: 'starting-point-image',
      startingPointId: 'sp-m66-layer4-clean',
      selectedArtifactIdentity: 'sha256:m66-layer4-selected',
      fallbackReason: 'clean launch reused the tracked branch Layer-4 artifact',
    });
  });

  it('builds fallback-only metadata when no selected artifact is available', () => {
    const summary = buildTaskDetailsStartingPointSummary({
      baseSnapshot: {
        kind: 'snapshot',
        id: 'ordinary-agentharborfs-snapshot',
        contentId: 'ordinary-snapshot-content',
      },
      startingPointFallbackReason:
        'no compatible Layer-4 artifact matched, so launch used filesystem clean fallback',
    });
    const logPath = writeTestLog(
      'task-details-starting-point-summary-fallback',
      JSON.stringify(summary),
    );

    expect(summary, `log: ${logPath}`).toEqual({
      kind: 'starting-point-summary',
      title: 'Starting point',
      fallbackReason:
        'no compatible Layer-4 artifact matched, so launch used filesystem clean fallback',
    });
    expect(summary?.snapshotKind, `log: ${logPath}`).toBeUndefined();
  });

  it('returns null when the session has no starting-point metadata', () => {
    const summary = buildTaskDetailsStartingPointSummary({
      baseSnapshot: {
        kind: 'snapshot',
        id: 'ordinary-agentharborfs-snapshot',
        contentId: 'ordinary-snapshot-content',
      },
    });
    const logPath = writeTestLog('task-details-starting-point-summary-empty', String(summary));

    expect(summary, `log: ${logPath}`).toBeNull();
  });
});

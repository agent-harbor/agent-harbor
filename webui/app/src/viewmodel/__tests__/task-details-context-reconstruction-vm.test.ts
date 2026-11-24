/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { buildTaskDetailsContextReconstructionHint } from '@agent-harbor/webui-shared/viewmodel/task-details-context-reconstruction-vm';

describe('Task Details context-reconstruction hint VM', () => {
  it('builds a replay hint carrying the server warning', () => {
    expect(
      buildTaskDetailsContextReconstructionHint({
        contextReconstruction: 'replay',
        contextReconstructionWarning: '  AntiGravity cannot resume a restored session  ',
      }),
    ).toEqual({
      kind: 'context-reconstruction-hint',
      method: 'replay',
      label: 'Context replayed',
      warning: 'AntiGravity cannot resume a restored session',
    });
  });

  it('builds a hint without a warning when the server sent none', () => {
    expect(buildTaskDetailsContextReconstructionHint({ contextReconstruction: 'replay' })).toEqual({
      kind: 'context-reconstruction-hint',
      method: 'replay',
      label: 'Context replayed',
    });
  });

  it('builds no hint for a session that was not reconstructed', () => {
    expect(buildTaskDetailsContextReconstructionHint(null)).toBeNull();
    expect(buildTaskDetailsContextReconstructionHint({})).toBeNull();
    expect(
      buildTaskDetailsContextReconstructionHint({
        contextReconstruction: '  ',
        contextReconstructionWarning: 'ignored without a method',
      }),
    ).toBeNull();
  });
});

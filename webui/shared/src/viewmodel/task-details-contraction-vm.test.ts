/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { ExecutionContractRecord } from '@agent-harbor/rest-client';
import { describe, expect, it } from 'vitest';

import { NO_REASON_RECORDED, buildContractionPanel } from './task-details-contraction-vm.js';

function record(
  contraction: ExecutionContractRecord['contract']['contraction'],
): ExecutionContractRecord {
  return {
    id: 'ctr_1',
    digest: 'sha256:1',
    contract: {
      schemaVersion: 1,
      fields: {},
      grants: {},
      policyRevision: 'sha256:p',
      ...(contraction ? { contraction } : {}),
    },
    origins: {},
    caller: { kind: 'manual' },
    createdAt: '2026-11-20T00:00:00Z',
  };
}

describe('buildContractionPanel', () => {
  it('lists each removed repository with its own reason, falling back to the record reason', () => {
    const panel = buildContractionPanel(
      record({
        startingPoint: 'sp-agent-harbor',
        artifact: 'sha256:publication',
        cacheMode: 'composable',
        remainingRepositories: ['agent-harbor'],
        removedRepositories: ['infra', 'platform'],
        removedArtifacts: ['sha256:infra', 'sha256:platform'],
        reason: 'admission offered the largest admissible selection',
        removalReasons: { infra: 'provider openai not allowed on infra' },
      }),
    );
    expect(panel?.fullSelection).toBe(false);
    expect(panel?.removedRepositories.map(r => r.text)).toEqual([
      'removed infra: provider openai not allowed on infra',
      'removed platform: admission offered the largest admissible selection',
    ]);
    expect(panel?.lines).toEqual([
      'starting point sp-agent-harbor (composable cache, artifact sha256:publication)',
      'removed infra: provider openai not allowed on infra',
      'removed platform: admission offered the largest admissible selection',
      'remaining agent-harbor',
      'removed artifacts sha256:infra, sha256:platform',
      'reason: admission offered the largest admissible selection',
    ]);
  });

  it('says full selection for an empty contraction, and nothing for a session without one', () => {
    const full = buildContractionPanel(
      record({
        startingPoint: 'sp',
        artifact: 'sha256:a',
        cacheMode: 'whole-workspace',
        remainingRepositories: ['agent-harbor'],
      }),
    );
    expect(full?.fullSelection).toBe(true);
    expect(full?.removedRepositories).toEqual([]);
    expect(full?.lines).toEqual([
      'starting point sp (whole-workspace cache, artifact sha256:a)',
      'full selection: nothing removed',
      'remaining agent-harbor',
    ]);
    expect(buildContractionPanel(record(undefined))).toBeNull();
    expect(buildContractionPanel(null)).toBeNull();
  });

  it('shows a removed repository without any recorded reason as such, not as a guess', () => {
    const panel = buildContractionPanel(
      record({
        startingPoint: 'sp',
        artifact: 'sha256:a',
        cacheMode: 'composable',
        remainingRepositories: ['a'],
        removedRepositories: ['b'],
      }),
    );
    expect(panel?.removedRepositories).toEqual([
      { repository: 'b', reason: NO_REASON_RECORDED, text: `removed b: ${NO_REASON_RECORDED}` },
    ]);
  });
});

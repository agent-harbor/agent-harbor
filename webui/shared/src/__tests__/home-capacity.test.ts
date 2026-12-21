/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import type { AccountLimits } from '@agent-harbor/rest-client';
import {
  aggregateInferenceByType,
  assessCloudFit,
  computeWeightShape,
  DEFAULT_CLOUD_TARGETS,
  DEFAULT_CONCURRENCY_CONFIG,
  deriveLiveActivityFromEvent,
  formatBytesCompact,
  formatCpuDuration,
  slugifyTaskTitle,
} from '../lib/fleet-summary/home-capacity.js';

const NOW = 1_770_000_000_000;

function makeAccount(
  agent: string,
  name: string,
  used5h: number | null,
  noLimitSource = false,
  state: 'now' | 'at' = 'now',
): AccountLimits {
  return {
    account_id: `${agent}:${name}`,
    agent,
    name,
    limit_provider: agent,
    plan_tier: 'max_20x',
    signed_in: 'signed_in',
    availability: {
      state,
      available_at_ms: state === 'at' ? NOW + 1_800_000 : null,
      reason: null,
      stale: false,
    },
    windows:
      used5h !== null
        ? [
            {
              window_kind: 'rolling_5h',
              scope: '',
              label: null,
              used_percent: used5h,
              used: null,
              limit_value: null,
              unit: null,
              status: used5h >= 100 ? 'limited' : 'ok',
              reset_at_ms: NOW + 3 * 3_600_000,
              window_seconds: 18_000,
              observed_at_ms: NOW,
              freshness: 'fresh',
              source: 'proxy_header',
              source_detail: null,
              device_id: 'hub',
            },
          ]
        : [],
    credentials: [],
    collectors: [],
    no_limit_source: noLimitSource,
  };
}

describe('home-capacity pure calculations', () => {
  it('aggregates accounts by provider type and separates 5h rolling depletion target from unlimited billing', () => {
    const accounts: AccountLimits[] = [
      makeAccount('claude', 'c1', 5), // (0.85 - 0.05) / 0.20 = 4
      makeAccount('claude', 'c2', 65), // (0.85 - 0.65) / 0.20 = 1
      makeAccount('claude', 'c3', 92), // past 0.85 depletion target -> 0
      makeAccount('codex', 'api-1', null, true), // unlimited -> 6
      makeAccount('opencode', 'oc-1', null, true), // unlimited -> 6
    ];

    const grouped = aggregateInferenceByType(accounts, NOW, DEFAULT_CONCURRENCY_CONFIG);

    const claude = grouped.find(g => g.providerType === 'claude');
    expect(claude).toBeDefined();
    expect(claude!.displayName).toBe('Claude');
    expect(claude!.usableAccounts).toBe(3);
    expect(claude!.totalAccounts).toBe(3);
    expect(claude!.advisableMaxConcurrent).toBe(5);
    expect(claude!.billingMode).toBe('rolling_window');

    const codex = grouped.find(g => g.providerType === 'codex');
    expect(codex!.advisableMaxConcurrent).toBe(6);
    expect(codex!.billingMode).toBe('unlimited');

    const opencode = grouped.find(g => g.providerType === 'opencode');
    expect(opencode!.displayName).toBe('OpenCode');
    expect(opencode!.advisableMaxConcurrent).toBe(6);
  });

  it('evaluates cloud-fit verdicts so large monorepos overflow upstream clouds and fit Agent Harbor Cloud', () => {
    const largeMonorepo = {
      workspaceName: 'agent-harbor-monorepo',
      diskNeededGib: 44.0,
      peakRamGib: 20.0,
      baseWorkspaceBytes: 18_400_000_000,
      source: 'measured',
    };

    const verdicts = assessCloudFit(largeMonorepo, DEFAULT_CLOUD_TARGETS, 0.1);
    const byId = Object.fromEntries(verdicts.map(v => [v.target.id, v]));

    expect(byId['claude-code-web']!.verdict).toBe('does_not_fit');
    expect(byId['claude-code-web']!.selectable).toBe(false);
    expect(byId['claude-code-web']!.reason).toContain('30 GiB disk');

    expect(byId['codex-cloud']!.verdict).toBe('does_not_fit');
    expect(byId['codex-cloud']!.selectable).toBe(false);

    expect(byId['cursor-cloud']!.verdict).toBe('does_not_fit');
    expect(byId['cursor-cloud']!.bottleneckDimension).toBe('ram');

    expect(byId['agent-harbor-cloud']!.verdict).toBe('fits');
    expect(byId['agent-harbor-cloud']!.selectable).toBe(true);
  });

  it('derives live SSE activity labels and kebab-case task slugs', () => {
    expect(
      deriveLiveActivityFromEvent({
        type: 'workspace',
        status: 'ready',
        working_copy_mode: 'overlay',
        duration_ms: 8,
      }),
    ).toBe('CoW workspace ready · 8ms');
    expect(
      deriveLiveActivityFromEvent({
        type: 'tool_use',
        tool_name: 'bash',
        tool_args: { command: 'cargo check -p ah-rest-server' },
      }),
    ).toBe('Running incremental build…');
    expect(
      deriveLiveActivityFromEvent({
        type: 'file_edit',
        file_path: 'crates/ah-rest-server/src/server.rs',
      }),
    ).toBe('Editing src/server.rs');
    expect(
      deriveLiveActivityFromEvent({
        type: 'tool_use',
        tool_name: 'run_command',
        tool_args: { cmd: 'yarn vitest run' },
      }),
    ).toBe('Running tests…');

    expect(slugifyTaskTitle('Fix TLS cert reload race on SIGHUP')).toBe(
      'fix-tls-cert-reload-race-on-sighup',
    );
  });

  it('computes CPU/RAM weight-shape quantiles and burstiness classification', () => {
    const steady = computeWeightShape([0.48, 0.52, 0.55, 0.51, 0.58], 'gib', 4.0);
    expect(steady.burstiness).toBe('steady');
    expect(steady.peak).toBe(0.58);

    const spiky = computeWeightShape([0.2, 0.25, 0.22, 0.28, 0.3, 3.4], 'cores', 4.0);
    expect(spiky.burstiness).toBe('spiky');
    expect(spiky.p95).toBeGreaterThanOrEqual(spiky.p50);

    expect(formatBytesCompact(14.2 * 1024 * 1024)).toBe('14.2 MiB');
    expect(formatCpuDuration(18_400)).toBe('18.4s');
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../helpers/artifacts';
import { AgentHarborSidebar } from '../helpers/webview';
import { waitForStatusBarText } from '../helpers/workbench';

interface Sample {
  sampleIndex: number;
  loadToFirstPaintMs: number;
  mode: string;
}

interface Distribution {
  count: number;
  minMs: number;
  medianMs: number;
  p95Ms: number;
  maxMs: number;
}

function fullBenchEnabled(): boolean {
  return /^(1|true|yes)$/i.test(process.env['AH_IDE_BENCH_FULL'] ?? '');
}

function sampleCount(): number {
  const configured = Number.parseInt(process.env['AH_IDE_BENCH_RUNS'] ?? '', 10);
  if (Number.isFinite(configured) && configured > 0) {
    return configured;
  }
  return fullBenchEnabled() ? 30 : 3;
}

function optionalBudgetMs(): number | undefined {
  const configured = Number.parseFloat(process.env['AH_IDE_BENCH_WARN_COLD_START_MS'] ?? '');
  return Number.isFinite(configured) && configured > 0 ? configured : undefined;
}

function percentile(sorted: number[], value: number): number {
  if (sorted.length === 1) {
    return sorted[0] ?? 0;
  }
  const rank = (Math.min(Math.max(value, 0), 100) / 100) * (sorted.length - 1);
  const lowerIndex = Math.floor(rank);
  const upperIndex = Math.ceil(rank);
  const lower = sorted[lowerIndex] ?? 0;
  const upper = sorted[Math.min(upperIndex, sorted.length - 1)] ?? lower;
  return lower + (upper - lower) * (rank - lowerIndex);
}

function distribution(samples: Sample[]): Distribution {
  const values = samples
    .map(sample => sample.loadToFirstPaintMs)
    .sort((left, right) => left - right);
  return {
    count: values.length,
    minMs: values[0] ?? 0,
    medianMs: percentile(values, 50),
    p95Ms: percentile(values, 95),
    maxMs: values[values.length - 1] ?? 0,
  };
}

async function closeSidebarView(): Promise<void> {
  await browser.switchToFrame(null);
  await browser.executeWorkbench(async vscode => {
    await vscode.commands.executeCommand('workbench.action.closeSidebar');
  });
}

describe('Agent Harbor VS Code cold-start benchmark', () => {
  it('bench_vscode_cold_start records load-to-first-sidebar-paint distribution as warning-only', async function () {
    const samplesToRun = sampleCount();
    this.timeout(Math.max(90_000, samplesToRun * 20_000));

    await waitForStatusBarText('AH ● connected', 10_000);
    const samples: Sample[] = [];

    for (let index = 0; index < samplesToRun; index += 1) {
      await closeSidebarView();
      const start = performance.now();
      const sidebar = await AgentHarborSidebar.open();
      await sidebar.waitForRoot(10_000);
      const loadToFirstPaintMs = performance.now() - start;
      samples.push({
        sampleIndex: index,
        loadToFirstPaintMs,
        mode: 'sidebar-open-to-first-sidebar-paint',
      });
    }

    const stats = distribution(samples);
    const budgetMs = optionalBudgetMs();
    const budgetStatus =
      budgetMs === undefined ? 'unconfigured' : stats.p95Ms > budgetMs ? 'warning' : 'ok';
    const evidencePath = await writeEvidence('bench_vscode_cold_start', {
      benchmark: 'bench_vscode_cold_start',
      editor: 'vscode',
      config: {
        mode: fullBenchEnabled() ? 'ci' : 'smoke',
        samples: samplesToRun,
        warningBudgetMs: budgetMs,
      },
      environment: {
        platform: process.platform,
        arch: process.arch,
        ci: /^(1|true|yes)$/i.test(process.env['CI'] ?? ''),
        browserVersion: (() => {
          const capabilities = browser.capabilities as Record<string, unknown>;
          return typeof capabilities['browserVersion'] === 'string'
            ? capabilities['browserVersion']
            : undefined;
        })(),
      },
      distribution: stats,
      budget: {
        metric: 'load_to_first_paint.p95_ms',
        budgetMs,
        observedMs: stats.p95Ms,
        status: budgetStatus,
      },
      samples,
      limitation:
        'This WDIO surface measures sidebar open to first webview paint after the VS Code session has activated the extension and connected to a pre-warmed daemon. It is warning-only and does not yet claim a package-load cold-start baseline.',
    });

    expect(samples).toHaveLength(samplesToRun);
    expect(stats.p95Ms).toBeGreaterThan(0);
    console.log(`bench_vscode_cold_start evidence=${evidencePath} budgetStatus=${budgetStatus}`);
  });
});

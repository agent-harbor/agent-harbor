/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure calculation helpers for the New Conversation Capacity Dashboard,
 * cloud-fit execution target picker, live SSE task activity labels, and
 * CoW storage / CPU / RAM weight-shape indicators
 * (specs/Design-System/WebUI/home.md HOME-50..53;
 * specs/3rd-Party-Agents/Cloud-Coding-Agents-Summary.md).
 *
 * Mirrors `crates/ah-rest-api-contract/src/home_capacity.rs`.
 */

import type {
  AccountLimits,
  AccountTypeCapacity,
  BurstinessKind,
  CloudFitAssessment,
  CloudFitVerdict,
  ExecutionTarget,
  InferenceBillingMode,
  ResourceWeightShape,
  WorkspaceFootprint,
} from '@agent-harbor/rest-client';

export interface ConcurrencyConfig {
  depletionTarget5h: number;
  depletionTargetWeekly: number;
  horizonHours: number;
  prior5hBurnPerSessionPerHour: number;
  priorWeeklyBurnPerSessionPerHour: number;
  maxConcurrentPerRollingAccount: number;
  maxConcurrentPerUnlimitedAccount: number;
}

export const DEFAULT_CONCURRENCY_CONFIG: ConcurrencyConfig = {
  depletionTarget5h: 0.85,
  depletionTargetWeekly: 0.9,
  horizonHours: 1.0,
  prior5hBurnPerSessionPerHour: 0.2,
  priorWeeklyBurnPerSessionPerHour: 0.02,
  maxConcurrentPerRollingAccount: 4,
  maxConcurrentPerUnlimitedAccount: 6,
};

/** Default cloud targets grounded in `specs/3rd-Party-Agents/Cloud-Coding-Agents-Summary.md`. */
export const DEFAULT_CLOUD_TARGETS: readonly ExecutionTarget[] = [
  {
    id: 'claude-code-web',
    kind: 'upstream_cloud',
    label: 'Claude Code Web',
    provider: 'anthropic',
    vcpus: 4,
    ramGib: 16.0,
    diskGib: 30.0,
    storageKind: 'Ephemeral VM',
  },
  {
    id: 'codex-cloud',
    kind: 'upstream_cloud',
    label: 'Codex Cloud',
    provider: 'openai',
    vcpus: 4,
    ramGib: 16.0,
    diskGib: 32.0,
    storageKind: 'Ephemeral VM',
  },
  {
    id: 'cursor-cloud',
    kind: 'upstream_cloud',
    label: 'Cursor Cloud',
    provider: 'cursor',
    vcpus: 4,
    ramGib: 15.6,
    diskGib: 247.0,
    storageKind: 'Ephemeral VM',
  },
  {
    id: 'agent-harbor-cloud',
    kind: 'agent_harbor_cloud',
    label: 'Agent Harbor Cloud',
    provider: 'agent-harbor',
    vcpus: 16,
    ramGib: 64.0,
    diskGib: 250.0,
    storageKind: 'CoW NVMe',
  },
];

export function normalizeProviderType(agent: string, limitProvider: string): string {
  const raw = agent.trim().toLowerCase();
  if (raw) {
    if (raw === 'claude-code' || raw === 'claude_code' || raw === 'anthropic') return 'claude';
    if (raw === 'openai' || raw === 'chatgpt' || raw === 'openai-chatgpt') return 'codex';
    if (raw === 'google' || raw === 'agy' || raw === 'antigravity') return 'gemini';
    if (raw === 'open-code' || raw === 'open_code') return 'opencode';
    return raw;
  }
  const prov = limitProvider.trim().toLowerCase();
  if (prov === 'anthropic') return 'claude';
  if (prov === 'openai' || prov === 'openai-chatgpt') return 'codex';
  if (prov === 'google') return 'gemini';
  return prov || 'other';
}

export function providerDisplayName(providerType: string): string {
  switch (providerType.trim().toLowerCase()) {
    case 'claude':
    case 'anthropic':
    case 'claude-code':
      return 'Claude';
    case 'codex':
    case 'openai':
    case 'openai-chatgpt':
      return 'Codex';
    case 'gemini':
    case 'google':
    case 'antigravity':
      return 'Gemini';
    case 'opencode':
    case 'open-code':
      return 'OpenCode';
    case 'cursor':
      return 'Cursor';
    case 'grok':
    case 'grok-build':
      return 'Grok';
    case 'copilot':
    case 'github-copilot':
      return 'Copilot';
    default:
      return providerType ? providerType.charAt(0).toUpperCase() + providerType.slice(1) : 'Other';
  }
}

/**
 * Estimates advisable max concurrent sessions for one account at `nowMs`,
 * respecting 5-hour rolling limits + depletion target vs. unlimited/API billing.
 */
export function computeAccountAdvisableConcurrency(
  account: AccountLimits,
  nowMs: number,
  config: ConcurrencyConfig = DEFAULT_CONCURRENCY_CONFIG,
): { advisable: number; hasRolling5h: boolean } {
  const signedOut =
    account.signed_in === 'signed_out' ||
    account.signed_in === 'invalid' ||
    account.availability.reason === 'signed_out' ||
    account.availability.reason === 'invalid';

  const fiveHourAbsent =
    (account as { five_hour_limit?: { state?: string } | null }).five_hour_limit?.state ===
    'absent';

  const rolling5h = fiveHourAbsent
    ? undefined
    : account.windows.find(w => w.scope === '' && w.window_kind === 'rolling_5h');

  if (signedOut || account.availability.state === 'at') {
    return { advisable: 0, hasRolling5h: Boolean(rolling5h) };
  }

  const weekly = account.windows.find(w => w.scope === '' && w.window_kind === 'weekly');
  const hasRolling5h = Boolean(rolling5h);
  const isUnlimited = account.no_limit_source || (!rolling5h && !weekly);

  if (isUnlimited) {
    return { advisable: config.maxConcurrentPerUnlimitedAccount, hasRolling5h: false };
  }

  let sessions = hasRolling5h
    ? config.maxConcurrentPerRollingAccount
    : config.maxConcurrentPerUnlimitedAccount;
  const horizon = Math.max(0.25, config.horizonHours);

  if (rolling5h) {
    const used = Math.min(100, Math.max(0, rolling5h.used_percent ?? 0)) / 100;
    const resetsInHours =
      rolling5h.reset_at_ms !== null
        ? Math.max(0, (rolling5h.reset_at_ms - nowMs) / 3_600_000)
        : 5.0;
    if (resetsInHours > 0) {
      const span = Math.max(0.25, Math.min(horizon, resetsInHours));
      const usable = Math.max(0, config.depletionTarget5h - used);
      const burn = Math.max(0.01, config.prior5hBurnPerSessionPerHour);
      sessions = Math.min(sessions, usable / (burn * span));
    }
  }

  if (weekly) {
    const used = Math.min(100, Math.max(0, weekly.used_percent ?? 0)) / 100;
    const resetsInHours =
      weekly.reset_at_ms !== null ? Math.max(0, (weekly.reset_at_ms - nowMs) / 3_600_000) : 168.0;
    if (resetsInHours > 0) {
      const span = Math.max(1.0, Math.min(horizon, resetsInHours));
      const usable = Math.max(0, config.depletionTargetWeekly - used);
      const burn = Math.max(0.001, config.priorWeeklyBurnPerSessionPerHour);
      sessions = Math.min(sessions, usable / (burn * span));
    }
  }

  return {
    advisable: Number.isFinite(sessions) && sessions > 0 ? Math.floor(sessions + 1e-9) : 0,
    hasRolling5h,
  };
}

/**
 * Aggregates accounts by provider / account type (`Claude`, `Codex`, `Gemini`,
 * `OpenCode`, …) and computes advisable max concurrency per type.
 */
export function aggregateInferenceByType(
  accounts: readonly AccountLimits[],
  nowMs: number,
  config: ConcurrencyConfig = DEFAULT_CONCURRENCY_CONFIG,
): AccountTypeCapacity[] {
  const groups = new Map<
    string,
    {
      total: number;
      usable: number;
      rolling5h: number;
      unlimited: number;
      limited: number;
      headroomSum: number;
      headroomCount: number;
      advisable: number;
      soonestReset: number | undefined;
    }
  >();

  for (const account of accounts) {
    const key = normalizeProviderType(account.agent, account.limit_provider);
    let acc = groups.get(key);
    if (!acc) {
      acc = {
        total: 0,
        usable: 0,
        rolling5h: 0,
        unlimited: 0,
        limited: 0,
        headroomSum: 0,
        headroomCount: 0,
        advisable: 0,
        soonestReset: undefined,
      };
      groups.set(key, acc);
    }

    acc.total += 1;
    const { advisable, hasRolling5h } = computeAccountAdvisableConcurrency(account, nowMs, config);
    acc.advisable += advisable;

    if (hasRolling5h) acc.rolling5h += 1;
    const hasAnyWindow = account.windows.some(
      w =>
        w.scope === '' &&
        (w.window_kind === 'rolling_5h' ||
          w.window_kind === 'weekly' ||
          w.window_kind === 'daily' ||
          w.window_kind === 'monthly'),
    );
    if (account.no_limit_source || !hasAnyWindow) acc.unlimited += 1;

    const signedOut =
      account.signed_in === 'signed_out' ||
      account.signed_in === 'invalid' ||
      account.availability.reason === 'signed_out' ||
      account.availability.reason === 'invalid';

    if (!signedOut && account.availability.state === 'now') {
      acc.usable += 1;
    } else if (account.availability.state === 'at') {
      acc.limited += 1;
      const resetMs = account.availability.available_at_ms;
      if (resetMs !== null && (acc.soonestReset === undefined || resetMs < acc.soonestReset)) {
        acc.soonestReset = resetMs;
      }
    }

    let maxUsed: number | null = null;
    for (const w of account.windows) {
      if (w.scope === '' && w.used_percent !== null) {
        maxUsed = maxUsed === null ? w.used_percent : Math.max(maxUsed, w.used_percent);
      }
    }
    if (maxUsed !== null) {
      acc.headroomSum += Math.min(100, Math.max(0, 100 - maxUsed));
      acc.headroomCount += 1;
    }
  }

  const out: AccountTypeCapacity[] = [];
  for (const [providerType, acc] of groups.entries()) {
    const billingMode: InferenceBillingMode =
      acc.rolling5h > 0 && acc.unlimited > 0
        ? 'mixed'
        : acc.unlimited > 0 && acc.rolling5h === 0
          ? 'unlimited'
          : 'rolling_window';

    const avgHeadroomPercent =
      acc.headroomCount > 0
        ? Math.round(acc.headroomSum / acc.headroomCount)
        : acc.unlimited > 0
          ? 100
          : undefined;

    out.push({
      providerType,
      displayName: providerDisplayName(providerType),
      usableAccounts: acc.usable,
      totalAccounts: acc.total,
      rolling5hAccounts: acc.rolling5h,
      unlimitedAccounts: acc.unlimited,
      limitedAccounts: acc.limited,
      ...(avgHeadroomPercent !== undefined ? { avgHeadroomPercent } : {}),
      advisableMaxConcurrent: acc.advisable,
      ...(acc.soonestReset !== undefined ? { soonestResetAtMs: acc.soonestReset } : {}),
      billingMode,
    });
  }

  return out.sort(
    (a, b) =>
      b.advisableMaxConcurrent - a.advisableMaxConcurrent ||
      a.displayName.localeCompare(b.displayName),
  );
}

/**
 * Evaluates cloud-fit verdicts for each execution target against the active
 * workspace footprint (default 10% headroom matching Workspace-Cloud-Fit-Monitor).
 */
export function assessCloudFit(
  footprint: WorkspaceFootprint,
  targets: readonly ExecutionTarget[] = DEFAULT_CLOUD_TARGETS,
  headroomFraction = 0.1,
): CloudFitAssessment[] {
  const margin = Math.max(0.5, 1 - Math.min(0.5, Math.max(0, headroomFraction)));
  return targets.map(target => {
    const diskRatio = target.diskGib > 0 ? footprint.diskNeededGib / target.diskGib : Infinity;
    const ramRatio = target.ramGib > 0 ? footprint.peakRamGib / target.ramGib : Infinity;
    const diskOver = footprint.diskNeededGib > target.diskGib;
    const ramOver = footprint.peakRamGib > target.ramGib;

    if (diskOver || ramOver) {
      const diskWins = diskOver && (!ramOver || diskRatio >= ramRatio);
      const bottleneckDimension = diskWins ? 'disk' : 'ram';
      const reason = diskWins
        ? `Exceeds ${Math.round(target.diskGib)} GiB disk (needs ${footprint.diskNeededGib.toFixed(1)} GiB)`
        : `Exceeds ${target.ramGib.toFixed(1).replace(/\.0$/, '')} GiB RAM (needs ${footprint.peakRamGib.toFixed(1)} GiB)`;
      return {
        target,
        verdict: 'does_not_fit' as CloudFitVerdict,
        selectable: false,
        reason,
        bottleneckDimension,
      };
    }

    if (diskRatio > margin || ramRatio > margin) {
      const diskTight = diskRatio >= ramRatio;
      const bottleneckDimension = diskTight ? 'disk' : 'ram';
      const reason = diskTight
        ? `Tight on disk (${footprint.diskNeededGib.toFixed(1)} / ${Math.round(target.diskGib)} GiB)`
        : `Tight on RAM (${footprint.peakRamGib.toFixed(1)} / ${target.ramGib.toFixed(1).replace(/\.0$/, '')} GiB)`;
      return {
        target,
        verdict: 'fits_tight' as CloudFitVerdict,
        selectable: true,
        reason,
        bottleneckDimension,
      };
    }

    return {
      target,
      verdict: 'fits' as CloudFitVerdict,
      selectable: true,
      reason: `${Math.round(diskRatio * 100)}% disk · ${Math.round(ramRatio * 100)}% RAM`,
    };
  });
}

/**
 * Computes a compact quantile/density weight shape (mean, p50, p95, peak,
 * burstiness) from raw CPU or memory observations.
 */
export function computeWeightShape(
  samples: readonly number[],
  unit: string,
  capacityReference: number,
): ResourceWeightShape {
  const clean = samples.filter(v => Number.isFinite(v) && v >= 0).sort((a, b) => a - b);
  if (clean.length === 0) {
    return {
      unit,
      mean: 0,
      p50: 0,
      p95: 0,
      peak: 0,
      capacityReference: Math.max(1, capacityReference),
      burstiness: 'steady',
      sampleCount: 0,
    };
  }
  const n = clean.length;
  const mean = clean.reduce((s, v) => s + v, 0) / n;
  const pct = (q: number) => clean[Math.min(n - 1, Math.round((n - 1) * q))]!;
  const p50 = pct(0.5);
  const p95 = pct(0.95);
  const peak = clean[n - 1]!;
  let burstiness: BurstinessKind = 'steady';
  if (mean > 1e-6) {
    const ratio = peak / mean;
    burstiness = ratio < 1.6 ? 'steady' : ratio < 3.0 ? 'moderate' : 'spiky';
  }
  const r2 = (v: number) => Math.round(v * 100) / 100;
  return {
    unit,
    mean: r2(mean),
    p50: r2(p50),
    p95: r2(p95),
    peak: r2(peak),
    capacityReference: Math.max(1, capacityReference, peak),
    burstiness,
    sampleCount: n,
  };
}

/** Converts a prompt or title into a concise kebab-case task slug. */
export function slugifyTaskTitle(input: string, maxLen = 34): string {
  const cleaned = input
    .toLowerCase()
    .replace(/['"`]/g, '')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  if (!cleaned) return 'untitled-task';
  if (cleaned.length <= maxLen) return cleaned;
  const cut = cleaned.slice(0, maxLen);
  const lastDash = cut.lastIndexOf('-');
  return (lastDash >= 12 ? cut.slice(0, lastDash) : cut).replace(/-+$/, '');
}

function shortPath(path: string): string {
  const parts = path.trim().split('/').filter(Boolean);
  if (parts.length <= 2) return path.trim();
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
}

export interface SessionEventLike {
  type?: string;
  status?: string;
  working_copy_mode?: string;
  duration_ms?: number;
  file_path?: string;
  tool_name?: string;
  tool_args?: unknown;
  outcome?: string;
}

/**
 * Derives a crisp, scannable one-line live activity string from a session SSE
 * event (HOME-52).
 */
export function deriveLiveActivityFromEvent(event: SessionEventLike): string | null {
  switch (event.type) {
    case 'workspace': {
      const status = (event.status ?? '').toLowerCase();
      if (status === 'provisioning') return 'Provisioning CoW workspace…';
      if (status === 'error') return 'Workspace setup failed';
      if (status === 'ready') {
        const mode = (event.working_copy_mode ?? 'overlay').toLowerCase();
        const prefix =
          mode === 'overlay' || mode === 'snapshot' ? 'CoW workspace ready' : 'Workspace ready';
        return typeof event.duration_ms === 'number' && event.duration_ms >= 0
          ? `${prefix} · ${Math.round(event.duration_ms)}ms`
          : prefix;
      }
      return null;
    }
    case 'file_edit':
      return event.file_path ? `Editing ${shortPath(event.file_path)}` : 'Editing file…';
    case 'file_read':
      return event.file_path ? `Reading ${shortPath(event.file_path)}` : 'Reading file…';
    case 'tool_use': {
      const tool = (event.tool_name ?? 'tool').toLowerCase();
      const argsStr =
        typeof event.tool_args === 'string'
          ? event.tool_args.toLowerCase()
          : JSON.stringify(event.tool_args ?? '').toLowerCase();
      if (
        tool === 'bash' ||
        tool === 'shell' ||
        tool === 'run_command' ||
        tool === 'exec' ||
        tool === 'terminal'
      ) {
        if (
          argsStr.includes('test') ||
          argsStr.includes('vitest') ||
          argsStr.includes('pytest') ||
          argsStr.includes('nextest')
        ) {
          return 'Running tests…';
        }
        if (
          argsStr.includes('build') ||
          argsStr.includes('cargo check') ||
          argsStr.includes('clippy') ||
          argsStr.includes('tsc')
        ) {
          return 'Running incremental build…';
        }
        if (argsStr.includes('git ')) return 'Running git command…';
        return 'Running shell command…';
      }
      return `Running ${event.tool_name ?? 'tool'}…`;
    }
    case 'thought':
      return 'Reasoning…';
    case 'plan':
      return 'Updating plan…';
    case 'turn_complete':
      return 'Turn complete';
    case 'session_started':
      return 'Session active';
    case 'session_awaiting_input':
    case 'agent_question':
      return 'Waiting on your input';
    case 'session_resumed':
      return 'Resumed';
    case 'session_ended': {
      const outcome = (event.outcome ?? 'completed').toLowerCase();
      if (outcome === 'failed') return 'Failed';
      if (outcome === 'cancelled') return 'Cancelled';
      return 'Completed';
    }
    case 'status': {
      const s = (event.status ?? '').toLowerCase();
      if (s === 'provisioning') return 'Provisioning CoW workspace…';
      if (s === 'queued') return 'Queued';
      if (s === 'running') return 'Running';
      if (s === 'completed' || s === 'awaiting_cleanup') return 'Completed';
      if (s === 'failed') return 'Failed';
      if (s === 'cancelled') return 'Cancelled';
      return null;
    }
    default:
      return null;
  }
}

export function formatBytesCompact(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const kib = 1024;
  const mib = kib * 1024;
  const gib = mib * 1024;
  if (bytes >= gib) return `${(bytes / gib).toFixed(bytes >= 10 * gib ? 1 : 2)} GiB`;
  if (bytes >= mib) return `${(bytes / mib).toFixed(bytes >= 100 * mib ? 0 : 1)} MiB`;
  if (bytes >= kib) return `${(bytes / kib).toFixed(0)} KiB`;
  return `${Math.round(bytes)} B`;
}

export function formatCpuDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0.0s';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
}

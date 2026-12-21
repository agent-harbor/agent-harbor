/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ViewModel for the New Conversation Capacity Dashboard right sidebar
 * (`HomeFleetSidebar`, specs/Design-System/WebUI/home.md HOME-50).
 *
 * Answers at a glance:
 * 1. "Do you have the inference and compute capacity to launch additional
 *    sessions on your fleet right now? How many?"
 * 2. "Where can the next session run?" — one-click cloud-fit execution target
 *    picker across Your Fleet (local/on-prem), Upstream Provider Clouds, and
 *    Agent Harbor Cloud.
 *
 * Pure ViewModel over injected services (WTA-AREQ3): never imports `apiClient`,
 * `fetch`, or router hooks directly.
 */

import {
  createEffect,
  createMemo,
  createSignal,
  onCleanup,
  untrack,
  type Accessor,
} from 'solid-js';

import type {
  AccountLimits,
  AccountLimitsEvent,
  AccountLimitWindow,
  AccountTypeCapacity,
  CloudFitAssessment,
  ExecutionTarget,
  FleetServer,
  HomeCapacitySnapshot,
  WorkspaceFootprint,
} from '@agent-harbor/rest-client';
import {
  summarizeAccounts,
  type AccountsSummary,
} from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import {
  CPU_TARGET,
  cpuDemand,
  type ExecutorCpu,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import {
  aggregateInferenceByType,
  assessCloudFit,
  DEFAULT_CLOUD_TARGETS,
} from '@agent-harbor/webui-shared/lib/fleet-summary/home-capacity';
import {
  fmtDuration,
  type RemedySummary,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type { FleetPulseVM, Indicator } from '../../components/fleet-pulse/fleet-pulse-vm';
import { flattenSessions, initiativeSessions } from '../../components/sidebar/workspace-tree';
import type { HomeTree, SessionNode } from './home-tree';
import type { HomeFleetServices } from './services';

export type FleetReadState = 'loading' | 'ready' | 'unavailable' | 'error';

/** One live machine / executor row in the Fleet sidebar. */
export interface FleetMachineRow {
  name: string;
  state: 'online' | 'connecting' | 'offline';
  activeAgents: number | null;
  tokensPerSec: number | null;
  /** CPU demand ratio (0..∞, where 1.0 = 100% of cores); null when not reported. */
  load: number | null;
  /** Raw CPU utilization ratio (0..1); null when not reported. */
  cpuUtil: number | null;
  overloaded: boolean;
  cores: number | null;
  url: string | null;
}

export interface HomeFleetSidebarOptions {
  pulse: FleetPulseVM | undefined;
  services: HomeFleetServices | undefined;
  tree: Accessor<HomeTree>;
  /** True while the Capacity sidebar is mounted and visible. */
  active: Accessor<boolean>;
  navigate: (path: string) => void;
  /** Currently selected execution target id (controlled by HomePageVM). */
  selectedTargetId?: Accessor<string>;
  /** Called when the user clicks a fitting execution destination in the picker. */
  onSelectTarget?: (assessment: CloudFitAssessment) => void;
}

const UNAVAILABLE_STATUSES = new Set([401, 403, 404, 405, 501]);

const DEFAULT_FALLBACK_FOOTPRINT: WorkspaceFootprint = {
  workspaceName: 'workspace',
  diskNeededGib: 18.0,
  peakRamGib: 8.0,
  baseWorkspaceBytes: 4 * 1024 * 1024 * 1024,
  source: 'estimated',
};

function isUnavailableError(error: unknown): boolean {
  const status = (error as { status?: unknown } | null)?.status;
  return typeof status === 'number' && UNAVAILABLE_STATUSES.has(status);
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function patchWindow(
  windows: readonly AccountLimitWindow[],
  next: AccountLimitWindow,
): AccountLimitWindow[] {
  let replaced = false;
  const out = windows.map(w => {
    if (w.window_kind === next.window_kind && w.scope === next.scope) {
      replaced = true;
      return next;
    }
    return w;
  });
  return replaced ? out : [...out, next];
}

function liveSessionsFromTree(tree: HomeTree): SessionNode[] {
  const forests = tree.initiatives.flatMap(initiativeSessions);
  return flattenSessions(forests).map(entry => entry.node);
}

export function formatResetCountdown(resetAtMs: number | undefined, nowMs: number): string | null {
  if (resetAtMs === undefined) return null;
  const secs = Math.max(0, (resetAtMs - nowMs) / 1000);
  return secs > 0 ? fmtDuration(secs) : null;
}

export function createHomeFleetSidebarVM(options: HomeFleetSidebarOptions) {
  const { pulse, services, tree, active, navigate } = options;
  const now = () => services?.now?.() ?? pulse?.now() ?? Date.now();

  const [servers, setServers] = createSignal<FleetServer[]>([]);
  const [serversState, setServersState] = createSignal<FleetReadState>(
    services ? 'loading' : 'unavailable',
  );
  const [serversError, setServersError] = createSignal<string | null>(null);

  const [rawAccounts, setRawAccounts] = createSignal<AccountLimits[]>([]);
  const [accountsNowMs, setAccountsNowMs] = createSignal<number>(now());
  const [accountsState, setAccountsState] = createSignal<FleetReadState>(
    services ? 'loading' : 'unavailable',
  );
  const [accountsError, setAccountsError] = createSignal<string | null>(null);

  const [serverCapacity, setServerCapacity] = createSignal<HomeCapacitySnapshot | null>(null);

  const [internalSelectedTargetId, setInternalSelectedTargetId] =
    createSignal<string>('local-fleet');
  const selectedTargetId = () => options.selectedTargetId?.() ?? internalSelectedTargetId();

  let serversSeq = 0;
  const readServers = async () => {
    if (!services) return;
    const seq = ++serversSeq;
    try {
      const list = await services.listServers();
      if (seq !== serversSeq) return;
      setServers(list);
      setServersState('ready');
      setServersError(null);
    } catch (error) {
      if (seq !== serversSeq) return;
      if (isUnavailableError(error)) {
        setServersState('unavailable');
        setServersError(null);
      } else if (serversState() !== 'ready') {
        setServersState('error');
        setServersError(errorMessage(error));
      }
    }
  };

  let accountsSeq = 0;
  const readAccounts = async () => {
    if (!services) return;
    const seq = ++accountsSeq;
    try {
      const list = await services.listAccountLimits();
      if (seq !== accountsSeq) return;
      setRawAccounts(list.accounts ?? []);
      setAccountsNowMs(list.now_ms || now());
      setAccountsState('ready');
      setAccountsError(null);
    } catch (error) {
      if (seq !== accountsSeq) return;
      if (isUnavailableError(error)) {
        setAccountsState('unavailable');
        setAccountsError(null);
      } else if (accountsState() !== 'ready') {
        setAccountsState('error');
        setAccountsError(errorMessage(error));
      }
    }
  };

  let capacitySeq = 0;
  const readHomeCapacity = async () => {
    if (!services?.getHomeCapacity) return;
    const seq = ++capacitySeq;
    try {
      const snapshot = await services.getHomeCapacity();
      if (seq !== capacitySeq) return;
      setServerCapacity(snapshot);
    } catch {
      // Older servers without `/api/v1/fleet/home-capacity` fall back cleanly to
      // client-side aggregation over `/account-limits` + `/fleet/servers`.
    }
  };

  const applyAccountEvent = (event: AccountLimitsEvent) => {
    switch (event.type) {
      case 'snapshot':
        setRawAccounts(event.data.accounts ?? []);
        setAccountsNowMs(event.data.now_ms || now());
        setAccountsState('ready');
        setAccountsError(null);
        break;
      case 'window_updated':
        setAccountsNowMs(event.data.now_ms || now());
        setRawAccounts(prev =>
          prev.map(acc =>
            acc.account_id === event.data.account_id
              ? {
                  ...acc,
                  availability: event.data.availability,
                  windows: patchWindow(acc.windows, event.data.window),
                }
              : acc,
          ),
        );
        break;
      case 'credentials_updated':
        setAccountsNowMs(event.data.now_ms || now());
        setRawAccounts(prev =>
          prev.map(acc =>
            acc.account_id === event.data.account_id
              ? {
                  ...acc,
                  signed_in: event.data.signed_in,
                  plan_tier: event.data.plan_tier,
                  availability: event.data.availability,
                  credentials: event.data.credentials,
                }
              : acc,
          ),
        );
        break;
      default:
        break;
    }
  };

  // Read and subscribe while the Capacity sidebar is active on screen.
  createEffect(() => {
    if (!services || !active()) return;
    void untrack(readServers);
    void untrack(readAccounts);
    void untrack(readHomeCapacity);
    const subscription = untrack(() => services.subscribeAccountLimits?.(applyAccountEvent));
    if (subscription) onCleanup(() => subscription.close());
    if (services.pollMs > 0) {
      const hidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';
      const timer = setInterval(() => {
        if (hidden()) return;
        void readServers();
        void readAccounts();
        void readHomeCapacity();
      }, services.pollMs);
      onCleanup(() => clearInterval(timer));
    }
  });

  // Live session counts from the active tree (used as fallback when pulse/balance isn't served).
  const treeCounts = createMemo(() => {
    const sessions = liveSessionsFromTree(tree());
    let working = 0;
    let waiting = 0;
    let queued = 0;
    for (const s of sessions) {
      const st = s.status.toLowerCase();
      if (s.inbox > 0 || st === 'waiting' || st === 'awaiting_input' || st === 'needs_input') {
        waiting++;
      } else if (st === 'queued' || st === 'starting' || st === 'provisioning') {
        queued++;
      } else if (st === 'running' || st === 'working' || st === 'active' || st === 'resuming') {
        working++;
      }
    }
    return { working, waiting, queued };
  });

  const workingCount = createMemo(() => {
    const latest = pulse?.latest();
    return latest ? latest.activeAgents : treeCounts().working;
  });

  const waitingCount = createMemo(() => {
    const fromInbox = pulse?.waitingOnYou();
    if (fromInbox !== null && fromInbox !== undefined) return fromInbox;
    return treeCounts().waiting;
  });

  const queuedCount = createMemo(() => treeCounts().queued);

  /**
   * Unified live machine/executor inventory: merges CPU samples, live SSE
   * per-executor activity frames, and connected fleet servers.
   */
  const machines = createMemo<FleetMachineRow[]>(() => {
    const byName = new Map<string, FleetMachineRow>();

    const cpuFeed = pulse?.executorCpu();
    const cpuRows: readonly ExecutorCpu[] = cpuFeed?.state === 'ready' ? cpuFeed.value : [];
    for (const c of cpuRows) {
      const demand = cpuDemand(c);
      byName.set(c.executor, {
        name: c.executor,
        state: c.online ? 'online' : 'offline',
        activeAgents: null,
        tokensPerSec: null,
        load: c.online ? demand.demand : null,
        cpuUtil: c.online ? c.cpu_util : null,
        overloaded: c.online && demand.overloaded,
        cores: c.cores,
        url: null,
      });
    }

    const frameExecutors = pulse?.latest()?.executors ?? [];
    for (const e of frameExecutors) {
      const existing = byName.get(e.deviceName);
      if (existing) {
        byName.set(e.deviceName, {
          ...existing,
          state: e.online ? 'online' : 'offline',
          activeAgents: e.activeAgents,
          tokensPerSec: e.tokensPerSec,
        });
      } else {
        byName.set(e.deviceName, {
          name: e.deviceName,
          state: e.online ? 'online' : 'offline',
          activeAgents: e.activeAgents,
          tokensPerSec: e.tokensPerSec,
          load: null,
          cpuUtil: null,
          overloaded: false,
          cores: null,
          url: null,
        });
      }
    }

    if (serversState() === 'ready') {
      for (const s of servers()) {
        const normalizedState: FleetMachineRow['state'] =
          s.state === 'online' ? 'online' : s.state === 'connecting' ? 'connecting' : 'offline';
        const existing = byName.get(s.name);
        if (existing) {
          byName.set(s.name, {
            ...existing,
            url: s.url,
            state: existing.state === 'online' ? 'online' : normalizedState,
          });
        } else {
          byName.set(s.name, {
            name: s.name,
            state: normalizedState,
            activeAgents: null,
            tokensPerSec: null,
            load: null,
            cpuUtil: null,
            overloaded: false,
            cores: null,
            url: s.url,
          });
        }
      }
    }

    const orderRank = (state: FleetMachineRow['state']) =>
      state === 'online' ? 0 : state === 'connecting' ? 1 : 2;
    return [...byName.values()].sort((a, b) => {
      const rank = orderRank(a.state) - orderRank(b.state);
      if (rank !== 0) return rank;
      const agentsDiff = (b.activeAgents ?? -1) - (a.activeAgents ?? -1);
      if (agentsDiff !== 0) return agentsDiff;
      const loadDiff = (b.load ?? -1) - (a.load ?? -1);
      if (loadDiff !== 0) return loadDiff;
      return a.name.localeCompare(b.name);
    });
  });

  const machineCounts = createMemo<{ online: number; total: number } | null>(() => {
    const list = machines();
    if (list.length > 0) {
      return {
        online: list.filter(m => m.state === 'online').length,
        total: list.length,
      };
    }
    return pulse?.executorCounts() ?? null;
  });

  const machinesLoading = createMemo(() => {
    if (machines().length > 0) return false;
    const cpuLoading = pulse?.executorCpu().state === 'loading';
    return serversState() === 'loading' || cpuLoading;
  });

  /**
   * Aggregated inference capacity by provider/account type (`Claude`, `Codex`,
   * `Gemini`, `OpenCode`, …) with advisable max concurrency (HOME-50).
   */
  const inferenceByType = createMemo<AccountTypeCapacity[]>(() => {
    if (accountsState() === 'ready' && rawAccounts().length > 0) {
      return aggregateInferenceByType(rawAccounts(), accountsNowMs());
    }
    const snap = serverCapacity();
    if (snap && snap.inferenceByType.length > 0) {
      return snap.inferenceByType;
    }
    return [];
  });

  const totalAdvisableConcurrent = createMemo<number>(() =>
    inferenceByType().reduce((sum, g) => sum + g.advisableMaxConcurrent, 0),
  );

  const accountSummary = createMemo<AccountsSummary | null>(() => {
    if (accountsState() === 'ready') return summarizeAccounts(rawAccounts());
    const fromPulse = pulse?.accounts();
    return fromPulse?.state === 'ready' ? fromPulse.value : null;
  });

  const workspaceFootprint = createMemo<WorkspaceFootprint>(() => {
    const fromService = services?.workspaceFootprint?.();
    if (fromService) return fromService;
    const fromServer = serverCapacity()?.workspaceFootprint;
    if (fromServer) return fromServer;
    return DEFAULT_FALLBACK_FOOTPRINT;
  });

  /**
   * Local / on-prem fleet execution target with live node count, CPU/RAM
   * headroom, and concrete `"~N more sessions fit right now"` estimate.
   */
  const localFleetAssessment = createMemo<CloudFitAssessment>(() => {
    const snapLocal = serverCapacity()?.executionTargets.find(t => t.target.kind === 'local_fleet');
    const list = machines();
    const onlineMachines = list.filter(m => m.state === 'online');
    const onlineNodes =
      list.length > 0
        ? onlineMachines.length
        : (snapLocal?.onlineNodes ?? machineCounts()?.online ?? 1);
    const totalNodes =
      list.length > 0 ? list.length : (snapLocal?.totalNodes ?? machineCounts()?.total ?? 1);

    let totalCores = 0;
    let busyCores = 0;
    for (const m of onlineMachines) {
      const cores = m.cores ?? 8;
      const util = m.cpuUtil ?? (m.load !== null ? Math.min(1, m.load) : 0.35);
      totalCores += cores;
      busyCores += cores * util;
    }
    if (totalCores === 0 && onlineNodes > 0) {
      totalCores = snapLocal?.target.vcpus ?? onlineNodes * 16;
      const fallbackUtil =
        pulse?.cpuNow()?.mean ??
        (snapLocal?.cpuUtilPercent !== undefined ? snapLocal.cpuUtilPercent / 100 : 0.35);
      busyCores = totalCores * fallbackUtil;
    }

    const cpuUtilPercent =
      totalCores > 0
        ? Math.round((busyCores / totalCores) * 100)
        : snapLocal?.cpuUtilPercent !== undefined
          ? Math.round(snapLocal.cpuUtilPercent)
          : 0;

    const ramTotalGib = snapLocal?.ramTotalGib ?? Math.max(32, onlineNodes * 32);
    const ramUsedGib =
      snapLocal?.ramUsedGib ??
      Math.round(
        ramTotalGib * Math.min(0.85, Math.max(0.18, (cpuUtilPercent / 100) * 0.9 + 0.12)) * 10,
      ) / 10;
    const ramAvailGib = Math.max(0, ramTotalGib - ramUsedGib);

    const spareCores = Math.max(0, totalCores * 0.85 - busyCores);
    const spareByCpu = Math.floor(spareCores / 1.5);
    const spareByRam = Math.floor(Math.max(0, ramAvailGib - ramTotalGib * 0.12) / 4.0);
    const estimatedMoreSessions =
      onlineNodes === 0
        ? 0
        : snapLocal?.estimatedMoreSessions !== undefined && list.length === 0
          ? snapLocal.estimatedMoreSessions
          : Math.max(0, Math.min(spareByCpu, spareByRam));

    const target: ExecutionTarget = {
      id: 'local-fleet',
      kind: 'local_fleet',
      label: 'Your Fleet',
      vcpus: totalCores || 16,
      ramGib: ramTotalGib,
      diskGib: snapLocal?.target.diskGib ?? 512,
      storageKind: 'Cross-OS CoW',
    };

    const selectable = onlineNodes > 0;
    const verdict = !selectable
      ? 'does_not_fit'
      : estimatedMoreSessions > 0
        ? 'fits'
        : 'fits_tight';

    return {
      target,
      verdict,
      selectable,
      reason: !selectable
        ? 'No fleet nodes online'
        : estimatedMoreSessions > 0
          ? `~${estimatedMoreSessions} more sessions fit right now`
          : 'At capacity — new sessions may queue',
      estimatedMoreSessions,
      onlineNodes,
      totalNodes,
      cpuUtilPercent,
      ramUsedGib,
      ramTotalGib,
    };
  });

  const cloudAssessments = createMemo<CloudFitAssessment[]>(() => {
    const footprint = workspaceFootprint();
    return assessCloudFit(footprint, DEFAULT_CLOUD_TARGETS, 0.1);
  });

  const upstreamCloudTargets = createMemo<CloudFitAssessment[]>(() =>
    cloudAssessments().filter(a => a.target.kind === 'upstream_cloud'),
  );

  const agentHarborCloudTarget = createMemo<CloudFitAssessment>(
    () =>
      cloudAssessments().find(a => a.target.kind === 'agent_harbor_cloud') ??
      assessCloudFit(workspaceFootprint(), [
        DEFAULT_CLOUD_TARGETS[DEFAULT_CLOUD_TARGETS.length - 1]!,
      ])[0]!,
  );

  const executionTargets = createMemo<CloudFitAssessment[]>(() => [
    localFleetAssessment(),
    ...upstreamCloudTargets(),
    agentHarborCloudTarget(),
  ]);

  const selectedTarget = createMemo<CloudFitAssessment | undefined>(() =>
    executionTargets().find(a => a.target.id === selectedTargetId()),
  );

  const selectExecutionTarget = (targetId: string): boolean => {
    const match = executionTargets().find(a => a.target.id === targetId);
    if (!match || !match.selectable) return false;
    setInternalSelectedTargetId(match.target.id);
    options.onSelectTarget?.(match);
    return true;
  };

  /**
   * Bottleneck-aware at-a-glance launch capacity headline number:
   * the minimum of compute headroom (on local fleet) and advisable inference
   * concurrency when both are known, or whichever is reported.
   */
  const launchableNowEstimate = createMemo<number>(() => {
    const compute = localFleetAssessment().estimatedMoreSessions ?? 0;
    const inference = totalAdvisableConcurrent();
    if (inferenceByType().length === 0) return compute;
    return Math.min(compute, inference);
  });

  const remedies = createMemo<RemedySummary[]>(() => {
    const feed = pulse?.remedies();
    return feed?.state === 'ready' ? feed.value : [];
  });

  const refresh = async () => {
    await Promise.all([pulse?.refresh(), readServers(), readAccounts(), readHomeCapacity()]);
  };

  return {
    pulse,
    activityState: () => pulse?.activityState() ?? 'unavailable',
    workingCount,
    waitingCount,
    queuedCount,
    burn: () => pulse?.burn() ?? null,
    burnSeries: () => pulse?.burnSeries() ?? [],
    sessionsSeries: () => pulse?.sessionsSeries() ?? [],
    waitingSeries: () => pulse?.waitingSeries() ?? [],
    span: () => pulse?.span() ?? { from: now() - 3_600_000, to: now() },
    responseStat: () => pulse?.responseStat() ?? null,
    balanceWord: () => pulse?.balanceWord() ?? null,
    headline: () => pulse?.headline() ?? null,
    remedies,

    machines,
    machineCounts,
    machinesLoading,
    serversError,
    cpuSummary: () => pulse?.cpu() ?? null,
    cpuStats: () => pulse?.cpuStats() ?? [],
    cpuNow: () => pulse?.cpuNow() ?? null,
    cpuTarget: CPU_TARGET,
    cpuMaxGapMs: pulse?.cpuMaxGapMs ?? 180_000,

    // Aggregated inference capacity by provider type (HOME-50A)
    inferenceByType,
    totalAdvisableConcurrent,
    accountsNowMs,
    accountSummary,
    accountsState,
    accountsError,

    // Compute & one-click cloud-fit execution target picker (HOME-50B)
    workspaceFootprint,
    localFleetAssessment,
    upstreamCloudTargets,
    agentHarborCloudTarget,
    executionTargets,
    selectedTargetId,
    selectedTarget,
    selectExecutionTarget,
    launchableNowEstimate,

    openFleetDialog: (indicator: Indicator | null = null) => pulse?.open('overview', indicator),
    openAccountLimits: () => navigate('/portal/account-limits'),
    runRemedy: (remedy: RemedySummary) => pulse?.runRemedy(remedy),
    refresh,
  };
}

export type HomeFleetSidebarVM = ReturnType<typeof createHomeFleetSidebarVM>;

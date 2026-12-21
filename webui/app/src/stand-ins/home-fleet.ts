/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in fleet sidebar and task telemetry services for Storybook and unit
 * tests (WTA-AREQ10): deterministic synthetic connected servers, aggregated
 * account-pool limits, workspace cloud-fit footprints, and live SSE task
 * resource metrics over the real `HomeFleetServices` contract.
 */

import type {
  AccountLimits,
  AccountLimitsEvent,
  AccountLimitsList,
  FleetServer,
  TaskResourceMetrics,
  WorkspaceFootprint,
} from '@agent-harbor/rest-client';
import {
  computeWeightShape,
  type SessionEventLike,
} from '@agent-harbor/webui-shared/lib/fleet-summary/home-capacity';

import type { HomeFleetServices } from '../pages/home/services';
import { standInAccounts } from './account-limits';
import { STAND_IN_NOW } from './fleet-pulse';

export interface StandInHomeFleetOptions {
  /** Connected fleet servers (`GET /api/v1/fleet/servers`). */
  servers?: FleetServer[];
  /** Simulate a server read error or unavailability (e.g. 404/503). */
  serversError?: Error;
  /** Subscription accounts (`GET /api/v1/account-limits`). */
  accounts?: AccountLimits[];
  /** Simulate an account-limits read error or unavailability (e.g. 401/404). */
  accountsError?: Error;
  /** Active workspace footprint for cloud-fit assessment. */
  workspaceFootprint?: WorkspaceFootprint;
  /** Fixed clock for deterministic captures; default `STAND_IN_NOW`. */
  now?: () => number;
  /** Poll interval (ms); default 0 (tests/stories). */
  pollMs?: number;
}

export interface StandInHomeFleetController extends HomeFleetServices {
  /** Updates the connected servers returned on the next read. */
  setServers(servers: FleetServer[]): void;
  /** Updates the accounts and emits a live SSE snapshot event. */
  emitAccounts(accounts: AccountLimits[], nowMs?: number): void;
  /** Emits any raw `AccountLimitsEvent` to active subscribers. */
  emitAccountEvent(event: AccountLimitsEvent): void;
  /** Updates the active workspace footprint. */
  setWorkspaceFootprint(footprint: WorkspaceFootprint): void;
}

const DEFAULT_SERVERS: FleetServer[] = [
  { name: 'build-01', url: 'https://build-01.fleet.example', state: 'online' },
  { name: 'build-02', url: 'https://build-02.fleet.example', state: 'online' },
  { name: 'mac-01', url: 'https://mac-01.fleet.example', state: 'online' },
  { name: 'gpu-01', url: 'https://gpu-01.fleet.example', state: 'online' },
  { name: 'build-04', url: 'https://build-04.fleet.example', state: 'offline' },
];

/** Default workspace footprint that fits most cloud sandboxes comfortably. */
export const STANDARD_WORKSPACE_FOOTPRINT: WorkspaceFootprint = {
  workspaceName: 'payments-service',
  diskNeededGib: 14.2,
  peakRamGib: 7.4,
  baseWorkspaceBytes: 3_800_000_000,
  source: 'measured',
};

/** Large monorepo footprint that overflows upstream clouds (30–32 GiB disk / 16 GiB RAM) but fits Agent Harbor Cloud & local fleet. */
export const LARGE_MONOREPO_FOOTPRINT: WorkspaceFootprint = {
  workspaceName: 'agent-harbor-monorepo',
  diskNeededGib: 44.5,
  peakRamGib: 20.4,
  baseWorkspaceBytes: 18_400_000_000,
  source: 'measured',
};

/** Default multi-provider account pool mixing 5h rolling and unlimited/API accounts. */
export function defaultCapacityStandInAccounts(now = STAND_IN_NOW): AccountLimits[] {
  const base = standInAccounts(6, now);
  const openCodeApi: AccountLimits = {
    account_id: 'opencode:api-gateway',
    agent: 'opencode',
    name: 'api-gateway',
    limit_provider: 'opencode',
    plan_tier: 'metered_api',
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows: [],
    credentials: [],
    collectors: [],
    no_limit_source: true,
  };
  return [...base, openCodeApi];
}

export function createStandInHomeFleetServices(
  options: StandInHomeFleetOptions = {},
): StandInHomeFleetController {
  const now = options.now ?? (() => STAND_IN_NOW);
  let servers: FleetServer[] = [...(options.servers ?? DEFAULT_SERVERS)];
  let accounts: AccountLimits[] = [...(options.accounts ?? defaultCapacityStandInAccounts(now()))];
  let footprint: WorkspaceFootprint = options.workspaceFootprint ?? LARGE_MONOREPO_FOOTPRINT;
  const listeners = new Set<(event: AccountLimitsEvent) => void>();

  const listSnapshot = (nowMs = now()): AccountLimitsList => ({
    now_ms: nowMs,
    accounts: [...accounts],
    view: {
      origin: 'hub',
      as_of_ms: nowMs,
      scope: 'fleet',
    },
  });

  return {
    listServers: async () => {
      if (options.serversError) throw options.serversError;
      return [...servers];
    },
    listAccountLimits: async () => {
      if (options.accountsError) throw options.accountsError;
      return listSnapshot();
    },
    workspaceFootprint: () => footprint,
    subscribeAccountLimits: onEvent => {
      if (options.accountsError) return undefined;
      listeners.add(onEvent);
      return {
        close: () => {
          listeners.delete(onEvent);
        },
      };
    },
    pollMs: options.pollMs ?? 0,
    now,
    setServers(next) {
      servers = [...next];
    },
    emitAccounts(next, nowMs = now()) {
      accounts = [...next];
      const event: AccountLimitsEvent = { type: 'snapshot', data: listSnapshot(nowMs) };
      for (const listener of listeners) listener(event);
    },
    emitAccountEvent(event) {
      for (const listener of listeners) listener(event);
    },
    setWorkspaceFootprint(next) {
      footprint = next;
    },
  };
}

export interface StandInTaskTelemetry {
  subscribeSessionEvents: (
    sessionId: string,
    onEvent: (event: SessionEventLike) => void,
  ) => { close(): void };
  getSessionResourceMetrics: (sessionId: string) => Promise<TaskResourceMetrics>;
  emitEvent: (sessionId: string, event: SessionEventLike) => void;
  setMetrics: (sessionId: string, metrics: TaskResourceMetrics) => void;
}

const PRESET_METRICS: Array<{
  cowDeltaBytes: number;
  baseWorkspaceBytes: number;
  totalCpuMs: number;
  peakMemoryBytes: number;
  cpuSamples: number[];
  memSamples: number[];
  liveActivity: string;
}> = [
  {
    cowDeltaBytes: Math.round(14.2 * 1024 * 1024),
    baseWorkspaceBytes: Math.round(18.4 * 1024 * 1024 * 1024),
    totalCpuMs: 18_400,
    peakMemoryBytes: Math.round(1.14 * 1024 * 1024 * 1024),
    cpuSamples: [
      0.28, 0.34, 0.38, 0.42, 0.44, 0.46, 0.48, 0.52, 0.55, 0.58, 0.62, 0.68, 0.75, 0.88, 1.15,
      1.45, 1.72, 2.05, 2.28, 3.15,
    ],
    memSamples: [
      0.38, 0.41, 0.44, 0.46, 0.48, 0.5, 0.52, 0.55, 0.58, 0.61, 0.64, 0.68, 0.72, 0.75, 0.79, 0.83,
      0.88, 0.91, 0.94, 1.14,
    ],
    liveActivity: 'Running incremental build…',
  },
  {
    cowDeltaBytes: Math.round(6.8 * 1024 * 1024),
    baseWorkspaceBytes: Math.round(18.4 * 1024 * 1024 * 1024),
    totalCpuMs: 9_200,
    peakMemoryBytes: Math.round(0.68 * 1024 * 1024 * 1024),
    cpuSamples: [
      0.35, 0.37, 0.39, 0.4, 0.41, 0.42, 0.43, 0.44, 0.45, 0.46, 0.47, 0.48, 0.49, 0.5, 0.51, 0.52,
      0.53, 0.54, 0.56, 0.62,
    ],
    memSamples: [
      0.42, 0.44, 0.45, 0.46, 0.48, 0.49, 0.5, 0.51, 0.52, 0.53, 0.54, 0.55, 0.56, 0.57, 0.58, 0.59,
      0.6, 0.61, 0.62, 0.68,
    ],
    liveActivity: 'Editing crates/ah-rest-server/src/server.rs',
  },
  {
    cowDeltaBytes: Math.round(21.6 * 1024 * 1024),
    baseWorkspaceBytes: Math.round(18.4 * 1024 * 1024 * 1024),
    totalCpuMs: 31_700,
    peakMemoryBytes: Math.round(2.42 * 1024 * 1024 * 1024),
    cpuSamples: [
      0.24, 0.28, 0.31, 0.34, 0.36, 0.38, 0.41, 0.43, 0.46, 0.5, 0.55, 0.62, 0.7, 0.85, 1.05, 1.4,
      1.85, 2.35, 2.75, 3.85,
    ],
    memSamples: [
      0.56, 0.6, 0.64, 0.68, 0.72, 0.76, 0.8, 0.84, 0.88, 0.92, 0.98, 1.04, 1.12, 1.24, 1.38, 1.52,
      1.68, 1.82, 1.94, 2.42,
    ],
    liveActivity: 'Running tests…',
  },
  {
    cowDeltaBytes: Math.round(1.4 * 1024 * 1024),
    baseWorkspaceBytes: Math.round(18.4 * 1024 * 1024 * 1024),
    totalCpuMs: 1_850,
    peakMemoryBytes: Math.round(0.34 * 1024 * 1024 * 1024),
    cpuSamples: [0.18, 0.22, 0.24, 0.28, 0.31],
    memSamples: [0.24, 0.27, 0.29, 0.32, 0.34],
    liveActivity: 'CoW workspace ready · 8ms',
  },
];

/** Stand-in SSE event & task resource metrics service for Storybook and tests. */
export function createStandInTaskTelemetry(now = () => STAND_IN_NOW): StandInTaskTelemetry {
  const listeners = new Map<string, Set<(event: SessionEventLike) => void>>();
  const customMetrics = new Map<string, TaskResourceMetrics>();
  const indexBySession = new Map<string, number>();
  let nextIdx = 0;

  const presetFor = (sessionId: string): TaskResourceMetrics => {
    const custom = customMetrics.get(sessionId);
    if (custom) return custom;
    let idx = indexBySession.get(sessionId);
    if (idx === undefined) {
      idx = nextIdx++;
      indexBySession.set(sessionId, idx);
    }
    const p = PRESET_METRICS[idx % PRESET_METRICS.length]!;
    return {
      sessionId,
      cowDeltaBytes: p.cowDeltaBytes,
      baseWorkspaceBytes: p.baseWorkspaceBytes,
      totalCpuMs: p.totalCpuMs,
      peakMemoryBytes: p.peakMemoryBytes,
      cpuWeightShape: computeWeightShape(p.cpuSamples, 'cores', 4.0),
      memoryWeightShape: computeWeightShape(p.memSamples, 'gib', 4.0),
      liveActivity: p.liveActivity,
      measuredAtMs: now(),
    };
  };

  return {
    subscribeSessionEvents: (sessionId, onEvent) => {
      let set = listeners.get(sessionId);
      if (!set) {
        set = new Set();
        listeners.set(sessionId, set);
      }
      set.add(onEvent);
      return {
        close: () => {
          listeners.get(sessionId)?.delete(onEvent);
        },
      };
    },
    getSessionResourceMetrics: async sessionId => presetFor(sessionId),
    emitEvent: (sessionId, event) => {
      const set = listeners.get(sessionId);
      if (!set) return;
      for (const listener of set) listener(event);
    },
    setMetrics: (sessionId, metrics) => {
      customMetrics.set(sessionId, metrics);
    },
  };
}

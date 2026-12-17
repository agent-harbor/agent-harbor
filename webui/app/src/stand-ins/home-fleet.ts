/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in fleet sidebar services for Storybook and unit tests (WTA-AREQ10):
 * deterministic synthetic connected servers and account-pool limits over the
 * real `HomeFleetServices` contract, with helpers to push live updates in tests.
 */

import type {
  AccountLimits,
  AccountLimitsEvent,
  AccountLimitsList,
  FleetServer,
} from '@agent-harbor/rest-client';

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
}

const DEFAULT_SERVERS: FleetServer[] = [
  { name: 'build-01', url: 'https://build-01.fleet.example', state: 'online' },
  { name: 'build-02', url: 'https://build-02.fleet.example', state: 'online' },
  { name: 'mac-01', url: 'https://mac-01.fleet.example', state: 'online' },
  { name: 'gpu-01', url: 'https://gpu-01.fleet.example', state: 'online' },
  { name: 'build-04', url: 'https://build-04.fleet.example', state: 'offline' },
];

export function createStandInHomeFleetServices(
  options: StandInHomeFleetOptions = {},
): StandInHomeFleetController {
  const now = options.now ?? (() => STAND_IN_NOW);
  let servers: FleetServer[] = [...(options.servers ?? DEFAULT_SERVERS)];
  let accounts: AccountLimits[] = [...(options.accounts ?? standInAccounts(5, now()))];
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
  };
}

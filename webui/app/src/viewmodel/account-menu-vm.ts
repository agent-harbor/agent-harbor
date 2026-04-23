/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AccountMenuVM — Pure presentation logic for the account/settings menu.
 *
 * Handles:
 * - Local mode: single-user hamburger menu with executors and manager status
 * - Platform mode: user avatar dropdown with per-team sections
 * - Executor grouping by OS with counts
 * - Manager agent channel presence
 */

// =============================================================================
// Types
// =============================================================================

export interface Executor {
  id: string;
  name: string;
  os: string;
  status: 'available' | 'busy' | 'offline';
}

export interface ManagerChannel {
  network: string;
  handle: string;
  status: 'online' | 'offline';
  url?: string;
}

export interface ManagerStatus {
  isOnline: boolean;
  channels: ManagerChannel[];
}

export interface Team {
  id: string;
  name: string;
  role: 'admin' | 'operator' | 'viewer';
  executors: Executor[];
  manager: ManagerStatus;
}

export interface UserInfo {
  name: string;
  email: string;
  avatarUrl?: string;
}

export type AppMode = 'local' | 'platform';

export interface AccountMenuData {
  mode: AppMode;
  user?: UserInfo;
  teams: Team[];
}

// =============================================================================
// Helper Functions
// =============================================================================

/** Group executors by OS and return counts. */
export function groupExecutorsByOs(
  executors: Executor[],
): Array<{ os: string; label: string; count: number; executors: Executor[] }> {
  const groups: Record<string, Executor[]> = {};
  for (const exec of executors) {
    const os = exec.os.toLowerCase();
    if (!groups[os]) groups[os] = [];
    groups[os]!.push(exec);
  }

  const osLabels: Record<string, string> = {
    macos: 'macOS',
    linux: 'Linux',
    windows: 'Windows',
  };

  return Object.entries(groups)
    .map(([os, execs]) => ({
      os,
      label: osLabels[os] ?? os,
      count: execs.length,
      executors: execs,
    }))
    .sort((a, b) => b.count - a.count);
}

/** Get the role display label. */
export function getRoleLabel(role: 'admin' | 'operator' | 'viewer'): string {
  const labels: Record<string, string> = {
    admin: 'Admin',
    operator: 'Operator',
    viewer: 'Viewer',
  };
  return labels[role] ?? role;
}

/** Get total executor count across all teams. */
export function getTotalExecutorCount(teams: Team[]): number {
  return teams.reduce((sum, team) => sum + team.executors.length, 0);
}

/** Check if any manager agent is online across teams. */
export function hasOnlineManager(teams: Team[]): boolean {
  return teams.some(team => team.manager.isOnline);
}

// =============================================================================
// ViewModel
// =============================================================================

export class AccountMenuVM {
  private data: AccountMenuData;

  constructor(data: AccountMenuData) {
    this.data = data;
  }

  get mode(): AppMode {
    return this.data.mode;
  }

  get isLocalMode(): boolean {
    return this.data.mode === 'local';
  }

  get user(): UserInfo | undefined {
    return this.data.user;
  }

  get teams(): Team[] {
    return this.data.teams;
  }

  get totalExecutors(): number {
    return getTotalExecutorCount(this.data.teams);
  }

  get hasOnlineManager(): boolean {
    return hasOnlineManager(this.data.teams);
  }

  /** For local mode: single team's data (or empty). */
  get localExecutors(): Executor[] {
    return this.data.teams[0]?.executors ?? [];
  }

  get localManager(): ManagerStatus {
    return this.data.teams[0]?.manager ?? { isOnline: false, channels: [] };
  }

  get localExecutorsByOs() {
    return groupExecutorsByOs(this.localExecutors);
  }
}

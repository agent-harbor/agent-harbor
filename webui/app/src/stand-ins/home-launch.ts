/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's coding-task launch over a fixture (POP-29, WHOME-AREQ4):
 * what the page's stories and tests inject in place of the live routes. The
 * accounts are synthetic (`account-a`, `account-b`); the created task and
 * scheduled task are recorded so a test can read the requests the page sent.
 */

import type {
  AccountPickerItems,
  CreateTaskRequest,
  FleetExecutor,
  FleetServer,
} from '@agent-harbor/rest-client';
import type { ValidateScheduleRequest } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';
import type { CreateScheduledTaskBody } from '@agent-harbor/webui-shared/viewmodel/scheduled-launch';

import type { HomeLaunchServices } from '../pages/home/services';

export interface FixtureLaunchOptions {
  /** The connected servers; `[]` none (the section says the task runs here). */
  servers?: FleetServer[];
  /** The connected servers could not be read: the Fleet section's error state. */
  serversError?: string;
  /** The agent catalog; `[]` none configured. */
  agents?: string[];
  /** `POST /tasks` fails with this message. */
  createTaskError?: string;
  /** `POST /scheduled-tasks` fails with this message. */
  createScheduledTaskError?: string;
  /** `validate-schedule` refuses every expression with this message. */
  validateError?: string;
}

export interface FixtureLaunch extends HomeLaunchServices {
  created: CreateTaskRequest[];
  scheduled: CreateScheduledTaskBody[];
}

const EXECUTORS: Record<string, FleetExecutor[]> = {
  hub: [
    { id: 'exec-linux-1', os: 'linux', capabilities: { os: 'linux', arch: 'x86_64' } },
    { id: 'exec-mac-1', os: 'macos', capabilities: { os: 'macos', arch: 'aarch64' } },
  ],
};

function pickerItems(agent: string): AccountPickerItems {
  const now = Date.now();
  return {
    agent,
    pinned: false,
    strategies: [
      {
        name: 'balanced',
        title: 'Balanced (default)',
        description: 'Scored selection',
        default: true,
      },
      {
        name: 'highest-limit',
        title: 'Highest limit',
        description: 'The account with the most headroom first',
        default: false,
      },
      {
        name: 'round-robin',
        title: 'Round robin',
        description: 'Each launch the next account',
        default: false,
      },
    ],
    accounts: [
      {
        account: 'account-a',
        plan: 'Team',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0.64 },
        resetsAtMs: now + 65 * 60_000,
        disabled: null,
      },
      {
        account: 'account-b',
        plan: 'Pro',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0 },
        resetsAtMs: now + 12 * 60_000,
        disabled: { reason: 'limited', message: '5-hour limit, resets in 12m' },
      },
    ],
  };
}

/** The next five hourly fires from now, as the server's preview lists them. */
function nextFires(count: number): string[] {
  const start = new Date();
  start.setUTCMinutes(0, 0, 0);
  return Array.from({ length: count }, (_, i) =>
    new Date(start.getTime() + (i + 1) * 3_600_000).toISOString(),
  );
}

export function createFixtureLaunch(opts: FixtureLaunchOptions = {}): FixtureLaunch {
  const created: CreateTaskRequest[] = [];
  const scheduled: CreateScheduledTaskBody[] = [];
  const agents = opts.agents ?? ['claude', 'codex'];
  const servers = opts.servers ?? [
    { name: 'hub', url: 'https://hub.example.test', state: 'online' },
    { name: 'lab', url: 'https://lab.example.test', state: 'offline' },
  ];
  let nextSession = 1;
  let nextScheduled = 1;
  return {
    created,
    scheduled,
    catalog: () => ({
      source: {
        agents,
        repositories: [
          {
            id: 'repo-agent-harbor',
            name: 'agent-harbor',
            url: 'https://git.example.test/agent-harbor.git',
            defaultBranch: 'main',
          },
          {
            id: 'repo-docs',
            name: 'docs',
            url: 'https://git.example.test/docs.git',
            defaultBranch: 'trunk',
          },
        ],
        loadAccounts: async agent => pickerItems(agent),
      },
      versions: Object.fromEntries(agents.map(agent => [agent, 'latest'])),
    }),
    fleet: () => ({
      servers: opts.serversError ? [] : servers,
      loadExecutors: async server => EXECUTORS[server] ?? [],
      ...(opts.serversError ? { error: opts.serversError } : {}),
    }),
    createTask: async request => {
      if (opts.createTaskError) throw new Error(opts.createTaskError);
      created.push(request);
      return { session_ids: [`sess-launched-${nextSession++}`] };
    },
    validateSchedule: async (request: ValidateScheduleRequest) => {
      if (opts.validateError) throw new Error(opts.validateError);
      return { parsed: request.schedule, next_fires: nextFires(request.count ?? 5) };
    },
    createScheduledTask: async body => {
      if (opts.createScheduledTaskError) throw new Error(opts.createScheduledTaskError);
      scheduled.push(body);
      return { id: `st-fixture-${nextScheduled++}`, name: body.name };
    },
  };
}

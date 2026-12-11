/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org-Chart & Heartbeat and Workspace Template catalog fixtures
 * (Workspace-Templates M6).
 *
 * Typed with the REST client's contract types, so a contract change fails to
 * compile here. The shapes follow `crates/ah-rest-api-contract/src/org.rs`: a
 * live field is ABSENT (not zero) when its source was not read.
 */

import type {
  WorkspaceOrgChartResponse,
  WorkspaceTemplateCatalogResponse,
} from '@agent-harbor/rest-client';

/**
 * A department-owner workspace whose scheduler and spend ledger WERE read:
 * live heartbeat state, a breaker with a spend reading, and each role's spend
 * this month (`periodSpend`, with its envelope share where it has a finite
 * envelope).
 */
export function departmentOwnerChart(): WorkspaceOrgChartResponse {
  return {
    workspaceId: 'ws_01JABCDEFGHJKMNPQRSTVWXYZ0',
    orgName: 'Acme',
    templateName: 'solo-full-company',
    templateTitle: 'Solo Full-Company Operating System',
    autonomyMode: 'department-owner',
    questionAutomation: 'manager',
    roles: [
      {
        id: 'founder_owner',
        title: 'Founder / Owner',
        department: 'executive',
        grants: [
          'task.create',
          'task.steer',
          'feedback.answer',
          'product.decision',
          'requirements.change',
          'publication.approve',
          'spend.approve',
          'legal.approve',
          'org.change',
        ],
        grantsAll: true,
        spendEnvelope: { unlimited: true },
        periodSpend: { spentUsd: 0 },
      },
      {
        id: 'engineering_lead',
        title: 'Engineering Lead',
        department: 'engineering',
        grants: ['task.create', 'task.steer', 'requirements.change'],
        grantsAll: false,
        spendEnvelope: { unlimited: false, monthlyUsd: 2500 },
        periodSpend: { spentUsd: 412, envelopeUsedPercent: 16.48, envelopeRemainingPercent: 83.52 },
      },
      {
        id: 'marketing_lead',
        title: 'Marketing Lead',
        department: 'marketing',
        grants: ['task.create', 'publication.approve'],
        grantsAll: false,
        periodSpend: { spentUsd: 37.5 },
      },
      { id: 'contractor', grants: [], grantsAll: false, periodSpend: { spentUsd: 0 } },
    ],
    people: [
      {
        id: 'alice',
        name: 'Alice',
        roles: ['founder_owner', 'engineering_lead'],
        channels: ['slack', 'telegram'],
        spendEnvelope: { unlimited: true },
      },
      { id: 'bob', name: 'Bob', roles: ['marketing_lead'], channels: ['slack'] },
    ],
    escalationChains: [
      {
        category: 'publication.approve',
        source: 'category',
        roles: ['marketing_lead', 'founder_owner'],
        people: ['bob', 'alice'],
      },
      {
        category: 'spend.approve',
        source: 'category',
        roles: ['engineering_lead', 'founder_owner'],
        people: ['alice'],
      },
      {
        category: 'legal.approve',
        source: 'default',
        roles: ['founder_owner'],
        people: ['alice'],
      },
    ],
    oracles: [
      {
        name: '@coordinator',
        kind: 'oracle',
        consensusVoter: false,
        declaredBy: ['practice:workspace-coordinator'],
        live: {
          status: 'idle',
          sessionId: 's-1',
          lastEventCursor: 'c1482',
          forkCacheHitRate: 0.75,
        },
      },
      {
        name: '@fleet-manager',
        kind: 'manager',
        consensusVoter: false,
        declaredBy: ['schedule:daily-cross-department-briefing'],
      },
    ],
    heartbeats: [
      {
        id: 'daily-cross-department-briefing',
        kind: 'schedule',
        title: 'Daily cross-department briefing',
        department: 'executive',
        cron: '0 8 * * *',
        target: '@coordinator',
        ownerRole: 'founder_owner',
        enabled: true,
        live: {
          paused: false,
          lastRunAt: '2026-11-05T06:00:00Z',
          lastRunStatus: 'succeeded',
          nextRunAt: '2026-11-06T08:00:00Z',
          latestSessionId: 'sess-42',
          latestTaskId: 'task-42',
        },
      },
      {
        id: 'weekly-marketing-ops-cycle',
        kind: 'schedule',
        title: 'Weekly marketing ops cycle',
        department: 'marketing',
        cron: '0 10 * * 1',
        target: '@fleet-manager',
        ownerRole: 'marketing_lead',
        enabled: true,
        live: {
          paused: false,
          lastRunAt: '2026-11-03T10:00:00Z',
          lastRunStatus: 'misfired',
          nextRunAt: '2026-11-10T10:00:00Z',
        },
      },
      {
        id: 'nightly-ledger-reconciliation',
        kind: 'schedule',
        title: 'Nightly ledger reconciliation',
        cron: '0 2 * * *',
        target: '@fleet-manager',
        enabled: true,
      },
      {
        id: 'issue-and-pr-webhook-triage',
        kind: 'trigger',
        title: 'Issue and PR triage',
        source: 'http-webhook',
        mode: 'per-event',
        target: '@coordinator',
        enabled: true,
      },
    ],
    circuitBreaker: {
      state: 'armed',
      spentKnown: true,
      daily: {
        ceilingUsd: 100,
        spentUsd: 12.5,
        remainingUsd: 87.5,
        usedPercent: 12.5,
        exhausted: false,
      },
      monthly: {
        ceilingUsd: 2500,
        spentUsd: 412,
        remainingUsd: 2088,
        usedPercent: 16.48,
        exhausted: false,
      },
      trippedWindows: [],
      invalidObservation: false,
      minConsensusVendors: 2,
      escalationTargetRole: 'founder_owner',
      escalationPeople: ['alice'],
    },
    liveSources: { scheduledTasks: true, oracleSessions: true, spendLedger: true },
  };
}

/**
 * A freshly initialized zero-human workspace: configuration only. No live
 * source was read, so every `live` field and every spend figure is absent and
 * the breaker is `unobserved`.
 */
export function zeroHumanOfflineChart(): WorkspaceOrgChartResponse {
  return {
    workspaceId: 'ws_01JABCDEFGHJKMNPQRSTVWXYZ1',
    orgName: 'Autonomo',
    templateName: 'zero-human-company',
    templateTitle: 'Zero-Human Company',
    autonomyMode: 'zero-human',
    questionAutomation: 'oracle-consensus',
    roles: [
      {
        id: 'autonomous_governor',
        title: 'Autonomous Governor',
        department: 'governance',
        grants: ['task.create', 'task.steer', 'spend.approve'],
        grantsAll: false,
        spendEnvelope: { unlimited: false, monthlyUsd: 2500 },
      },
      {
        id: 'human_trustee',
        grants: [],
        grantsAll: true,
        spendEnvelope: { unlimited: true },
      },
    ],
    people: [
      { id: 'bot', roles: ['autonomous_governor'], channels: [] },
      { id: 'ada', name: 'Ada', roles: ['human_trustee'], channels: ['slack'] },
    ],
    escalationChains: [
      {
        category: 'spend.approve',
        source: 'category',
        roles: ['autonomous_governor', 'human_trustee'],
        people: ['bot', 'ada'],
      },
    ],
    oracles: [
      {
        name: '@spec-index',
        kind: 'oracle',
        consensusVoter: true,
        declaredBy: ['practice:spec-index-agent', 'question-automation:oracle-consensus'],
      },
    ],
    heartbeats: [
      {
        id: 'hourly-spend-and-policy-watchdog',
        kind: 'schedule',
        title: 'Spend and policy watchdog',
        department: 'governance',
        cron: '0 * * * *',
        target: '@coordinator',
        ownerRole: 'autonomous_governor',
        enabled: true,
      },
    ],
    circuitBreaker: {
      state: 'unobserved',
      spentKnown: false,
      daily: { ceilingUsd: 100 },
      monthly: { ceilingUsd: 2500 },
      trippedWindows: [],
      invalidObservation: false,
      minConsensusVendors: 3,
      escalationTargetRole: 'human_trustee',
      escalationPeople: ['ada'],
    },
    liveSources: { scheduledTasks: false, oracleSessions: false, spendLedger: false },
  };
}

/** Two templates, one per operating model, shaped like the built-in ones. */
export function templateCatalog(): WorkspaceTemplateCatalogResponse {
  return {
    extensions: [
      {
        name: 'solo-full-company',
        title: 'Solo Full-Company Operating System',
        version: '1.0.0',
        description: 'One human owning Engineering, Marketing, Finance, and Legal.',
        categories: ['workspace-template'],
        source: 'built-in',
        autonomyMode: 'department-owner',
        enabledPractices: ['spec-driven-development', 'workspace-coordinator'],
        recommendedConnectors: ['stripe-finance', 'mercury-brex-treasury'],
        options: [
          {
            key: 'daily_briefing_cron',
            type: 'string',
            label: 'Cron schedule for the executive briefing',
            default: '0 8 * * *',
            required: false,
          },
          {
            key: 'monthly_spend_cap_usd',
            type: 'int',
            label: 'Monthly spend envelope (USD)',
            default: '2500',
            required: false,
          },
          {
            key: 'promote_mode',
            type: 'enum',
            label: 'Promotion mode',
            default: 'manual',
            enumValues: ['manual', 'automatic'],
            required: false,
          },
        ],
        directories: [
          { path: 'specs', hasReadme: true },
          { path: 'departments/marketing', hasReadme: true },
        ],
        roles: [
          {
            id: 'founder_owner',
            title: 'Founder / Owner',
            department: 'executive',
            grants: ['*'],
            monthlySpendUsd: 'unlimited',
          },
          {
            id: 'finance_lead',
            title: 'Finance Lead',
            department: 'finance',
            grants: ['spend.approve'],
            monthlySpendUsd: '${options.monthly_spend_cap_usd}',
          },
        ],
        escalation: [{ category: 'spend.approve', roles: ['finance_lead', 'founder_owner'] }],
        schedules: [
          {
            id: 'daily-cross-department-briefing',
            title: 'Daily cross-department briefing',
            department: 'executive',
            cron: '${options.daily_briefing_cron}',
            target: '@coordinator',
            ownerRole: 'founder_owner',
          },
        ],
        triggers: [],
      },
      {
        name: 'zero-human-company',
        title: 'Zero-Human Company',
        version: '1.0.0',
        description: 'An unattended company: oracle consensus answers, a human is paged on a trip.',
        categories: ['workspace-template'],
        source: 'built-in',
        autonomyMode: 'zero-human',
        enabledPractices: ['spec-index-agent'],
        recommendedConnectors: ['stripe-finance'],
        options: [
          {
            key: 'min_review_vendors',
            type: 'int',
            label: 'Independent review vendors',
            default: '3',
            required: true,
          },
        ],
        directories: [{ path: 'governance', hasReadme: false }],
        roles: [
          {
            id: 'autonomous_governor',
            title: 'Autonomous Governor',
            department: 'governance',
            grants: ['task.create', 'spend.approve'],
            monthlySpendUsd: '2500',
          },
        ],
        escalation: [],
        schedules: [
          {
            id: 'hourly-spend-and-policy-watchdog',
            title: 'Spend and policy watchdog',
            cron: '0 * * * *',
            target: '@coordinator',
          },
        ],
        triggers: [
          {
            id: 'issue-and-pr-webhook-triage',
            source: 'http-webhook',
            mode: 'per-event',
            target: '@coordinator',
          },
        ],
      },
    ],
    problems: [],
  };
}

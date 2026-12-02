/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the portal's platform pages (WTA-AREQ10;
 * `pages/portal/platform-services.ts`): one organization on the team plan
 * with two invoices, this period's seat and executor charges and two cards,
 * kept in memory so a story's edits (a default card, a card removed) show.
 * Stripe is unconfigured, so the pages offer the Customer Portal.
 */

import type { BillingApi } from '@agent-harbor/platform-contract/billing';
import type { ExecutorApi } from '@agent-harbor/platform-contract/executors';
import type { SubscriptionApi } from '@agent-harbor/platform-contract/subscription';
import type { MarketplaceApi as CommercialMarketplaceApi } from '@agent-harbor/platform-contract/marketplace';
import type { UsageApi } from '@agent-harbor/platform-contract/usage';
import type { OrgConfigApi, OrgSettingsApi } from '@agent-harbor/platform-contract/settings';
import type { TeamManagementApi, TeamApi } from '@agent-harbor/platform-contract/team';
import type {
  Invoice,
  MachineClass,
  ManagedExecutor,
  PaymentMethod,
} from '@agent-harbor/rest-client';

import type { PortalPlatformServices } from '../pages/portal/platform-services';

export const STAND_IN_ORG_ID = 'org-1';

export const STAND_IN_INVOICES: Invoice[] = ['2026-09', '2026-10'].map((month, i) => ({
  id: `inv-${i + 1}`,
  number: `INV-000${i + 1}`,
  amountDue: 9500 + i * 1200,
  amountPaid: 9500 + i * 1200,
  currency: 'usd',
  status: 'paid',
  periodStart: `${month}-01T00:00:00Z`,
  periodEnd: `${month}-28T00:00:00Z`,
  pdfUrl: null,
  createdAt: `${month}-28T00:00:00Z`,
}));

/** The organization's saved cards, shared by the billing and subscription pages. */
function createCardStore() {
  let cards: PaymentMethod[] = [
    {
      id: 'pm-1',
      cardBrand: 'visa',
      cardLast4: '4242',
      cardExpMonth: 8,
      cardExpYear: 2028,
      isDefault: true,
    },
    {
      id: 'pm-2',
      cardBrand: 'mastercard',
      cardLast4: '4444',
      cardExpMonth: 2,
      cardExpYear: 2027,
      isDefault: false,
    },
  ];
  return {
    listPaymentMethods: async () => cards,
    addPaymentMethod: async () => ({ clientSecret: 'seti_stand_in_secret' }),
    setDefaultPaymentMethod: async (_orgId: string, id: string) => {
      cards = cards.map(card => ({ ...card, isDefault: card.id === id }));
    },
    removePaymentMethod: async (_orgId: string, id: string) => {
      cards = cards.filter(card => card.id !== id);
    },
    createPortalSession: async () => ({ url: '#stripe-customer-portal' }),
  };
}

type CardStore = ReturnType<typeof createCardStore>;

function createStandInBillingApi(cards: CardStore): BillingApi {
  return {
    ...cards,
    listInvoices: async () => STAND_IN_INVOICES,
    getInvoicePdfUrl: (_orgId, invoiceId) => `#invoice-${invoiceId}`,
    getBillingPeriodSummary: async () => ({
      seatCharges: { count: 5, ratePerSeat: 1500, total: 7500 },
      executorCharges: [
        { machineClass: 'small (2 vCPU)', hours: 120, ratePerHour: 10, total: 1200 },
        { machineClass: 'large (8 vCPU)', hours: 20, ratePerHour: 40, total: 800 },
      ],
      totalEstimate: 9500,
      periodStart: '2026-11-01T00:00:00Z',
      periodEnd: '2026-11-30T23:59:59Z',
    }),
  };
}

function createStandInSubscriptionApi(cards: CardStore): SubscriptionApi {
  let subscription: Awaited<ReturnType<SubscriptionApi['getSubscription']>> = {
    id: 'sub-1',
    plan: 'team',
    status: 'active',
    seatsUsed: 5,
    seatsLimit: 10,
    currentPeriodEnd: '2026-12-01T00:00:00Z',
    cancelAtPeriodEnd: false,
  };
  return {
    ...cards,
    getSubscription: async () => subscription,
    createCheckoutSession: async () => ({ url: '#stripe-checkout', sessionId: 'cs_stand_in' }),
    changePlan: async (_orgId, plan) => {
      subscription = { ...subscription, plan: plan as typeof subscription.plan };
      return subscription;
    },
    cancelSubscription: async () => {
      subscription = { ...subscription, cancelAtPeriodEnd: true };
    },
  };
}

const MACHINE_CLASSES: MachineClass[] = [
  ['small', 'small (2 vCPU)', 2, 4, 40, 2_800],
  ['large', 'large (8 vCPU)', 8, 32, 160, 11_100],
].map(([id, name, vcpus, ramGb, storageGb, rate]) => ({
  id: id as string,
  name: name as string,
  vcpus: vcpus as number,
  ramGb: ramGb as number,
  storageGb: storageGb as number,
  storageType: 'ssd',
  perSecondRateMicros: rate as number,
  availableCpuArch: ['x86_64', 'arm64'],
  availableOs: ['linux', 'macos'],
  availableRegions: ['eu-west', 'us-east'],
}));

function createStandInExecutorApi(): ExecutorApi {
  let executors: ManagedExecutor[] = [
    {
      id: 'mx-1',
      orgId: STAND_IN_ORG_ID,
      machineClass: 'small',
      os: 'linux',
      cpuArch: 'x86_64',
      region: 'eu-west',
      name: 'ci-runner',
      status: 'running',
      perSecondRateMicros: 2_800,
      createdAt: '2026-11-20T09:00:00Z',
      provisionedAt: '2026-11-20T09:02:00Z',
      terminatedAt: null,
    },
    {
      id: 'mx-2',
      orgId: STAND_IN_ORG_ID,
      machineClass: 'large',
      os: 'macos',
      cpuArch: 'arm64',
      region: 'us-east',
      name: 'ios-builds',
      status: 'stopped',
      perSecondRateMicros: 11_100,
      createdAt: '2026-11-18T14:00:00Z',
      provisionedAt: '2026-11-18T14:05:00Z',
      terminatedAt: null,
    },
  ];
  const setStatus = (id: string, status: ManagedExecutor['status']) => {
    executors = executors.map(e =>
      e.id === id
        ? {
            ...e,
            status,
            ...(status === 'terminated' ? { terminatedAt: '2026-11-24T12:00:00Z' } : {}),
          }
        : e,
    );
  };
  return {
    listMachineClasses: async () => MACHINE_CLASSES,
    listExecutors: async () => executors,
    provisionExecutor: async (orgId, data) => {
      const executor: ManagedExecutor = {
        id: `mx-${executors.length + 1}`,
        orgId,
        machineClass: data.machineClass,
        os: data.os,
        cpuArch: data.cpuArch ?? 'x86_64',
        region: data.region,
        name: data.name ?? null,
        status: 'provisioning',
        perSecondRateMicros:
          MACHINE_CLASSES.find(c => c.id === data.machineClass)?.perSecondRateMicros ?? 0,
        createdAt: '2026-11-24T12:00:00Z',
        provisionedAt: null,
        terminatedAt: null,
      };
      executors = [...executors, executor];
      return executor;
    },
    stopExecutor: async (_orgId, id) => setStatus(id, 'stopped'),
    startExecutor: async (_orgId, id) => setStatus(id, 'running'),
    terminateExecutor: async (_orgId, id) => setStatus(id, 'terminated'),
  };
}

function createStandInOrgSettingsApi(): OrgSettingsApi {
  let settings: Awaited<ReturnType<OrgSettingsApi['getOrgSettings']>> = {
    id: STAND_IN_ORG_ID,
    name: 'Acme Corp',
    slug: 'acme-corp',
    plan: 'team',
    createdAt: '2025-01-15T10:00:00Z',
    defaults: { agent: 'claude', model: 'opus' },
  };
  return {
    getOrgSettings: async () => settings,
    updateOrgSettings: async (_orgId, data) => {
      settings = { ...settings, ...data };
      return settings;
    },
    deleteOrg: async orgId => ({
      id: 'del-1',
      orgId,
      orgSlug: settings.slug,
      state: 'scheduled',
      pastCutover: false,
      cutoverAt: '2026-12-24T00:00:00Z',
      retainedCategories: ['invoices'],
      failures: [],
      completed: false,
      completedAt: null,
    }),
    getOrgDeletionStatus: async (orgId, jobId) => ({
      id: jobId,
      orgId,
      orgSlug: settings.slug,
      state: 'scheduled',
      pastCutover: false,
      cutoverAt: '2026-12-24T00:00:00Z',
      retainedCategories: ['invoices'],
      failures: [],
      completed: false,
      completedAt: null,
    }),
  };
}

function createStandInTeamApi(): TeamApi {
  type Member = Awaited<ReturnType<TeamApi['listMembers']>>[number];
  type Invitation = Awaited<ReturnType<TeamApi['listInvitations']>>[number];
  let members: Member[] = [
    {
      userId: 'u-1',
      email: 'ada@acme.test',
      name: 'Ada Lovelace',
      role: 'owner',
      joinedAt: '2025-01-15T10:00:00Z',
    },
    {
      userId: 'u-2',
      email: 'grace@acme.test',
      name: 'Grace Hopper',
      role: 'admin',
      joinedAt: '2025-02-01T10:00:00Z',
    },
    {
      userId: 'u-3',
      email: 'billing@acme.test',
      name: null,
      role: 'billing_admin',
      joinedAt: '2025-03-10T10:00:00Z',
    },
    {
      userId: 'u-4',
      email: 'alan@acme.test',
      name: 'Alan Turing',
      role: 'operator',
      joinedAt: '2025-04-05T10:00:00Z',
    },
  ];
  let invitations: Invitation[] = [
    {
      id: 'inv-1',
      email: 'edsger@acme.test',
      role: 'viewer',
      expiresAt: '2026-12-01T00:00:00Z',
      createdAt: '2026-11-20T10:00:00Z',
    },
  ];
  return {
    listMembers: async () => members,
    changeMemberRole: async (_orgId, userId, data) => {
      members = members.map(m => (m.userId === userId ? { ...m, role: data.role } : m));
      return members.find(m => m.userId === userId)!;
    },
    removeMember: async (_orgId, userId) => {
      members = members.filter(m => m.userId !== userId);
    },
    listInvitations: async () => invitations,
    sendInvitation: async (_orgId, data) => {
      const invitation: Invitation = {
        id: `inv-${invitations.length + 2}`,
        email: data.email,
        role: data.role,
        expiresAt: '2026-12-08T00:00:00Z',
        createdAt: '2026-11-24T12:00:00Z',
      };
      invitations = [...invitations, invitation];
      return invitation;
    },
    revokeInvitation: async (_orgId, id) => {
      invitations = invitations.filter(i => i.id !== id);
    },
  };
}

function createStandInTeamManagementApi(): TeamManagementApi {
  type Team = Awaited<ReturnType<TeamManagementApi['listTeams']>>[number];
  type Member = Awaited<ReturnType<TeamManagementApi['listTeamMembers']>>[number];
  let teams: Team[] = [
    { id: 't-1', name: 'Platform', slug: 'platform', status: 'active', memberCount: 2 },
    { id: 't-2', name: 'Mobile', slug: 'mobile', status: 'active', memberCount: 1 },
  ];
  const members = new Map<string, Member[]>([
    [
      't-1',
      [
        { userId: 'u-1', email: 'ada@acme.test', name: 'Ada Lovelace', role: 'lead' },
        { userId: 'u-4', email: 'alan@acme.test', name: 'Alan Turing', role: 'member' },
      ],
    ],
    ['t-2', [{ userId: 'u-2', email: 'grace@acme.test', name: 'Grace Hopper', role: 'lead' }]],
  ]);
  const roster = (teamId: string) => members.get(teamId) ?? [];
  const count = (teamId: string) => {
    teams = teams.map(t => (t.id === teamId ? { ...t, memberCount: roster(teamId).length } : t));
  };
  return {
    listTeams: async () => teams,
    createTeam: async (_orgId, data) => {
      const team: Team = {
        id: `t-${teams.length + 1}`,
        name: data.name,
        slug: data.slug ?? data.name.toLowerCase().replace(/[^a-z0-9]+/g, '-'),
        status: 'active',
        memberCount: 0,
      };
      teams = [...teams, team];
      return team;
    },
    renameTeam: async (_orgId, teamId, data) => {
      teams = teams.map(t => (t.id === teamId ? { ...t, name: data.name } : t));
      return teams.find(t => t.id === teamId)!;
    },
    deleteTeam: async (_orgId, teamId) => {
      teams = teams.filter(t => t.id !== teamId);
    },
    listTeamMembers: async (_orgId, teamId) => roster(teamId),
    addTeamMember: async (_orgId, teamId, data) => {
      const member: Member = {
        userId: data.userId,
        email: `${data.userId}@acme.test`,
        name: null,
        role: data.role ?? 'member',
      };
      members.set(teamId, [...roster(teamId), member]);
      count(teamId);
      return member;
    },
    changeTeamMemberRole: async (_orgId, teamId, userId, data) => {
      members.set(
        teamId,
        roster(teamId).map(m => (m.userId === userId ? { ...m, role: data.role } : m)),
      );
      return roster(teamId).find(m => m.userId === userId)!;
    },
    removeTeamMember: async (_orgId, teamId, userId) => {
      members.set(
        teamId,
        roster(teamId).filter(m => m.userId !== userId),
      );
      count(teamId);
    },
    moveWorkspace: async () => undefined,
  };
}

function createStandInOrgConfigApi(): OrgConfigApi {
  let fragment: Awaited<ReturnType<OrgConfigApi['getOrgConfigFragment']>> = {
    org: {
      roles: { lead: ['approve-merges'], engineer: ['run-agents'] },
      people: { 'ada@acme.test': ['lead'], 'alan@acme.test': ['engineer'] },
      grants: { 'run-agents': ['repo:acme/*'] },
    },
    version: 3,
    enforced: ['grants'],
    updatedBy: 'ada@acme.test',
    updatedAt: '2026-11-20T10:00:00Z',
  };
  return {
    getOrgConfigFragment: async () => fragment,
    putOrgConfigFragment: async (_orgId, body) => {
      if (body.expectedVersion !== undefined && body.expectedVersion !== fragment.version) {
        throw Object.assign(new Error('The configuration changed meanwhile'), { status: 409 });
      }
      fragment = { ...fragment, org: body.org, version: fragment.version + 1 };
      return fragment;
    },
  };
}

function createStandInUsageApi(): UsageApi {
  const days = (count: number, value: (i: number) => number) =>
    Array.from({ length: count }, (_, i) => ({
      date: `2026-11-${String(i + 1).padStart(2, '0')}`,
      value: value(i),
    }));
  return {
    getSeatUsage: async () => ({
      dataPoints: days(24, i => (i < 10 ? 4 : 5)),
      currentSeats: 5,
      seatLimit: 10,
    }),
    getExecutorUsage: async () => ({
      dataPoints: days(24, i => 3 + (i % 5)),
      byMachineClass: {
        'small (2 vCPU)': { hours: 120, cost: 1200 },
        'large (8 vCPU)': { hours: 20, cost: 800 },
      },
      byProject: [
        { id: 'p-1', label: 'agent-harbor', hours: 96, cost: 1300 },
        { id: 'p-2', label: 'mobile-app', hours: 44, cost: 700 },
      ],
      byMember: [
        { id: 'u-1', label: 'Ada Lovelace', hours: 80, cost: 1100 },
        { id: 'u-4', label: 'Alan Turing', hours: 60, cost: 900 },
      ],
    }),
    getUsageExportUrl: () => '#usage-export',
    exportUsage: async () => new Blob(['date,seats\n2026-11-24,5\n'], { type: 'text/csv' }),
  };
}

function createStandInCommercialMarketplaceApi(): CommercialMarketplaceApi {
  const skus = [
    {
      id: 'sku-security-review',
      name: 'Security review',
      description: 'An agent that reviews every change for security issues.',
      unit: 'month',
      priceCents: 4900,
      selfServe: true,
    },
    {
      id: 'sku-sso',
      name: 'Single sign-on',
      description: 'SAML and OIDC sign-in for the organization.',
      unit: 'month',
      priceCents: 9900,
      selfServe: false,
    },
  ];
  return {
    listExtensionCatalog: async () => skus,
    getEntitlement: async (_orgId, sku) =>
      sku === 'sku-security-review'
        ? { sku, entitled: true, state: 'active' }
        : { sku, entitled: false, state: 'none', reason: 'Contact sales' },
    createExtensionCheckout: async () => ({ url: '#stripe-checkout', sessionId: 'cs_extra' }),
    browseMarketplace: async () => ({
      registry: 'https://extras.agent-harbor.test',
      extensions: [
        {
          name: 'release-checks',
          latestVersion: '1.4.0',
          publisherId: 'agent-harbor',
          description: 'Practice checks before a release.',
          privileged: false,
        },
      ],
    }),
  };
}

export function createStandInPortalPlatformServices(): PortalPlatformServices {
  const cards = createCardStore();
  return {
    billing: createStandInBillingApi(cards),
    subscription: createStandInSubscriptionApi(cards),
    executors: createStandInExecutorApi(),
    marketplace: createStandInCommercialMarketplaceApi(),
    usage: createStandInUsageApi(),
    orgConfig: createStandInOrgConfigApi(),
    teamManagement: createStandInTeamManagementApi(),
    team: createStandInTeamApi(),
    orgSettings: createStandInOrgSettingsApi(),
    stripeLoader: () => undefined,
  };
}

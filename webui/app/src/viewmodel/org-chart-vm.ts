/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org-Chart & Heartbeat view-model (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Org-Chart and Heartbeat View").
 *
 * Pure presentation logic — no SolidJS imports. It binds the view to
 * `GET /api/v1/workspaces/{id}/org-chart` (`WorkspaceOrgChartResponse`) and to
 * the scheduler's `POST /api/v1/scheduled-tasks/{id}/trigger` for "Run Now".
 *
 * # Honesty rules
 *
 * The projection leaves a live field ABSENT when its source was not read
 * (`liveSources` says which), and the derivations below keep that distinction
 * all the way to the screen:
 *
 * - no `heartbeat.live` is "not observed", never "Healthy";
 * - a circuit-breaker without a spend reading is `unobserved` and is never
 *   drawn as safe or as zero spend;
 * - an `oracle.live` that is absent is "no live session reported";
 * - a role without `periodSpend` (the ledger was not read) has no utilisation,
 *   never a 0%; a person has none at all (the ledger records spend by role),
 *   and held approval proposals are not part of the projection, so the
 *   inspection drawer says "not available" for them.
 *
 * # Money
 *
 * The ledger's spend is API-equivalent US dollars. WebUI-PRD WUI-AREQ1 shows
 * money as subscription-equivalent dollars (API-rate figures only as labelled
 * detail), and the currency rule of Spend-Circuit-Breakers (G1-6) is pending,
 * so the chart shows spend as percentages of the configured ceilings and
 * envelopes, never as a spent or remaining dollar amount
 * (`specs/Workspace-Templates.md` "WebUI Implementation Details").
 */

import type {
  BreakerWindowStatus,
  CatalogWorkspace,
  CircuitBreakerStatus,
  DepartmentScheduleHeartbeat,
  EscalationChainProjection,
  HeartbeatRunStatus,
  OracleHeartbeatNode,
  OrgPersonNode,
  OrgRoleNode,
  SpendEnvelopeNode,
  WorkspaceOrgChartResponse,
} from '@agent-harbor/rest-client';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { ScheduledTaskDto } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';

// =============================================================================
// Collaborators
// =============================================================================

/** The part of the REST client the view-model reads the projection through. */
export interface OrgChartApi {
  listWorkspaces(): Promise<CatalogWorkspace[]>;
  getWorkspaceOrgChart(id: string): Promise<WorkspaceOrgChartResponse>;
}

/** The part of the scheduled-tasks client the "Run Now" action uses. */
export interface OrgChartScheduler {
  listScheduledTasks(): Promise<{ items: ScheduledTaskDto[] }>;
  triggerScheduledTask(id: string): Promise<Record<string, unknown>>;
}

// =============================================================================
// Derived models (pure)
// =============================================================================

/** The nine request categories in spec-table order (`RequestCategory::ALL`). */
export const REQUEST_CATEGORIES = [
  'task.create',
  'task.steer',
  'feedback.answer',
  'product.decision',
  'requirements.change',
  'publication.approve',
  'spend.approve',
  'legal.approve',
  'org.change',
] as const;

/** Heading for roles that carry no department tag. */
const UNASSIGNED_DEPARTMENT: Msg = t({ ctx: 'department' })`Unassigned`;

/** A department column of the topology graph. */
export interface DepartmentGroup {
  department: string;
  roles: OrgRoleNode[];
}

/** Roles grouped by department, in first-appearance order; untagged roles last. */
export function groupRolesByDepartment(roles: readonly OrgRoleNode[]): DepartmentGroup[] {
  const groups = new Map<string, OrgRoleNode[]>();
  const unassigned: OrgRoleNode[] = [];
  for (const role of roles) {
    if (!role.department) {
      unassigned.push(role);
      continue;
    }
    const list = groups.get(role.department) ?? [];
    list.push(role);
    groups.set(role.department, list);
  }
  const result: DepartmentGroup[] = [...groups].map(([department, list]) => ({
    department,
    roles: list,
  }));
  if (unassigned.length > 0) {
    result.push({ department: format(UNASSIGNED_DEPARTMENT), roles: unassigned });
  }
  return result;
}

/** The people who hold `roleId`. */
export function peopleHoldingRole(
  people: readonly OrgPersonNode[],
  roleId: string,
): OrgPersonNode[] {
  return people.filter(person => person.roles.includes(roleId));
}

/** The label of an authority badge: how many categories a role may decide. */
export function roleAuthorityLabel(role: OrgRoleNode): string {
  if (role.grantsAll) {
    return format(t`All categories`);
  }
  const count = role.grants.length;
  if (count === 0) {
    return format(t`No grants`);
  }
  return format(
    tn(
      '{$count} category',
      '{$count} categories',
      { count },
      {
        comment: 'Authority badge: how many request categories a role may decide.',
      },
    ),
  );
}

/** Format a USD amount without fractional cents noise (`$2,500`, `$412.50`). */
export function formatUsd(amount: number): string {
  const whole = Number.isInteger(amount);
  return `$${amount.toLocaleString('en-US', {
    minimumFractionDigits: whole ? 0 : 2,
    maximumFractionDigits: 2,
  })}`;
}

/** The label of a spend-envelope badge (`$2,500/mo`, `Unlimited`, `No spend authority`). */
export function envelopeLabel(envelope: SpendEnvelopeNode | undefined): string {
  if (!envelope) {
    return format(t`No spend authority`);
  }
  if (envelope.unlimited) {
    return format(t({ ctx: 'spend envelope' })`Unlimited`);
  }
  if (envelope.monthlyUsd === undefined) {
    return format(t`Envelope not stated`);
  }
  const amount = formatUsd(envelope.monthlyUsd);
  return format(
    t({
      comment: 'A monthly spend envelope; amount is a dollar figure such as $2,500.',
    })`${amount}/mo`,
  );
}

/** The role and person ids of the escalation chain for `category`, with positions. */
export interface HighlightedChain {
  category: string;
  /** `default` when the category has no chain of its own. */
  source: EscalationChainProjection['source'];
  roles: string[];
  people: string[];
}

/** The chain to highlight for `category`, or `undefined` when there is none. */
export function highlightedChain(
  chart: WorkspaceOrgChartResponse,
  category: string | undefined,
): HighlightedChain | undefined {
  if (!category) {
    return undefined;
  }
  const chain = chart.escalationChains.find(c => c.category === category);
  if (!chain) {
    return undefined;
  }
  return {
    category: chain.category,
    source: chain.source,
    roles: chain.roles,
    people: chain.people,
  };
}

/** The 1-based position of `id` in `ids`, or `undefined` when absent. */
export function chainPosition(ids: readonly string[], id: string): number | undefined {
  const index = ids.indexOf(id);
  return index < 0 ? undefined : index + 1;
}

/** How the gauge draws one spend window. */
export type GaugeTone = 'ok' | 'warn' | 'tripped' | 'unobserved' | 'no-ceiling';

/** One spend window, ready to draw. */
export interface WindowGauge {
  window: 'daily' | 'monthly';
  tone: GaugeTone;
  /** Percent of the ceiling used, clamped to 0..100; `undefined` unless observed. */
  percent: number | undefined;
  /** What to say, in words — never a number that was not observed. */
  text: string;
}

/** Utilisation at or above this percent is drawn as a warning. */
const GAUGE_WARN_PERCENT = 80;

function windowGauge(
  window: 'daily' | 'monthly',
  status: BreakerWindowStatus,
  spentKnown: boolean,
): WindowGauge {
  if (status.ceilingUsd === undefined) {
    return {
      window,
      tone: 'no-ceiling',
      percent: undefined,
      text: format(t`No ceiling configured`),
    };
  }
  const ceiling = formatUsd(status.ceilingUsd);
  if (!spentKnown || status.spentUsd === undefined || status.usedPercent === undefined) {
    return {
      window,
      tone: 'unobserved',
      percent: undefined,
      text: format(
        t({
          comment: 'ceiling is a dollar figure such as $2,500.',
        })`Spend unobserved — ceiling ${ceiling}`,
      ),
    };
  }
  const percent = Math.max(0, Math.min(100, status.usedPercent));
  const tone: GaugeTone = status.exhausted
    ? 'tripped'
    : status.usedPercent >= GAUGE_WARN_PERCENT
      ? 'warn'
      : 'ok';
  // A share of the ceiling, not a dollar amount (see "Money" above).
  const used = status.usedPercent.toFixed(1);
  return {
    window,
    tone,
    percent,
    text: format(
      t({
        comment: 'used is a percentage with one decimal (16.5); ceiling is a dollar figure.',
      })`${used}% of the ${ceiling} ceiling used`,
    ),
  };
}

/** How the inspection drawer draws a role's spend utilisation. */
export type RoleUtilisation =
  | {
      kind: 'measured';
      /** Share of the envelope used, clamped to 0..100 for the meter. */
      percent: number;
      text: string;
    }
  | { kind: 'no-share' | 'not-read'; text: string };

/** Why a role has no utilisation: the spend ledger was not read. */
export const UTILISATION_NOT_READ_MSG: Msg = t`Not available: the spend ledger was not read for this projection, so utilisation of this envelope is unknown.`;

/** Why a person has no utilisation: the ledger records spend by role. */
export const UTILISATION_NOT_PER_PERSON_MSG: Msg = t`Not available: the spend ledger records spend by role, not by person; see each of the person's roles.`;

/**
 * The English text of {@link UTILISATION_NOT_READ_MSG}.
 *
 * @deprecated A string constant cannot follow the locale: render
 * `format(UTILISATION_NOT_READ_MSG)` instead. Kept until its readers switch.
 */
export const UTILISATION_NOT_READ =
  'Not available: the spend ledger was not read for this projection, so utilisation of this envelope is unknown.';

/**
 * The English text of {@link UTILISATION_NOT_PER_PERSON_MSG}.
 *
 * @deprecated A string constant cannot follow the locale: render
 * `format(UTILISATION_NOT_PER_PERSON_MSG)` instead. Kept until its readers
 * (`OrgInspectionDrawer`) switch.
 */
export const UTILISATION_NOT_PER_PERSON =
  "Not available: the spend ledger records spend by role, not by person; see each of the person's roles.";

/**
 * A role's spend utilisation this month. Only a reading the projection
 * carries becomes a number: no `periodSpend` is "not read", never 0%.
 */
export function roleUtilisation(role: OrgRoleNode): RoleUtilisation {
  const spend = role.periodSpend;
  if (!spend) {
    return { kind: 'not-read', text: format(UTILISATION_NOT_READ_MSG) };
  }
  if (spend.envelopeUsedPercent === undefined || spend.envelopeRemainingPercent === undefined) {
    return {
      kind: 'no-share',
      text: role.spendEnvelope?.unlimited
        ? format(t`Unlimited envelope: there is no share of it to use up.`)
        : format(t`No monthly envelope, so there is no utilisation to show.`),
    };
  }
  const used = spend.envelopeUsedPercent.toFixed(1);
  const left = spend.envelopeRemainingPercent.toFixed(1);
  return {
    kind: 'measured',
    percent: Math.max(0, Math.min(100, spend.envelopeUsedPercent)),
    text: format(
      t({
        comment: 'used and left are percentages of the monthly envelope, with one decimal.',
      })`${used}% of the envelope used this month, ${left}% left`,
    ),
  };
}

/** The circuit-breaker as the gauge draws it. */
export interface BreakerGauge {
  state: CircuitBreakerStatus['state'];
  /** Short badge text (`ARMED`, `TRIPPED`, `UNLIMITED`, `UNOBSERVED`). */
  badge: string;
  /** One sentence saying what the state means, including that unobserved is not safe. */
  explanation: string;
  windows: WindowGauge[];
  escalation: string;
}

/** The badge of each breaker state (upper case, as the gauge draws it). */
const BREAKER_BADGE: Record<CircuitBreakerStatus['state'], Msg> = {
  unlimited: t({ ctx: 'circuit-breaker badge' })`UNLIMITED`,
  armed: t({ ctx: 'circuit-breaker badge' })`ARMED`,
  tripped: t({ ctx: 'circuit-breaker badge' })`TRIPPED`,
  unobserved: t({ ctx: 'circuit-breaker badge' })`UNOBSERVED`,
};

/** Project the breaker status onto the gauge model. */
export function breakerGauge(breaker: CircuitBreakerStatus): BreakerGauge {
  const windows = [
    windowGauge('daily', breaker.daily, breaker.spentKnown),
    windowGauge('monthly', breaker.monthly, breaker.spentKnown),
  ];
  const explanation: Record<CircuitBreakerStatus['state'], Msg> = {
    unlimited: t`No spend ceiling is configured, so nothing can trip.`,
    armed: t`A ceiling is configured, spend was observed and no ceiling is reached.`,
    tripped: breaker.invalidObservation
      ? t`The spend reading was invalid, so the breaker tripped fail-closed. Autonomous spend is blocked until a human acts.`
      : t`A ceiling is reached. Autonomous spend is blocked until a human acts.`,
    unobserved: t`A ceiling is configured but no spend reading is available, so whether it is armed or tripped cannot be told. This is not a safe state.`,
  };
  const role = breaker.escalationTargetRole;
  const targets = [
    role
      ? format(t({ comment: 'An escalation target; role is a role identifier.' })`role ${role}`)
      : undefined,
    breaker.escalationPeople.length > 0 ? breaker.escalationPeople.join(', ') : undefined,
  ].filter((part): part is string => part !== undefined);
  const chain = targets.join(' → ');
  return {
    state: breaker.state,
    // A server state outside the known four falls back to its raw upper case.
    badge: format(BREAKER_BADGE[breaker.state] ?? verbatim(breaker.state.toUpperCase())),
    explanation: format(explanation[breaker.state]),
    windows,
    escalation:
      targets.length > 0
        ? format(
            t({
              comment:
                'chain lists who is paged, in order, joined by arrows: "role finance_lead → alice@example.com".',
            })`Pages ${chain} on a trip`,
          )
        : format(t`No page target configured`),
  };
}

/** Health badge of a heartbeat. */
export type HeartbeatHealth =
  | 'healthy'
  | 'running'
  | 'misfired'
  | 'failed'
  | 'skipped'
  | 'cancelled'
  | 'paused'
  | 'disabled'
  | 'not-observed';

const RUN_STATUS_HEALTH: Record<HeartbeatRunStatus, HeartbeatHealth> = {
  succeeded: 'healthy',
  running: 'running',
  failed: 'failed',
  misfired: 'misfired',
  skipped: 'skipped',
  cancelled: 'cancelled',
};

/**
 * The health badge of a heartbeat. A disabled entry is `disabled`; a paused
 * scheduled task is `paused`; without scheduler state (`live` absent) or a
 * latest run it is `not-observed` — never `healthy`.
 */
export function heartbeatHealth(heartbeat: DepartmentScheduleHeartbeat): HeartbeatHealth {
  if (!heartbeat.enabled) {
    return 'disabled';
  }
  const live = heartbeat.live;
  if (!live) {
    return 'not-observed';
  }
  if (live.paused) {
    return 'paused';
  }
  return live.lastRunStatus ? RUN_STATUS_HEALTH[live.lastRunStatus] : 'not-observed';
}

/** The message of each health badge. */
const HEARTBEAT_HEALTH_MSG: Record<HeartbeatHealth, Msg> = {
  healthy: t({ ctx: 'heartbeat health' })`Healthy`,
  running: t({ ctx: 'heartbeat health' })`Running`,
  misfired: t({ ctx: 'heartbeat health' })`Misfired`,
  failed: t({ ctx: 'heartbeat health' })`Failed`,
  skipped: t({ ctx: 'heartbeat health' })`Skipped`,
  cancelled: t({ ctx: 'heartbeat health' })`Cancelled`,
  paused: t({ ctx: 'heartbeat health' })`Paused`,
  disabled: t({ ctx: 'heartbeat health' })`Disabled`,
  'not-observed': t({ ctx: 'heartbeat health' })`Not observed`,
};

/**
 * Badge label per health. Each entry is a getter, so a read formats the
 * label in the locale current at that moment.
 */
export const HEARTBEAT_HEALTH_LABEL: Record<HeartbeatHealth, string> = Object.defineProperties(
  {} as Record<HeartbeatHealth, string>,
  Object.fromEntries(
    Object.entries(HEARTBEAT_HEALTH_MSG).map(([health, msg]) => [
      health,
      { enumerable: true, get: () => format(msg) },
    ]),
  ),
);

/** Relative time (`2h ago`, `in 22h`) of an RFC 3339 instant against `now`. */
export function relativeTime(iso: string | undefined, now: Date): string | undefined {
  if (!iso) {
    return undefined;
  }
  const at = Date.parse(iso);
  if (Number.isNaN(at)) {
    return undefined;
  }
  const deltaSeconds = Math.round((at - now.getTime()) / 1000);
  const abs = Math.abs(deltaSeconds);
  const seconds = abs;
  const minutes = Math.round(abs / 60);
  const hours = Math.round(abs / 3600);
  const days = Math.round(abs / 86_400);
  const unit = format(
    abs < 60
      ? t({ comment: 'Compact duration in seconds.' })`${seconds}s`
      : abs < 3600
        ? t({ comment: 'Compact duration in minutes.' })`${minutes}m`
        : abs < 86_400
          ? t({ comment: 'Compact duration in hours.' })`${hours}h`
          : t({ comment: 'Compact duration in days.' })`${days}d`,
  );
  return format(
    deltaSeconds < 0
      ? t({ comment: 'unit is a compact duration such as 2h.' })`${unit} ago`
      : t({ comment: 'unit is a compact duration such as 2h.' })`in ${unit}`,
  );
}

/** The persistent agent's live status line; honest when no live session is reported. */
export function oracleStatusLine(oracle: OracleHeartbeatNode, oracleSessionsRead: boolean): string {
  if (!oracle.live) {
    return oracleSessionsRead ? format(t`No live session`) : format(t`Live session state not read`);
  }
  // The status is the server's session state, shown as it is.
  const parts: string[] = [oracle.live.status];
  const cursor = oracle.live.lastEventCursor;
  if (cursor) {
    parts.push(
      format(t({ comment: 'cursor is the opaque id of the last event read.' })`cursor ${cursor}`),
    );
  }
  if (oracle.live.forkCacheHitRate !== undefined) {
    const rate = Math.round(oracle.live.forkCacheHitRate * 100);
    parts.push(
      format(
        t({ comment: 'rate is the fork cache hit rate, a whole percent.' })`fork cache ${rate}%`,
      ),
    );
  }
  return parts.join(' • ');
}

/**
 * The scheduled task a schedule heartbeat belongs to. The server joins tasks
 * to `schedules.<id>` by NAME (`Scheduled-Tasks.md` Extension-Owned Schedules
 * is the planned owner key), so "Run Now" resolves the task the same way; no
 * match means there is nothing to trigger.
 */
export function findScheduledTask(
  heartbeat: DepartmentScheduleHeartbeat,
  tasks: readonly ScheduledTaskDto[],
): ScheduledTaskDto | undefined {
  if (heartbeat.kind !== 'schedule') {
    return undefined;
  }
  return tasks.find(task => task.name === heartbeat.id && task.status !== 'Disabled');
}

/** Why "Run Now" is unavailable for `heartbeat`, or `undefined` when it is available. */
export function runNowBlockedReason(
  heartbeat: DepartmentScheduleHeartbeat,
  task: ScheduledTaskDto | undefined,
  schedulerRead: boolean,
): string | undefined {
  if (heartbeat.kind === 'trigger') {
    return format(t`Event triggers have no manual run API yet`);
  }
  if (!heartbeat.enabled) {
    return format(t`The schedule is disabled`);
  }
  if (!schedulerRead) {
    return format(t`The scheduler could not be read`);
  }
  if (!task) {
    const id = heartbeat.id;
    return format(
      t({
        comment: 'id is the schedule identifier.',
      })`No scheduled task named "${id}" exists on the server`,
    );
  }
  return undefined;
}

// =============================================================================
// State machine
// =============================================================================

/** What the inspection drawer shows. */
export type Selection = { kind: 'role'; id: string } | { kind: 'person'; id: string };

/** The outcome of the latest "Run Now". */
export interface RunNowOutcome {
  heartbeatId: string;
  ok: boolean;
  message: string;
}

export interface OrgChartState {
  loading: boolean;
  error: string | undefined;
  workspaces: CatalogWorkspace[];
  workspaceId: string | undefined;
  chart: WorkspaceOrgChartResponse | undefined;
  /** Scheduled tasks, when the scheduler list could be read. */
  scheduledTasks: ScheduledTaskDto[];
  schedulerRead: boolean;
  /** The request category whose escalation chain is highlighted. */
  highlightedCategory: string | undefined;
  selection: Selection | undefined;
  runNowPending: ReadonlySet<string>;
  runNowOutcome: RunNowOutcome | undefined;
}

export type OrgChartSubscriber = (state: OrgChartState) => void;

export interface OrgChartVMConfig {
  api: OrgChartApi;
  scheduler: OrgChartScheduler;
  /** The workspace to open (for example from `?workspace=`); else the first of the catalog. */
  initialWorkspaceId?: string;
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Org-Chart & Heartbeat view-model. */
export class OrgChartVM {
  private state: OrgChartState = {
    loading: false,
    error: undefined,
    workspaces: [],
    workspaceId: undefined,
    chart: undefined,
    scheduledTasks: [],
    schedulerRead: false,
    highlightedCategory: undefined,
    selection: undefined,
    runNowPending: new Set(),
    runNowOutcome: undefined,
  };
  private readonly subscribers = new Set<OrgChartSubscriber>();
  private readonly api: OrgChartApi;
  private readonly scheduler: OrgChartScheduler;
  private requested: string | undefined;
  /** Guards against an older response overwriting a newer workspace's chart. */
  private generation = 0;

  constructor(config: OrgChartVMConfig) {
    this.api = config.api;
    this.scheduler = config.scheduler;
    this.requested = config.initialWorkspaceId;
  }

  getState(): OrgChartState {
    return this.state;
  }

  subscribe(subscriber: OrgChartSubscriber): () => void {
    this.subscribers.add(subscriber);
    return () => this.subscribers.delete(subscriber);
  }

  private set(patch: Partial<OrgChartState>): void {
    this.state = { ...this.state, ...patch };
    for (const subscriber of this.subscribers) {
      subscriber(this.state);
    }
  }

  /** Load the workspace catalog, then the chart of the requested (or first) workspace. */
  async refresh(): Promise<void> {
    this.set({ loading: true, error: undefined });
    try {
      const workspaces = await this.api.listWorkspaces();
      const wanted = this.requested ?? this.state.workspaceId;
      const workspaceId = workspaces.find(w => w.id === wanted)?.id ?? workspaces[0]?.id;
      this.set({ workspaces, workspaceId });
      if (!workspaceId) {
        this.set({ loading: false, chart: undefined });
        return;
      }
      await this.loadChart(workspaceId);
    } catch (error) {
      this.set({ loading: false, error: messageOf(error) });
    }
  }

  /** Switch to another workspace of the catalog. */
  async selectWorkspace(id: string): Promise<void> {
    this.requested = id;
    this.set({
      workspaceId: id,
      selection: undefined,
      highlightedCategory: undefined,
      runNowOutcome: undefined,
    });
    this.set({ loading: true, error: undefined });
    try {
      await this.loadChart(id);
    } catch (error) {
      this.set({ loading: false, error: messageOf(error) });
    }
  }

  private async loadChart(workspaceId: string): Promise<void> {
    const generation = ++this.generation;
    // The chart is the authority; the scheduler list only enables "Run Now",
    // so its failure degrades that action instead of hiding the chart.
    const [chart, tasks] = await Promise.all([
      this.api.getWorkspaceOrgChart(workspaceId),
      this.scheduler.listScheduledTasks().then(
        response => ({ read: true as const, items: response.items }),
        () => ({ read: false as const, items: [] as ScheduledTaskDto[] }),
      ),
    ]);
    if (generation !== this.generation) {
      return;
    }
    this.set({
      loading: false,
      chart,
      scheduledTasks: tasks.items,
      schedulerRead: tasks.read,
    });
  }

  /** Highlight the escalation chain of `category`; selecting it again clears it. */
  toggleCategory(category: string): void {
    this.set({
      highlightedCategory: this.state.highlightedCategory === category ? undefined : category,
    });
  }

  /** Open the inspection drawer on a role or person; selecting it again closes it. */
  select(selection: Selection | undefined): void {
    const current = this.state.selection;
    const same =
      current && selection && current.kind === selection.kind && current.id === selection.id;
    this.set({ selection: same ? undefined : selection });
  }

  /** The scheduled task "Run Now" would trigger for `heartbeat`. */
  scheduledTaskFor(heartbeat: DepartmentScheduleHeartbeat): ScheduledTaskDto | undefined {
    return findScheduledTask(heartbeat, this.state.scheduledTasks);
  }

  /** Fire `heartbeat` now through the scheduler, then re-read the chart. */
  async runNow(heartbeat: DepartmentScheduleHeartbeat): Promise<void> {
    const task = this.scheduledTaskFor(heartbeat);
    const blocked = runNowBlockedReason(heartbeat, task, this.state.schedulerRead);
    if (blocked || !task) {
      this.set({
        runNowOutcome: {
          heartbeatId: heartbeat.id,
          ok: false,
          message: blocked ?? format(t`Nothing to run`),
        },
      });
      return;
    }
    this.set({ runNowPending: new Set([...this.state.runNowPending, heartbeat.id]) });
    let outcome: RunNowOutcome;
    try {
      await this.scheduler.triggerScheduledTask(task.id);
      const id = heartbeat.id;
      outcome = {
        heartbeatId: id,
        ok: true,
        message: format(t({ comment: 'id is the schedule identifier.' })`Triggered ${id}`),
      };
    } catch (error) {
      outcome = { heartbeatId: heartbeat.id, ok: false, message: messageOf(error) };
    }
    const pending = new Set(this.state.runNowPending);
    pending.delete(heartbeat.id);
    this.set({ runNowPending: pending, runNowOutcome: outcome });
    if (outcome.ok && this.state.workspaceId) {
      try {
        await this.loadChart(this.state.workspaceId);
      } catch (error) {
        this.set({ error: messageOf(error) });
      }
    }
  }
}

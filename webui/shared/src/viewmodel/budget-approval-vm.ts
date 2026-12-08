/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The budget approval card's view model (specs/Spend-Circuit-Breakers.md
 * § "Smart Inbox Escalation & Notification Routing", item 1, and § "Resuming
 * via CLI, REST, and WebUI"): what a `paused_by_budget` session's banner and
 * card say, the top-ups they offer, the custom top-up grammar, and what a
 * refused approval tells the operator.
 *
 * Money follows specs/WebUI-PRD.md § WUI-AREQ1 (the operator's decision for
 * this card, 2026-11-25: "Subscription-equiv. $"): the details give the
 * window's spend as the real (subscription-equivalent) cost and, labelled, its
 * API-equivalent cost, with the cost popup's labels and tooltips
 * (`cost-figures`). The budget's spend is counted at API rates only, so the
 * real figure says it is not known instead of guessing, and no saving is
 * shown. The top-ups the operator authorizes ("Approve +$10") are budget
 * amounts in the ceiling's unit. A USD ceiling is otherwise shown as how much
 * of it is used, the breakdown in tokens and in shares of the window, and the
 * cache as time left.
 *
 * Pure TypeScript with no framework imports, like the other view models.
 */

import type {
  ApproveBudgetRequest,
  ApproveBudgetResponse,
  BudgetAncestorLevel,
  BudgetPauseState,
  BudgetSpendShare,
  InboxBudgetSpend,
  InboxItem,
  SpendApprovalRefusal,
  SpendTopUpGap,
} from '@agent-harbor/rest-client';

import {
  API_EQUIVALENT_LABEL,
  API_EQUIVALENT_TOOLTIP,
  REAL_COST_TOOLTIP,
  formatMicroUsd,
} from './cost-figures';

const MICRODOLLARS_PER_DOLLAR = 1_000_000;

/** How a scope reads on the card: `Campaign`, `Role implementer`, ... */
export function budgetScopeLabel(scope: string): string {
  if (scope === 'branch') return 'This session';
  if (scope === 'campaign') return 'Campaign';
  if (scope === 'org') return 'Organization';
  const [kind, id] = scope.split(':', 2);
  if (kind === 'role' && id) return `Role ${id}`;
  if (kind === 'department' && id) return `Department ${id}`;
  return scope;
}

/** How a window reads: `per-campaign`, `daily`, ... */
export function budgetWindowLabel(window: string): string {
  switch (window) {
    case 'per_branch':
      return 'per-session';
    case 'per_campaign':
      return 'per-campaign';
    default:
      return window;
  }
}

/** How a ceiling's unit reads: `USD`, `token`, `subscription window`. */
function unitLabel(unit: string): string {
  switch (unit) {
    case 'usd':
      return 'USD';
    case 'tokens':
      return 'token';
    case 'subscription_window_percent':
      return 'subscription window';
    default:
      return unit;
  }
}

/** A token count for a person: `950`, `12.5k`, `2.1M`. */
export function formatTokens(tokens: number): string {
  const trim = (value: number) => value.toFixed(1).replace(/\.0$/, '');
  if (tokens >= 1_000_000) return `${trim(tokens / 1_000_000)}M`;
  if (tokens >= 1_000) return `${trim(tokens / 1_000)}k`;
  return String(tokens);
}

/** A whole-dollar or cents budget amount the operator authorizes: `$10`, `$12.50`. */
export function formatTopUpDollars(microdollars: number): string {
  const dollars = microdollars / MICRODOLLARS_PER_DOLLAR;
  return Number.isInteger(dollars) ? `$${dollars}` : `$${dollars.toFixed(2)}`;
}

/** How much of the ceiling the window spent, whole percent, rounded down. */
export function usedPercent(pause: BudgetPauseState): number {
  if (pause.limitValue <= 0) return 100;
  return Math.floor((pause.spentValue * 100) / pause.limitValue);
}

/**
 * The banner's line: which scope and window tripped, and how far
 * (`Campaign per-campaign USD budget reached: 100% used`). A token ceiling
 * also states its figures, which are not money.
 */
export function budgetHeadline(pause: BudgetPauseState): string {
  const what = `${budgetScopeLabel(pause.scope)} ${budgetWindowLabel(pause.window)} ${unitLabel(pause.unit)} budget reached`;
  if (pause.unit === 'tokens') {
    return `${what}: ${formatTokens(pause.spentValue)} of ${formatTokens(pause.limitValue)} tokens used`;
  }
  return `${what}: ${usedPercent(pause)}% used`;
}

/** A money row of the card's details: the figure's name, the figure and what it is. */
export interface BudgetMoneyRow {
  key: 'real' | 'api-equivalent';
  /** `Real cost` or `API-equivalent cost`, as the cost popup names them. */
  label: string;
  value: string;
  /** The name's tooltip, the cost popup's. */
  title: string;
}

/**
 * The tripped window's spend in money (WUI-AREQ1): the real cost, which the
 * budget does not carry (its spend and ceilings are API-equivalent dollars,
 * specs/Spend-Circuit-Breakers.md `subscription_accounting`), so it says so,
 * then the API-equivalent cost, labelled: the ceiling's spent amount for a USD
 * ceiling, else the priced turns' cost when the item carries the spend.
 */
export function budgetSpendRows(
  pause: BudgetPauseState,
  spend: InboxBudgetSpend | undefined,
): BudgetMoneyRow[] {
  let api: string;
  if (pause.unit === 'usd') {
    api = `${formatMicroUsd(pause.spentValue)} of the ${formatMicroUsd(pause.limitValue)} ceiling`;
  } else if (spend) {
    const unpriced = spend.unpricedTurns;
    api = `${formatMicroUsd(spend.costMicrodollars)}${
      unpriced > 0 ? ` (${unpriced} turn${unpriced === 1 ? '' : 's'} not priced)` : ''
    }`;
  } else {
    return [];
  }
  return [
    {
      key: 'real',
      label: 'Real cost',
      value: 'not known: the budget counts its spend at API rates',
      title: REAL_COST_TOOLTIP,
    },
    {
      key: 'api-equivalent',
      label: `${API_EQUIVALENT_LABEL} cost`,
      value: api,
      title: API_EQUIVALENT_TOOLTIP,
    },
  ];
}

/** One row of the card's token breakdown. */
export interface BreakdownRow {
  key: 'uncachedInput' | 'cacheRead' | 'cacheWrite' | 'output';
  label: string;
  tokens: string;
  /** Its share of the window's tokens, whole percent. */
  percent: number;
}

const CATEGORY_LABELS: ReadonlyArray<[BreakdownRow['key'], string]> = [
  ['uncachedInput', 'Uncached input'],
  ['cacheRead', 'Cache read'],
  ['cacheWrite', 'Cache write'],
  ['output', 'Output'],
];

function percentOf(part: number, whole: number): number {
  return whole > 0 ? Math.round((part * 100) / whole) : 0;
}

/** The window's tokens by category, in the card's order. */
export function breakdownRows(spend: InboxBudgetSpend): BreakdownRow[] {
  const total =
    spend.tokens.uncachedInput +
    spend.tokens.cacheRead +
    spend.tokens.cacheWrite +
    spend.tokens.output;
  return CATEGORY_LABELS.map(([key, label]) => ({
    key,
    label,
    tokens: formatTokens(spend.tokens[key]),
    percent: percentOf(spend.tokens[key], total),
  }));
}

/** One of the top sessions or models: its share of what tripped the ceiling. */
export interface SpenderRow {
  id: string;
  /** `62%` of the window, by the ceiling's unit (cost for USD, tokens otherwise). */
  share: string;
  tokens: string;
}

/** The top sessions or models, each as its share of the window in the ceiling's unit. */
export function spenderRows(
  list: readonly BudgetSpendShare[],
  spend: InboxBudgetSpend,
  unit: string,
): SpenderRow[] {
  const byCost = unit === 'usd';
  const whole = byCost
    ? spend.costMicrodollars
    : spend.tokens.uncachedInput +
      spend.tokens.cacheRead +
      spend.tokens.cacheWrite +
      spend.tokens.output;
  return list.map(share => ({
    id: share.id,
    share: `${percentOf(byCost ? share.costMicrodollars : share.tokens, whole)}%`,
    tokens: formatTokens(share.tokens),
  }));
}

/**
 * The cache line of a budget item: how long the paused session's prompt
 * cache stays warm, counted down to the server's now from the deadline the
 * item's warmth carries. The server sends `budget.cacheExpiresInSecs` only
 * while the cache is warm or expiring; `null` without it, without a
 * deadline, or once the deadline has passed.
 */
export function cacheLine(item: InboxItem, serverNowMs: number): string | null {
  if (item.budget?.cacheExpiresInSecs === undefined) return null;
  const deadline = item.cacheWarmth?.deadline;
  const leftMs = deadline ? Date.parse(deadline) - serverNowMs : Number.NaN;
  if (!Number.isFinite(leftMs) || leftMs <= 0) return null;
  const secs = Math.floor(leftMs / 1000);
  const minutes = Math.floor(secs / 60);
  const seconds = secs % 60;
  const left = minutes > 0 ? `${minutes}m ${String(seconds).padStart(2, '0')}s` : `${seconds}s`;
  return `Cache warm for ${left}: resuming before it expires reuses the cached prompt instead of writing it again`;
}

/** A one-click top-up the card offers. */
export interface QuickTopUp {
  /** `Approve +$10 & Resume`. */
  label: string;
  request: ApproveBudgetRequest;
}

/**
 * The one-click top-ups of a ceiling: **Approve +$10** and **Approve +$50**
 * for a USD ceiling; for a token ceiling, which a dollar amount cannot
 * raise, its suggested top-up. A subscription-window ceiling takes none.
 */
export function quickTopUps(pause: BudgetPauseState): QuickTopUp[] {
  if (pause.unit === 'usd') {
    return [10, 50].map(dollars => ({
      label: `Approve +$${dollars} & Resume`,
      request: { unit: 'usd', mode: 'add', amount: dollars * MICRODOLLARS_PER_DOLLAR },
    }));
  }
  if (pause.unit === 'tokens' && pause.suggestedTopUp > 0) {
    return [
      {
        label: `Approve +${formatTokens(pause.suggestedTopUp)} tokens & Resume`,
        request: { unit: 'tokens', mode: 'add', amount: pause.suggestedTopUp },
      },
    ];
  }
  return [];
}

/** The text the custom top-up field starts with: the suggested top-up in the grammar. */
export function suggestedTopUpText(pause: BudgetPauseState): string {
  if (pause.unit === 'usd') {
    // Whole cents, rounded up, so the suggestion still clears the ceiling.
    const cents = Math.ceil(pause.suggestedTopUp / 10_000);
    const dollars = cents / 100;
    return `+$${Number.isInteger(dollars) ? dollars : dollars.toFixed(2)}`;
  }
  return `+${pause.suggestedTopUp}t`;
}

/**
 * `digits` (a decimal with at most `places` fractional digits) times
 * `10^places`, exactly, as BigInt arithmetic; `null` for anything else.
 */
function scaled(digits: string, places: number): bigint | null {
  const [whole = '', fraction = '', extra] = digits.split('.');
  if (extra !== undefined || (whole === '' && fraction === '')) return null;
  if (!/^\d*$/.test(whole) || !/^\d*$/.test(fraction) || fraction.length > places) return null;
  const padded = fraction.padEnd(places, '0');
  return BigInt(whole || '0') * 10n ** BigInt(places) + BigInt(padded || '0');
}

/** `digits` times `multiplier` (a power of ten) as whole units, or `null`. */
function scaledBy(digits: string, multiplier: number): bigint | null {
  const places = Math.round(Math.log10(multiplier));
  const fraction = digits.split('.')[1] ?? '';
  if (fraction.length > places) return null;
  return scaled(digits, places);
}

/** A custom top-up the operator typed: the request, or why it is not one. */
export type ParsedTopUp =
  | { ok: true; request: ApproveBudgetRequest }
  | { ok: false; error: string };

/**
 * A budget amount the operator types back and that still clears what it
 * names: USD rounded up to the cent (`+$2.05` for 2,040,001 microdollars),
 * tokens as a count in the grammar (`+40001t`).
 */
export function topUpText(unit: 'usd' | 'tokens', amount: number): string {
  if (unit === 'usd') {
    const cents = Math.ceil(amount / 10_000);
    const dollars = cents / 100;
    return `+$${Number.isInteger(dollars) ? dollars : dollars.toFixed(2)}`;
  }
  return `+${amount}t`;
}

/**
 * Read a custom top-up in the CLI's `--approve-budget` grammar
 * (specs/Spend-Circuit-Breakers.md § "CLI: `ah session resume <id>
 * --approve-budget <delta>`"; `ApproveBudgetRequest::from_delta` on the
 * server side): `+$50`, `+$12.50` or `+50usd` add dollars, `$150` or
 * `150usd` set the ceiling, `+2M-tokens`, `+500k-tokens` or `+20000t` add
 * tokens. Dollars are exact to the microdollar. The unit must be the
 * ceiling's (`unit`), which the server checks too.
 */
export function parseTopUp(
  text: string,
  unit: string,
  reason?: string,
  ceiling = 'The tripped ceiling',
): ParsedTopUp {
  const fail = (error: string): ParsedTopUp => ({ ok: false, error });
  const grammar =
    'write +$50, +$12.50 or +50usd to raise a USD ceiling, $150 to set it, or +2M-tokens, +500k-tokens or +20000t to raise a token ceiling';
  const trimmed = text.trim();
  const add = trimmed.startsWith('+');
  const rest = add ? trimmed.slice(1) : trimmed;
  const lower = rest.toLowerCase();
  let parsedUnit: 'usd' | 'tokens';
  let amount: bigint | null;
  if (rest.startsWith('$')) {
    parsedUnit = 'usd';
    amount = scaled(rest.slice(1), 6);
  } else if (lower.endsWith('usd')) {
    parsedUnit = 'usd';
    amount = scaled(rest.slice(0, -3), 6);
  } else if (rest.endsWith('M-tokens')) {
    parsedUnit = 'tokens';
    amount = scaledBy(rest.slice(0, -'M-tokens'.length), 1_000_000);
  } else if (rest.endsWith('k-tokens') || rest.endsWith('K-tokens')) {
    parsedUnit = 'tokens';
    amount = scaledBy(rest.slice(0, -'k-tokens'.length), 1_000);
  } else if (rest.endsWith('t')) {
    parsedUnit = 'tokens';
    amount = scaledBy(rest.slice(0, -1), 1);
  } else {
    return fail(`"${trimmed}" is not a top-up: ${grammar}`);
  }
  if (amount === null || amount === 0n || (parsedUnit === 'tokens' && !add)) {
    return fail(`"${trimmed}" is not a top-up: ${grammar}`);
  }
  if (amount > BigInt(Number.MAX_SAFE_INTEGER)) return fail(`"${trimmed}" is too large`);
  if (parsedUnit !== unit) {
    const ceilingUnit = unit === 'usd' ? 'USD' : unit === 'tokens' ? 'tokens' : unitLabel(unit);
    return fail(`${ceiling} is in ${ceilingUnit}: enter a ${unitLabel(unit)} top-up`);
  }
  const trimmedReason = reason?.trim();
  return {
    ok: true,
    request: {
      unit: parsedUnit,
      mode: add ? 'add' : 'set',
      amount: Number(amount),
      ...(trimmedReason ? { reason: trimmedReason } : {}),
    },
  };
}

/**
 * How a level reads: `This session`, `Campaign`, `Role`, `Department`,
 * `Organization`.
 */
export function ancestorLevelLabel(level: BudgetAncestorLevel): string {
  switch (level) {
    case 'branch':
      return 'This session';
    case 'campaign':
      return 'Campaign';
    case 'role':
      return 'Role';
    case 'department':
      return 'Department';
    case 'org':
      return 'Organization';
  }
}

/**
 * One level the card asks a top-up for, after the server refused an
 * approval with `spend_ancestor_top_up_required`
 * (specs/Spend-Circuit-Breakers.md § "CLI: `ah session resume <id>
 * --approve-budget <delta>`"): an ancestor level, a narrower one (the
 * session's own), or the tripped level for its other windows. Its label,
 * the minimum the server named (the largest gap among the level's
 * re-tripping ceilings), and the text the field starts with (that minimum,
 * in the grammar). One amount raises each of the level's ceilings that
 * would trip again.
 */
export interface AncestorTopUpField {
  level: BudgetAncestorLevel;
  unit: 'usd' | 'tokens';
  /** `Campaign`, `Organization`, ... */
  label: string;
  /** The smallest top-up that clears it, microdollars or tokens. */
  minimum: number;
  /** `+$2.05` or `+40001t`. */
  minimumText: string;
}

/** The fields of a refusal's gaps, one per level and unit, in the server's order. */
export function ancestorTopUpFields(gaps: readonly SpendTopUpGap[]): AncestorTopUpField[] {
  return gaps.map(gap => ({
    level: gap.level,
    unit: gap.unit,
    label: ancestorLevelLabel(gap.level),
    minimum: gap.minimum,
    minimumText: topUpText(gap.unit, gap.minimum),
  }));
}

/** An approval with its ancestor top-ups, or why the typed amounts are not one. */
export type ParsedApproval =
  | { ok: true; request: ApproveBudgetRequest }
  | { ok: false; error: string };

/**
 * `request` (the approval the server refused) with an explicit top-up of
 * each level in `fields`, read from `texts` (keyed by
 * {@link ancestorFieldKey}) in the Custom Top-Up grammar. An addition must
 * be in the level's unit and at least the level's minimum. A new ceiling
 * (`$150`) is sent as `mode: 'set'`: the card does not know the level's
 * ceiling in force or its spend, so the server checks that the new ceiling
 * is above both and clears the minimum. A level is never topped up without
 * the operator's own amount.
 */
export function withAncestorTopUps(
  request: ApproveBudgetRequest,
  fields: readonly AncestorTopUpField[],
  texts: Readonly<Record<string, string>>,
): ParsedApproval {
  const topUps: NonNullable<ApproveBudgetRequest['topUps']> = [];
  for (const field of fields) {
    const text = texts[ancestorFieldKey(field)] ?? '';
    const parsed = parseTopUp(
      text,
      field.unit,
      undefined,
      // The branch level reads "This session", so its ceiling is the
      // session's, not "the this session ceiling".
      field.level === 'branch'
        ? "The session's ceiling"
        : `The ${field.label.toLowerCase()} ceiling`,
    );
    if (!parsed.ok) return { ok: false, error: `${field.label}: ${parsed.error}` };
    if (parsed.request.mode === 'set') {
      topUps.push({
        level: field.level,
        unit: field.unit,
        mode: 'set',
        amount: parsed.request.amount,
      });
      continue;
    }
    if (parsed.request.amount < field.minimum) {
      return { ok: false, error: `${field.label} needs at least ${field.minimumText}` };
    }
    topUps.push({ level: field.level, unit: field.unit, amount: parsed.request.amount });
  }
  return { ok: true, request: { ...request, topUps } };
}

/** The key of an ancestor field's text: its level and unit. */
export function ancestorFieldKey(field: Pick<AncestorTopUpField, 'level' | 'unit'>): string {
  return `${field.level}:${field.unit}`;
}

/** The CLI command that approves `request` for `sessionId` (`ah session resume … --approve-budget …`). */
export function approveCommand(sessionId: string, request: ApproveBudgetRequest): string {
  const amount = request.unit === 'usd' ? formatTopUpDollars(request.amount) : `${request.amount}t`;
  const delta = request.mode === 'add' ? `+${amount}` : amount;
  const topUps = (request.topUps ?? []).map(topUp => {
    const value = topUp.unit === 'usd' ? formatTopUpDollars(topUp.amount) : `${topUp.amount}t`;
    const sign = topUp.mode === 'set' ? '' : '+';
    return ` --top-up '${topUp.level}=${sign}${value}'`;
  });
  return `ah session resume ${sessionId} --approve-budget '${delta}'${topUps.join('')}`;
}

/** What the card says after a refused approval. */
export interface RefusalMessage {
  /** One line: what happened. */
  title: string;
  /** The server's own explanation, when it gave one. */
  detail?: string;
  /** Who to ask instead (`product-owner (maria)`). */
  askNext?: string;
  /** The CLI command that approves from a machine that can (the solo operator's terminal). */
  command?: string;
  /** Whether the inbox should be read again (the pause changed under the card). */
  refresh: boolean;
  /**
   * For `spend_ancestor_top_up_required`: each level the operator must top
   * up explicitly, with its minimum.
   */
  ancestors?: AncestorTopUpField[];
}

/** The card's message for a refused approval of `request` for `sessionId`. */
export function refusalMessage(
  refusal: SpendApprovalRefusal,
  sessionId: string,
  request: ApproveBudgetRequest,
): RefusalMessage {
  const next = refusal.nextApprover;
  const askNext = next
    ? next.people.length > 0
      ? `${next.role} (${next.people.join(', ')})`
      : next.role
    : undefined;
  const base = { ...(refusal.detail ? { detail: refusal.detail } : {}) };
  switch (refusal.code) {
    case 'spend_approval_forbidden':
      // With no next approver the workspace is solo (or the chain is
      // empty): the operator approves from their own terminal, where the
      // CLI presents the local approver credential this browser session
      // does not hold.
      return askNext
        ? {
            ...base,
            title: 'You cannot approve this budget from here.',
            askNext,
            refresh: false,
          }
        : {
            ...base,
            title:
              "You can't approve this budget from here. Approve it from a terminal on the machine running Agent Harbor:",
            command: approveCommand(sessionId, request),
            refresh: false,
          };
    case 'spend_envelope_exceeded':
      return {
        ...base,
        title: 'This top-up exceeds your monthly approval envelope.',
        ...(askNext ? { askNext } : {}),
        refresh: false,
      };
    case 'spend_pause_already_approved':
      return {
        ...base,
        title: 'Someone already approved this budget; its sessions are resuming.',
        refresh: true,
      };
    case 'not_paused_by_budget':
      return { ...base, title: 'The session is no longer paused by budget.', refresh: true };
    case 'spend_approval_ambiguous':
      return {
        ...base,
        title:
          "The campaign's sessions are paused on more than one budget: approve each from its session's page.",
        refresh: true,
      };
    case 'spend_top_up_invalid':
      // The server's detail quotes the window's spend in the ceiling's unit
      // ("$10.04 spent leaves a ceiling of …"). For a USD ceiling those are
      // API-equivalent dollars, which the card shows labelled as such
      // (specs/WebUI-PRD.md § WUI-AREQ1). A token ceiling's detail is in tokens.
      return {
        ...(refusal.detail
          ? {
              detail:
                request.unit === 'usd'
                  ? `${API_EQUIVALENT_LABEL} dollars: ${refusal.detail}`
                  : refusal.detail,
            }
          : {}),
        title:
          'This top-up does not resume the session: the raised ceiling is still at or below what the window has used. Approve a larger top-up.',
        refresh: false,
      };
    case 'spend_ancestor_top_up_required': {
      const ancestors = ancestorTopUpFields(refusal.topUpGaps ?? []);
      return {
        ...base,
        title:
          'Raising this budget alone would pause the session again: other budgets of this session are at their limit too. Enter a top-up for each:',
        ...(ancestors.length > 0 ? { ancestors } : {}),
        refresh: false,
      };
    }
    case 'spend_top_up_not_required':
      return {
        ...base,
        title: 'A level you topped up does not need it. Remove its top-up and approve again.',
        refresh: false,
      };
    default:
      return {
        ...base,
        title:
          refusal.status === 0
            ? 'The approval could not reach the server.'
            : `The approval failed (HTTP ${refusal.status}).`,
        refresh: false,
      };
  }
}

/** The card's line after an approval. */
export function approvedMessage(response: ApproveBudgetResponse): string {
  const amount = (unit: string, delta: number) =>
    unit === 'usd' ? `+${formatTopUpDollars(delta)}` : `+${formatTokens(delta)} tokens`;
  const raised = amount(response.unit, response.delta);
  const ancestors = (response.ancestors ?? []).map(
    ancestor =>
      `${amount(ancestor.unit, ancestor.delta)} on ${budgetScopeLabel(ancestor.scope)} ${budgetWindowLabel(ancestor.window)}`,
  );
  const also = ancestors.length > 0 ? ` (and ${ancestors.join(', ')})` : '';
  const resumed = response.resumed.filter(session => session.status !== 'paused_by_budget').length;
  const sessions = resumed === 1 ? '1 session' : `${resumed} sessions`;
  return `Approved ${raised}${also} by ${response.approvedBy}; ${sessions} resumed.`;
}

/**
 * The inbox item that holds `sessionId`'s budget pause: its own item, or the
 * campaign's (or higher scope's) item it is a sibling in.
 */
export function budgetItemFor(
  items: readonly InboxItem[],
  sessionId: string,
): InboxItem | undefined {
  return items.find(
    item =>
      item.kind === 'budget_approval_required' &&
      (item.session?.id === sessionId || item.budget?.pausedSessions.includes(sessionId) === true),
  );
}

/**
 * Where an approval of `item` for `sessionId` goes: the campaign's route
 * when the item is one campaign's pause of several sessions (one approval
 * resumes them all), the session's otherwise.
 */
export function approvalTarget(
  item: InboxItem | undefined,
  sessionId: string,
): { kind: 'task'; taskId: string } | { kind: 'session'; sessionId: string } {
  const budget = item?.budget;
  if (budget?.campaignId && budget.pausedSessions.length > 1) {
    return { kind: 'task', taskId: budget.campaignId };
  }
  return { kind: 'session', sessionId };
}

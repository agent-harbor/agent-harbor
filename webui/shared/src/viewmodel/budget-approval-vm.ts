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

import { format, t, tn } from '../l10n';
import { apiEquivalentTooltip, formatMicroUsd, realCostTooltip } from './cost-figures';

const MICRODOLLARS_PER_DOLLAR = 1_000_000;

/** How a scope reads on the card: `Campaign`, `Role implementer`, ... */
export function budgetScopeLabel(scope: string): string {
  if (scope === 'branch' || scope === 'campaign' || scope === 'org')
    return ancestorLevelLabel(scope);
  const [kind, id] = scope.split(':', 2);
  if (kind === 'role' && id)
    return format(
      t({ comment: 'id: the name of an organization role, such as implementer' })`Role ${id}`,
    );
  if (kind === 'department' && id)
    return format(
      t({ comment: 'id: the name of a department of the organization' })`Department ${id}`,
    );
  // An unknown scope is shown as its key.
  return scope;
}

/** How a window reads: `per-campaign`, `daily`, ... */
export function budgetWindowLabel(window: string): string {
  switch (window) {
    case 'per_branch':
      return format(t({ ctx: 'budget window' })`per-session`);
    case 'per_campaign':
      return format(t({ ctx: 'budget window' })`per-campaign`);
    default:
      // Other windows (daily, ...) are shown as their keys.
      return window;
  }
}

/** How a ceiling's unit reads: `USD`, `token`, `subscription window`. */
function unitLabel(unit: string): string {
  switch (unit) {
    case 'usd':
      // The currency code, the same in every language.
      return 'USD';
    case 'tokens':
      return format(t({ ctx: 'budget unit, used as an adjective' })`token`);
    case 'subscription_window_percent':
      return format(t({ ctx: 'budget unit, used as an adjective' })`subscription window`);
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
  const scope = budgetScopeLabel(pause.scope);
  const window = budgetWindowLabel(pause.window);
  if (pause.unit === 'tokens') {
    const spent = formatTokens(pause.spentValue);
    const limit = formatTokens(pause.limitValue);
    return format(
      t({
        comment:
          'scope: whose budget (This session, Campaign, Role implementer, ...); window: its window (per-session, daily, ...); spent, limit: token counts such as 12.5k',
      })`${scope} ${window} token budget reached: ${spent} of ${limit} tokens used`,
    );
  }
  const unit = unitLabel(pause.unit);
  // Pre-formatted so English keeps its ungrouped digits.
  const percent = String(usedPercent(pause));
  return format(
    t({
      comment:
        'scope: whose budget (This session, Campaign, Role implementer, ...); window: its window (per-session, daily, ...); unit: the ceiling unit (USD, subscription window); percent: whole percent of the ceiling used',
    })`${scope} ${window} ${unit} budget reached: ${percent}% used`,
  );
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
    const spent = formatMicroUsd(pause.spentValue);
    const limit = formatMicroUsd(pause.limitValue);
    api = format(
      t({
        comment: 'spent, limit: dollar amounts such as $10.04',
      })`${spent} of the ${limit} ceiling`,
    );
  } else if (spend) {
    const cost = formatMicroUsd(spend.costMicrodollars);
    const count = spend.unpricedTurns;
    api =
      count > 0
        ? format(
            tn(
              '{$cost} ({$count} turn not priced)',
              '{$cost} ({$count} turns not priced)',
              { count, cost },
              {
                comment: 'cost: a dollar amount such as $10.04; count: turns whose cost is unknown',
              },
            ),
          )
        : cost;
  } else {
    return [];
  }
  return [
    {
      key: 'real',
      label: format(t`Real cost`),
      value: format(t`not known: the budget counts its spend at API rates`),
      title: realCostTooltip(),
    },
    {
      key: 'api-equivalent',
      label: format(t`API-equivalent cost`),
      value: api,
      title: apiEquivalentTooltip(),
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

/** The breakdown's categories, in the card's order. */
const CATEGORY_KEYS: ReadonlyArray<BreakdownRow['key']> = [
  'uncachedInput',
  'cacheRead',
  'cacheWrite',
  'output',
];

/** How a token category reads, in the current locale. */
function categoryLabel(key: BreakdownRow['key']): string {
  switch (key) {
    case 'uncachedInput':
      return format(t({ ctx: 'token category' })`Uncached input`);
    case 'cacheRead':
      return format(t({ ctx: 'token category' })`Cache read`);
    case 'cacheWrite':
      return format(t({ ctx: 'token category' })`Cache write`);
    case 'output':
      return format(t({ ctx: 'token category' })`Output`);
  }
}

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
  return CATEGORY_KEYS.map(key => ({
    key,
    label: categoryLabel(key),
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
  return list.map(share => {
    const percent = percentOf(byCost ? share.costMicrodollars : share.tokens, whole);
    return {
      id: share.id,
      share: format(
        t({ comment: 'percent: a whole-number share of the budget window' })`${percent}%`,
      ),
      tokens: formatTokens(share.tokens),
    };
  });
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
  // Minutes are pre-formatted so English keeps its ungrouped digits.
  const minutes = String(Math.floor(secs / 60));
  const seconds = secs % 60;
  let left: string;
  if (secs >= 60) {
    const paddedSeconds = String(seconds).padStart(2, '0');
    left = format(
      t({
        comment:
          'Time left. minutes, paddedSeconds: minutes and two-digit seconds ("m", "s" abbreviate them)',
      })`${minutes}m ${paddedSeconds}s`,
    );
  } else {
    left = format(
      t({ comment: 'Time left. seconds: whole seconds ("s" abbreviates seconds)' })`${seconds}s`,
    );
  }
  return format(
    t({
      comment: 'left: how long the prompt cache stays warm, such as "4m 05s"',
    })`Cache warm for ${left}: resuming before it expires reuses the cached prompt instead of writing it again`,
  );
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
    return [10, 50].map(dollars => {
      const amount = formatTopUpDollars(dollars * MICRODOLLARS_PER_DOLLAR);
      return {
        label: format(
          t({ comment: 'amount: a dollar amount such as $10' })`Approve +${amount} & Resume`,
        ),
        request: { unit: 'usd', mode: 'add', amount: dollars * MICRODOLLARS_PER_DOLLAR },
      };
    });
  }
  if (pause.unit === 'tokens' && pause.suggestedTopUp > 0) {
    const tokens = formatTokens(pause.suggestedTopUp);
    return [
      {
        label: format(
          t({ comment: 'tokens: a token count such as 12.5k' })`Approve +${tokens} tokens & Resume`,
        ),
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
  ceilingName?: string,
): ParsedTopUp {
  const ceiling = ceilingName ?? format(t`The tripped ceiling`);
  const fail = (error: string): ParsedTopUp => ({ ok: false, error });
  const trimmed = text.trim();
  // The grammar's examples (+$50, +2M-tokens, ...) are input syntax: a
  // translation keeps them as written.
  const notATopUp = () => {
    const input = trimmed;
    return fail(
      format(
        t({
          comment:
            'input: what the operator typed. Keep the examples (+$50, +$12.50, +50usd, $150, +2M-tokens, +500k-tokens, +20000t) and "usd" exactly as written: they are input syntax.',
        })`"${input}" is not a top-up: write +$50, +$12.50 or +50usd to raise a USD ceiling, $150 to set it, or +2M-tokens, +500k-tokens or +20000t to raise a token ceiling`,
      ),
    );
  };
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
    return notATopUp();
  }
  if (amount === null || amount === 0n || (parsedUnit === 'tokens' && !add)) {
    return notATopUp();
  }
  if (amount > BigInt(Number.MAX_SAFE_INTEGER)) {
    const input = trimmed;
    return fail(
      format(t({ comment: 'input: the top-up the operator typed' })`"${input}" is too large`),
    );
  }
  if (parsedUnit !== unit) {
    if (unit === 'usd') {
      return fail(
        format(
          t({
            comment:
              'ceiling: which ceiling, such as "The tripped ceiling" or "The campaign ceiling"',
          })`${ceiling} is in USD: enter a USD top-up`,
        ),
      );
    }
    if (unit === 'tokens') {
      return fail(
        format(
          t({
            comment:
              'ceiling: which ceiling, such as "The tripped ceiling" or "The campaign ceiling"',
          })`${ceiling} is in tokens: enter a token top-up`,
        ),
      );
    }
    const unitName = unitLabel(unit);
    return fail(
      format(
        t({
          comment:
            'ceiling: which ceiling, such as "The tripped ceiling"; unitName: the ceiling unit, such as "subscription window"',
        })`${ceiling} is in ${unitName}: enter a ${unitName} top-up`,
      ),
    );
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
      return format(t({ ctx: 'budget scope' })`This session`);
    case 'campaign':
      return format(t({ ctx: 'budget scope' })`Campaign`);
    case 'role':
      return format(t({ ctx: 'budget scope' })`Role`);
    case 'department':
      return format(t({ ctx: 'budget scope' })`Department`);
    case 'org':
      return format(t({ ctx: 'budget scope' })`Organization`);
  }
}

/**
 * How a level's ceiling is named at the start of a top-up error: "The
 * campaign ceiling", and for the branch level, which reads "This session",
 * "The session's ceiling" rather than "the this session ceiling".
 */
function ancestorCeilingName(level: BudgetAncestorLevel): string {
  switch (level) {
    case 'branch':
      return format(t`The session's ceiling`);
    case 'campaign':
      return format(t`The campaign ceiling`);
    case 'role':
      return format(t`The role ceiling`);
    case 'department':
      return format(t`The department ceiling`);
    case 'org':
      return format(t`The organization ceiling`);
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
    const parsed = parseTopUp(text, field.unit, undefined, ancestorCeilingName(field.level));
    const label = field.label;
    if (!parsed.ok) {
      const error = parsed.error;
      return {
        ok: false,
        error: format(
          t({
            comment:
              'label: the budget level (Campaign, Organization, ...); error: why its top-up is refused',
          })`${label}: ${error}`,
        ),
      };
    }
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
      const minimum = field.minimumText;
      return {
        ok: false,
        error: format(
          t({
            comment:
              'label: the budget level (Campaign, Organization, ...); minimum: the smallest top-up, such as +$2.05 or +40001t',
          })`${label} needs at least ${minimum}`,
        ),
      };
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
            title: format(t`You cannot approve this budget from here.`),
            askNext,
            refresh: false,
          }
        : {
            ...base,
            title: format(
              t`You can't approve this budget from here. Approve it from a terminal on the machine running Agent Harbor:`,
            ),
            command: approveCommand(sessionId, request),
            refresh: false,
          };
    case 'spend_envelope_exceeded':
      return {
        ...base,
        title: format(t`This top-up exceeds your monthly approval envelope.`),
        ...(askNext ? { askNext } : {}),
        refresh: false,
      };
    case 'spend_pause_already_approved':
      return {
        ...base,
        title: format(t`Someone already approved this budget; its sessions are resuming.`),
        refresh: true,
      };
    case 'not_paused_by_budget':
      return {
        ...base,
        title: format(t`The session is no longer paused by budget.`),
        refresh: true,
      };
    case 'spend_approval_ambiguous':
      return {
        ...base,
        title: format(
          t`The campaign's sessions are paused on more than one budget: approve each from its session's page.`,
        ),
        refresh: true,
      };
    case 'spend_top_up_invalid': {
      // The server's detail quotes the window's spend in the ceiling's unit
      // ("$10.04 spent leaves a ceiling of …"). For a USD ceiling those are
      // API-equivalent dollars, which the card shows labelled as such
      // (specs/WebUI-PRD.md § WUI-AREQ1). A token ceiling's detail is in tokens.
      const detail = refusal.detail;
      return {
        ...(detail
          ? {
              detail:
                request.unit === 'usd'
                  ? format(
                      t({
                        comment:
                          "detail: the server's explanation, in English, quoting dollar amounts",
                      })`API-equivalent dollars: ${detail}`,
                    )
                  : detail,
            }
          : {}),
        title: format(
          t`This top-up does not resume the session: the raised ceiling is still at or below what the window has used. Approve a larger top-up.`,
        ),
        refresh: false,
      };
    }
    case 'spend_ancestor_top_up_required': {
      const ancestors = ancestorTopUpFields(refusal.topUpGaps ?? []);
      return {
        ...base,
        title: format(
          t`Raising this budget alone would pause the session again: other budgets of this session are at their limit too. Enter a top-up for each:`,
        ),
        ...(ancestors.length > 0 ? { ancestors } : {}),
        refresh: false,
      };
    }
    case 'spend_top_up_not_required':
      return {
        ...base,
        title: format(
          t`A level you topped up does not need it. Remove its top-up and approve again.`,
        ),
        refresh: false,
      };
    default: {
      const status = String(refusal.status);
      return {
        ...base,
        title:
          refusal.status === 0
            ? format(t`The approval could not reach the server.`)
            : format(
                t({
                  comment: 'status: the HTTP status code',
                })`The approval failed (HTTP ${status}).`,
              ),
        refresh: false,
      };
    }
  }
}

/** The card's line after an approval. */
export function approvedMessage(response: ApproveBudgetResponse): string {
  const amount = (unit: string, delta: number) => {
    if (unit === 'usd') return `+${formatTopUpDollars(delta)}`;
    const tokens = formatTokens(delta);
    return format(t({ comment: 'tokens: a token count such as 12.5k' })`+${tokens} tokens`);
  };
  const raised = amount(response.unit, response.delta);
  const ancestorParts = (response.ancestors ?? []).map(ancestor => {
    const added = amount(ancestor.unit, ancestor.delta);
    const scope = budgetScopeLabel(ancestor.scope);
    const window = budgetWindowLabel(ancestor.window);
    return format(
      t({
        comment:
          'added: the top-up, such as +$10 or +12.5k tokens; scope: whose budget (Campaign, Organization, ...); window: its window (per-session, daily, ...)',
      })`${added} on ${scope} ${window}`,
    );
  });
  const count = response.resumed.filter(session => session.status !== 'paused_by_budget').length;
  const approver = response.approvedBy;
  if (ancestorParts.length > 0) {
    const ancestors = ancestorParts.join(', ');
    return format(
      tn(
        'Approved {$raised} (and {$ancestors}) by {$approver}; {$count} session resumed.',
        'Approved {$raised} (and {$ancestors}) by {$approver}; {$count} sessions resumed.',
        { count, raised, ancestors, approver },
        {
          comment:
            'raised: the top-up, such as +$10; ancestors: the other levels topped up, such as "+$5 on Campaign per-campaign"; approver: who approved; count: sessions resumed',
        },
      ),
    );
  }
  return format(
    tn(
      'Approved {$raised} by {$approver}; {$count} session resumed.',
      'Approved {$raised} by {$approver}; {$count} sessions resumed.',
      { count, raised, approver },
      {
        comment:
          'raised: the top-up, such as +$10; approver: who approved; count: sessions resumed',
      },
    ),
  );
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

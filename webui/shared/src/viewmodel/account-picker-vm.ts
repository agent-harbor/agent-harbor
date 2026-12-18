/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account picker ViewModel (WPAR-AREQ4 of specs/WebUI-PRD.md; ACCP-AREQ1 and
 * ACCP-AREQ2 of specs/Credentials-Management.md).
 *
 * The web counterpart of the TUI's account picker
 * (`crates/ah-tui/src/view_model/account_picker.rs`), an instance of the
 * picker dialog of specs/TUI-PRD.md (TPK-AREQ1 to TPK-AREQ5): a fuzzy filter
 * at the top, arrows / `j` / `k` / `Enter` / `Esc` and the mouse, disabled
 * items with their reason, and an optional confirm step (TPK-AREQ5): the launch
 * options' Account rows have none, the account popup's Switch Account has one.
 *
 * **What lives here and what does not.** The items, their order, the
 * strategies on offer and every reason an account is disabled are the
 * server's: `GET /api/v1/account-picker` answers them and this module lists
 * them as answered. It holds no strategy list, no ordering and no rule for
 * when an account is limited, denied or current; the only text it words
 * itself is the figures it is handed (`64% left`, `resets in 12m`), as the
 * TUI does.
 *
 * **Architecture Pattern**: a pure ViewModel with no framework dependency.
 * The component feeds it keys and clicks and the endpoint's answer, and
 * renders its rows. State is exposed as data, not presentation.
 */

import type {
  AccountPickerAccount,
  AccountPickerDisabled,
  AccountPickerItems,
  AccountPickerStrategy,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

// =============================================================================
// Choice: what choosing an item means for a launch (ACCP-AREQ2)
// =============================================================================

/**
 * What a launch chose for one agent.
 *
 * - `account`: pins the launch to the account (`agents[].settings.account`).
 * - `strategy`: an Auto entry; it pins nothing. `isDefault` is the endpoint's
 *   own `default` flag of that strategy, so a launch that chose the default
 *   carries nothing, as a launch without a choice does.
 */
export type AccountPickerChoice =
  | { kind: 'account'; account: string }
  | { kind: 'strategy'; strategy: string; isDefault: boolean };

/**
 * The row's text while nothing was chosen (Task-Entry-TUI-PRD.md section
 * 6.3.5: `Auto · balanced` for the default strategy). A launch that chose
 * nothing is the default strategy's launch (ACCP-AREQ2).
 */
export function defaultAccountChoiceLabel(): string {
  return format(
    t({
      comment: 'Automatic account selection with the default "balanced" strategy',
    })`Auto · balanced`,
  );
}

/** The word "Auto" that starts every strategy row, for the filter to match. */
function autoWord(): string {
  return format(t({ ctx: 'automatic account selection' })`Auto`);
}

/** `Auto · <strategy>`: an automatic account selection by the named strategy. */
function autoStrategyLabel(strategy: string): string {
  return format(
    t({
      comment: 'strategy: the name or title of an account-selection strategy (balanced, …)',
    })`Auto · ${strategy}`,
  );
}

/** The separator between the parts of a row ("Auto · balanced"). */
const SEPARATOR = ' · ';

/** The launch setting that pins an agent's launch to an account. */
export const SETTING_ACCOUNT = 'account';

/** The launch setting that names an agent's account-selection strategy. */
export const SETTING_ACCOUNTS_STRATEGY = 'accountsStrategy';

/**
 * The row's value text: `Auto · balanced`, `Auto · <strategy>` or the
 * account's name. `null` (nothing chosen) is the default.
 */
export function accountChoiceLabel(choice: AccountPickerChoice | null | undefined): string {
  if (!choice) return defaultAccountChoiceLabel();
  return choice.kind === 'account' ? choice.account : autoStrategyLabel(choice.strategy);
}

/**
 * The `agents[].settings` entries a choice adds to a launch: `account` for an
 * account, `accountsStrategy` for a strategy other than the default, and
 * nothing for the default or for no choice (ACCP-AREQ2).
 */
export function accountChoiceSettings(
  choice: AccountPickerChoice | null | undefined,
): Record<string, string> {
  if (!choice) return {};
  if (choice.kind === 'account') return { [SETTING_ACCOUNT]: choice.account };
  return choice.isDefault ? {} : { [SETTING_ACCOUNTS_STRATEGY]: choice.strategy };
}

// =============================================================================
// Rows
// =============================================================================

/** The id of an Auto (strategy) row. */
export const strategyRowId = (strategy: string): string => `auto:${strategy}`;

/** The id of an account row. */
export const accountRowId = (account: string): string => `account:${account}`;

/** The id of the row that stands for `choice`. */
export function rowIdOfChoice(choice: AccountPickerChoice): string {
  return choice.kind === 'account' ? accountRowId(choice.account) : strategyRowId(choice.strategy);
}

/** One row of the picker, as the View draws it. */
export interface AccountPickerRow {
  /** `auto:<strategy>` or `account:<name>`. */
  id: string;
  kind: 'strategy' | 'account';
  /** The row's main text (`Auto · Balanced (default)`, an account name). */
  title: string;
  /** The muted parts after the title (plan, headroom, reset, description). */
  details: string[];
  /** The fields the filter matches (TPK-AREQ2). */
  matchFields: string[];
  /** The server's reason this row cannot be chosen; `null` when it can. */
  disabled: Pick<AccountPickerDisabled, 'reason' | 'message'> | null;
  /** What choosing the row means for the launch. */
  choice: AccountPickerChoice;
  /** Character positions of `title` the filter matched (highlighted). */
  matchedIndices: number[];
}

/** `<1m`: a span under a minute, abbreviated (shared with the account popup). */
export function lessThanAMinuteShort(): string {
  return format(t({ comment: 'less than one minute, abbreviated' })`<1m`);
}

/** `12m`: a whole number of minutes (under 60), abbreviated. */
export function minutesShort(minutes: number): string {
  return format(t({ comment: 'minutes: a number of minutes, abbreviated (12m)' })`${minutes}m`);
}

/** `3h`: a whole number of hours (under 24), abbreviated. */
export function hoursShort(hours: number): string {
  return format(t({ comment: 'hours: a number of hours, abbreviated (3h)' })`${hours}h`);
}

/** `2d`: a number of days, already worded as digits, abbreviated. */
export function daysShort(days: string): string {
  return format(t({ comment: 'days: a number of days, abbreviated (2d)' })`${days}d`);
}

/** A span the way the picker says it, in its two coarsest units. */
export function formatSpanMs(remainingMs: number): string {
  const minutes = Math.floor(Math.max(0, remainingMs) / 60_000);
  if (minutes === 0) return lessThanAMinuteShort();
  if (minutes < 60) return minutesShort(minutes);
  if (minutes < 1440) {
    const rest = minutes % 60;
    const hours = Math.floor(minutes / 60);
    return rest === 0
      ? hoursShort(hours)
      : format(
          t({
            comment: 'hours, rest: a span in hours and minutes, abbreviated (1h 5m)',
          })`${hours}h ${rest}m`,
        );
  }
  const hours = Math.floor(minutes / 60) % 24;
  // A string, so a span of 1,000 days or more keeps its English digits ungrouped.
  const days = String(Math.floor(minutes / 1440));
  return hours === 0
    ? daysShort(days)
    : format(
        t({
          comment: 'days, hours: a span in days and hours, abbreviated (2d 3h)',
        })`${days}d ${hours}h`,
      );
}

/** `64% left`, as the endpoint's remaining share states it. */
export function percentLeft(remainingFraction: number): string {
  const percent = percentOf(remainingFraction);
  return format(
    t({
      comment: 'percent: the share of a usage limit still available, 0 to 100',
    })`${percent}% left`,
  );
}

/** The remaining share as a whole percentage, 0 to 100. */
function percentOf(remainingFraction: number): number {
  return Math.round(Math.min(1, Math.max(0, remainingFraction)) * 100);
}

/** What an account with no usage reading shows in place of its headroom. */
export function noReadingLabel(): string {
  return format(t({ comment: 'an account has no usage reading yet' })`no reading`);
}

/** `resets in 12m`: when a usage limit resets. */
export function resetsInLabel(remainingMs: number): string {
  const span = formatSpanMs(remainingMs);
  return format(t({ comment: 'span: a time span such as 12m or 1h 5m' })`resets in ${span}`);
}

function strategyRow(strategy: AccountPickerStrategy): AccountPickerRow {
  return {
    id: strategyRowId(strategy.name),
    kind: 'strategy',
    title: autoStrategyLabel(strategy.title),
    details: [strategy.description],
    matchFields: [autoWord(), strategy.name, strategy.title],
    disabled: null,
    choice: { kind: 'strategy', strategy: strategy.name, isDefault: strategy.default },
    matchedIndices: [],
  };
}

function accountRow(account: AccountPickerAccount, nowMs: number): AccountPickerRow {
  const details: string[] = [];
  if (account.plan) details.push(account.plan);
  if (account.headroom) {
    const window = account.headroom.window;
    const percent = percentOf(account.headroom.remainingFraction);
    details.push(
      format(
        t({
          comment:
            'window: a usage-limit window as the server names it (5h, weekly); percent: the share still available, 0 to 100',
        })`${window} ${percent}% left`,
      ),
    );
    // A limited account's reason already says when it resets.
    if (account.resetsAtMs !== null && account.disabled?.reason !== 'limited') {
      details.push(resetsInLabel(account.resetsAtMs - nowMs));
    }
  } else {
    // Never a guess: an account with no reading says so.
    details.push(noReadingLabel());
  }
  return {
    id: accountRowId(account.account),
    kind: 'account',
    title: account.account,
    details,
    matchFields: account.plan ? [account.account, account.plan] : [account.account],
    disabled: account.disabled
      ? { reason: account.disabled.reason, message: account.disabled.message }
      : null,
    choice: { kind: 'account', account: account.account },
    matchedIndices: [],
  };
}

/**
 * The picker's rows from the endpoint's answer, in the order it answers: the
 * Auto entries (the default first), then every account.
 */
export function accountPickerRows(items: AccountPickerItems, nowMs: number): AccountPickerRow[] {
  return [
    ...items.strategies.map(strategyRow),
    ...items.accounts.map(account => accountRow(account, nowMs)),
  ];
}

// =============================================================================
// Fuzzy filter (TPK-AREQ2)
// =============================================================================

/** How a field matched a filter. */
export interface FieldMatch {
  /** 100 for a substring, else 10 per matched character plus 5 per consecutive one. */
  score: number;
  /** The matched character positions in the field. */
  indices: number[];
}

/**
 * Case-insensitive match of `filter` against one field: a substring, or the
 * filter's characters in order (a subsequence). `null` when neither.
 */
export function matchField(field: string, filter: string): FieldMatch | null {
  if (filter === '') return { score: 0, indices: [] };
  const haystack = field.toLowerCase();
  const needle = filter.toLowerCase();
  const at = haystack.indexOf(needle);
  if (at >= 0) {
    return { score: 100, indices: Array.from({ length: needle.length }, (_, i) => at + i) };
  }
  const indices: number[] = [];
  let from = 0;
  for (const char of needle) {
    const found = haystack.indexOf(char, from);
    if (found < 0) return null;
    indices.push(found);
    from = found + 1;
  }
  let score = indices.length * 10;
  for (let i = 1; i < indices.length; i += 1) {
    if (indices[i] === (indices[i - 1] as number) + 1) score += 5;
  }
  return { score, indices };
}

/**
 * The rows that match `filter`, best first: a substring match before a
 * subsequence match, subsequence matches by their score, equal scores in the
 * rows' own order. An empty filter keeps every row in its order. A row that
 * does not match is hidden; a disabled row still matches.
 */
export function filterRows(rows: AccountPickerRow[], filter: string): AccountPickerRow[] {
  if (filter === '') return rows.map(row => ({ ...row, matchedIndices: [] }));
  const scored: Array<{ row: AccountPickerRow; score: number; order: number }> = [];
  rows.forEach((row, order) => {
    let best = -1;
    for (const field of row.matchFields) {
      const match = matchField(field, filter);
      if (match && match.score > best) best = match.score;
    }
    if (best < 0) return;
    const inTitle = matchField(row.title, filter);
    scored.push({
      row: { ...row, matchedIndices: inTitle ? inTitle.indices : [] },
      score: best,
      order,
    });
  });
  scored.sort((a, b) => b.score - a.score || a.order - b.order);
  return scored.map(entry => entry.row);
}

// =============================================================================
// The ViewModel
// =============================================================================

/** Where the keys go: the filter box or the list (TPK-AREQ3). */
export type AccountPickerFocus = 'filter' | 'list';

/** The picker's load state. */
export type AccountPickerStatus = 'loading' | 'ready' | 'error';

/** A key event, reduced to what the picker reads. */
export interface PickerKeyEvent {
  key: string;
  ctrlKey?: boolean;
  altKey?: boolean;
  metaKey?: boolean;
}

export interface AccountPickerConfig {
  /** The agent whose accounts are listed (the dialog's title names it). */
  agent: string;
  /** Wall clock in Unix ms, for "resets in 12m". Injectable for tests. */
  now?: () => number;
  /** Rows moved by `PageUp` / `PageDown`. */
  pageSize?: number;
  /** The row's present choice: highlighted when the items arrive. */
  current?: AccountPickerChoice | null;
  /** An item was chosen (a disabled one never is). The dialog closes after. */
  onChoose?: (choice: AccountPickerChoice) => void;
  /** The dialog was dismissed without choosing. */
  onClose?: () => void;
  /**
   * The confirm step (TPK-AREQ5): the lines of text it shows for the item that
   * was chosen (the account switch's target and cost). Present: choosing an
   * item does not complete the choice but shows the item's name, these lines
   * and the two actions Confirm and Back; only Confirm calls `onChoose`. It is
   * read each time the confirmation is drawn, so a line that changes while the
   * confirmation shows (`counting...` becoming a figure) is redrawn
   * ({@link AccountPickerVM.refresh}). Absent: choosing completes at once
   * (ACCP-AREQ2).
   */
  confirmLines?: (row: AccountPickerRow) => string[];
}

/** The confirm step as it shows: the chosen row and the text the instance supplies. */
export interface AccountPickerConfirmation {
  row: AccountPickerRow;
  lines: string[];
}

/**
 * The account picker's state: items, filter, highlight, focus, and the confirm
 * step when its instance has one (`confirmLines`): without it choosing
 * completes the choice at once (ACCP-AREQ2).
 */
export class AccountPickerVM {
  private readonly config: AccountPickerConfig;
  private readonly listeners = new Set<() => void>();
  private allRows: AccountPickerRow[] = [];
  private visibleRows: AccountPickerRow[] = [];
  private filterText = '';
  private highlight = 0;
  private focusedPart: AccountPickerFocus = 'filter';
  private loadStatus: AccountPickerStatus = 'loading';
  private loadError: string | null = null;
  private pinnedAccount = false;
  /** The id of the row whose confirm step shows. */
  private confirmingId: string | null = null;

  constructor(config: AccountPickerConfig) {
    this.config = config;
  }

  // -- The confirm step (TPK-AREQ5) -----------------------------------------

  /** Whether the instance has a confirm step. */
  get hasConfirmStep(): boolean {
    return this.config.confirmLines !== undefined;
  }

  /** The confirm step while it shows: the chosen row and its text; `null` otherwise. */
  get confirming(): AccountPickerConfirmation | null {
    if (this.confirmingId === null) return null;
    const row = this.allRows.find(candidate => candidate.id === this.confirmingId);
    if (!row) return null;
    return { row, lines: this.config.confirmLines?.(row) ?? [] };
  }

  /**
   * Completes the choice shown in the confirm step: the only way a choice is
   * reported on an instance with one. Returns whether it was.
   */
  confirm(): boolean {
    const confirmation = this.confirming;
    if (!confirmation) return false;
    this.confirmingId = null;
    this.config.onChoose?.(confirmation.row.choice);
    this.notify();
    return true;
  }

  /**
   * Back: the list again, with the filter and the highlight as they were
   * (neither is touched while the confirmation shows). Returns whether the
   * confirm step was showing.
   */
  back(): boolean {
    if (this.confirmingId === null) return false;
    this.confirmingId = null;
    this.notify();
    return true;
  }

  /** Redraws: a line of the confirm text changed (the cost arrived). */
  refresh(): void {
    this.notify();
  }

  // -- Reading --------------------------------------------------------------

  get agent(): string {
    return this.config.agent;
  }

  get status(): AccountPickerStatus {
    return this.loadStatus;
  }

  /** The failed load's message, shown in place of the list. */
  get error(): string | null {
    return this.loadError;
  }

  get filter(): string {
    return this.filterText;
  }

  get focus(): AccountPickerFocus {
    return this.focusedPart;
  }

  /** The rows the filter leaves, best match first. */
  get rows(): readonly AccountPickerRow[] {
    return this.visibleRows;
  }

  /** Whether the endpoint answered with no item at all. */
  get isEmpty(): boolean {
    return this.loadStatus === 'ready' && this.allRows.length === 0;
  }

  /** Whether items exist but the filter hides them all. */
  get hasNoMatch(): boolean {
    return this.loadStatus === 'ready' && this.allRows.length > 0 && this.visibleRows.length === 0;
  }

  get highlightedIndex(): number {
    return this.highlight;
  }

  get highlightedRow(): AccountPickerRow | undefined {
    return this.visibleRows[this.highlight];
  }

  /**
   * The hint line: the whole reason of a highlighted disabled row, else the
   * highlighted row's own description (TPK-AREQ4).
   */
  get hint(): string {
    const row = this.highlightedRow;
    if (!row) return '';
    if (row.disabled) return row.disabled.message;
    return row.details.join(SEPARATOR);
  }

  // -- Loading --------------------------------------------------------------

  setLoading(): void {
    this.loadStatus = 'loading';
    this.loadError = null;
    this.notify();
  }

  /** The endpoint answered. */
  setItems(items: AccountPickerItems): void {
    // Items that arrive again (the account switch re-reads them after a switch) keep the
    // highlighted row, by id, where it still is; the filter is kept as it is.
    const kept = this.loadStatus === 'ready' ? this.highlightedRow?.id : undefined;
    this.allRows = accountPickerRows(items, (this.config.now ?? Date.now)());
    this.pinnedAccount = items.pinned;
    this.loadStatus = 'ready';
    this.loadError = null;
    this.refilter();
    const wanted = kept ?? (this.config.current ? rowIdOfChoice(this.config.current) : undefined);
    const at = wanted ? this.visibleRows.findIndex(row => row.id === wanted) : -1;
    this.highlight = at >= 0 ? at : 0;
    // A confirmation of a row the new items no longer list is gone with it.
    if (this.confirmingId !== null && !this.allRows.some(row => row.id === this.confirmingId)) {
      this.confirmingId = null;
    }
    this.notify();
  }

  /** The load failed; its message replaces the list. */
  setError(message: string): void {
    this.loadStatus = 'error';
    this.loadError = message;
    this.allRows = [];
    this.visibleRows = [];
    this.highlight = 0;
    this.confirmingId = null;
    this.notify();
  }

  /** Whether the endpoint said the session was launched with a named account. */
  get pinned(): boolean {
    return this.pinnedAccount;
  }

  // -- Filter and focus -----------------------------------------------------

  /** Each typed character refines the list at once; the highlight goes to the best match. */
  setFilter(text: string): void {
    this.filterText = text;
    this.refilter();
    this.highlight = 0;
    this.notify();
  }

  setFocus(part: AccountPickerFocus): void {
    if (this.focusedPart === part) return;
    this.focusedPart = part;
    this.notify();
  }

  // -- Highlight ------------------------------------------------------------

  /** Moves the highlight by `delta` rows, clamped to the list. */
  move(delta: number): void {
    this.setHighlight(this.highlight + delta);
  }

  moveToStart(): void {
    this.setHighlight(0);
  }

  moveToEnd(): void {
    this.setHighlight(this.visibleRows.length - 1);
  }

  /** Highlights the row at `index` (mouse hover and click). */
  setHighlight(index: number): void {
    if (this.visibleRows.length === 0) {
      this.highlight = 0;
    } else {
      this.highlight = Math.min(Math.max(index, 0), this.visibleRows.length - 1);
    }
    this.notify();
  }

  // -- Choosing and closing -------------------------------------------------

  /**
   * Chooses the highlighted row. A disabled row is not chosen (TPK-AREQ4): the
   * dialog stays open and nothing is reported. With a confirm step the row is
   * not chosen yet either: its confirmation shows and nothing is reported until
   * {@link confirm} (TPK-AREQ5). Returns whether a choice was made.
   */
  choose(): boolean {
    if (this.confirmingId !== null) return false;
    const row = this.highlightedRow;
    if (!row || row.disabled) return false;
    if (this.hasConfirmStep) {
      this.confirmingId = row.id;
      this.notify();
      return false;
    }
    this.config.onChoose?.(row.choice);
    return true;
  }

  /** A click on the row `index`: highlight it and choose it, as `Enter` does. */
  click(index: number): boolean {
    // While the confirmation shows the list is not on screen: nothing moves.
    if (this.confirmingId !== null) return false;
    this.setHighlight(index);
    return this.choose();
  }

  /** Dismisses the dialog without choosing. */
  dismiss(): void {
    this.config.onClose?.();
  }

  // -- Keys (TPK-AREQ3, as adapted for the browser in WPAR-AREQ4) -----------

  /**
   * Applies a key. Returns whether the picker took it, so the View can stop
   * the browser's own handling; a key it does not take (a printable character
   * in the filter box) is left to the input.
   *
   * - `ArrowUp` / `ArrowDown`, `PageUp` / `PageDown`: move the highlight in
   *   either focus.
   * - `Home` / `End`: first and last row with the focus on the list; in the
   *   filter box they stay the caret's.
   * - `Tab`: moves focus between the filter box and the list.
   * - `j` / `k`: with the focus on the list, move down and up; in the filter
   *   box they are text.
   * - `/`: with the focus on the list, returns to the filter box.
   * - `Enter`: chooses the highlighted row (not a disabled one).
   * - `Escape`: closes without choosing.
   */
  handleKey(event: PickerKeyEvent): boolean {
    if (event.ctrlKey || event.altKey || event.metaKey) return false;
    // The confirm step (TPK-AREQ5): `Enter` completes the choice, `Esc` is Back (the list as
    // it was), and the other keys are the browser's (Tab moves between Confirm and Back);
    // the list and the filter are not on screen, so nothing else moves or types.
    if (this.confirmingId !== null) {
      if (event.key === 'Enter') return this.confirm();
      if (event.key === 'Escape') return this.back();
      return false;
    }
    const inList = this.focusedPart === 'list';
    const page = this.config.pageSize ?? 8;
    switch (event.key) {
      case 'ArrowDown':
        this.move(1);
        return true;
      case 'ArrowUp':
        this.move(-1);
        return true;
      case 'PageDown':
        this.move(page);
        return true;
      case 'PageUp':
        this.move(-page);
        return true;
      case 'Home':
        if (!inList) return false;
        this.moveToStart();
        return true;
      case 'End':
        if (!inList) return false;
        this.moveToEnd();
        return true;
      case 'Tab':
        this.setFocus(inList ? 'filter' : 'list');
        return true;
      case 'j':
        if (!inList) return false;
        this.move(1);
        return true;
      case 'k':
        if (!inList) return false;
        this.move(-1);
        return true;
      case '/':
        if (!inList) return false;
        this.setFocus('filter');
        return true;
      case 'Enter':
        this.choose();
        return true;
      case 'Escape':
        this.dismiss();
        return true;
      default:
        return false;
    }
  }

  // -- Subscription ---------------------------------------------------------

  /** Calls `listener` after every state change; returns the unsubscribe. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private refilter(): void {
    this.visibleRows = filterRows(this.allRows, this.filterText);
  }

  private notify(): void {
    for (const listener of [...this.listeners]) listener();
  }
}

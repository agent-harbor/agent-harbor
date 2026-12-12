/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * StatusRowChips (WPAR-AREQ1 and WPAR-AREQ2 of specs/WebUI-PRD.md): the cost,
 * spending-rate and `N% ctx` chips of the task details page's info row, and the
 * popup each opens (SVSB-AREQ3 and SVSB-AREQ6 of
 * specs/Session-Viewer-Status-Bar.md, § Popups).
 *
 * A pure renderer of what `status-chips-vm` derived from the server's
 * `SessionUsageSummary`: it words no figure and holds no rule. The chips are the
 * info row's own flex items (they wrap with it and never overlap, TDP-AREQ9), in
 * the status row's order; the cost and the spending-rate chips open the same cost
 * popup. A popup is anchored under the chip that opened it, takes the focus,
 * keeps Tab inside, and closes on `Esc` (the focus returns to the chip) or a
 * click outside.
 *
 * Accessibility: a chip is a `button` with `aria-haspopup="dialog"` and
 * `aria-expanded`; a popup is a labelled `dialog`; **Show real cost** is a
 * native checkbox (Space toggles it); the sparkline is an `img` with a text
 * alternative.
 */

import {
  Index,
  Match,
  Show,
  Switch,
  createEffect,
  createSignal,
  onCleanup,
  onMount,
  untrack,
  type JSX,
} from 'solid-js';
import { Portal } from 'solid-js/web';

import { format, t, tn } from '../../l10n';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '../../lib/popup-position.js';

import type { AccountPickerVM } from '../../viewmodel/account-picker-vm.js';
import type {
  AccountPopupRow,
  CostPopupAccount,
  RunwaySegment,
  SwitchButton,
} from '../../viewmodel/account-popup-vm.js';
import type { BreakdownRow, ContextBreakdownView } from '../../viewmodel/context-breakdown-vm.js';
import type {
  ContextUsagePopup,
  CostPopup,
  PopupRow,
  PopupSection,
  StatusChip,
  StatusChipId,
} from '../../viewmodel/status-chips-vm.js';
import { switchButtonLabel } from '../../viewmodel/account-popup-vm.js';
import { AccountPickerDialog } from '../common/AccountPickerDialog.js';

/**
 * The runway chip and the account popup it opens (WPAR-AREQ3 of specs/WebUI-PRD.md;
 * SVSB-AREQ7 and § Account popup of specs/Session-Viewer-Status-Bar.md), as
 * `account-popup-vm` derived them from what the server served. A pure renderer: it
 * words and decides nothing.
 */
export interface AccountChipProps {
  /** The chip (`⟳ 1h40m`); `null` hides it, and with it the popup. */
  segment: RunwaySegment | null;
  /** The popup's rows below the button and its notes. */
  rows: AccountPopupRow[];
  /** The Switch Account button; `null` offers none (the account is not listed yet). */
  button: SwitchButton | null;
  /** What became of the operator's switch, in words (under the button). */
  notes: string[];
  /** The account popup opened: the page reads the limits and the alternates again. */
  onOpen: () => void;
  /** Switch Account was pressed: the page opens the picker with the confirm step. */
  onSwitch: () => void;
  /** The open Switch Account picker, drawn over the popup; `null` when none is open. */
  picker: AccountPickerVM | null;
  /**
   * The cost popup's `Account` and `Limits` rows (SVSB-AREQ17, WPAR-AREQ1); `null` or absent
   * draws none (no request has named the account yet).
   */
  costRows?: CostPopupAccount | null | undefined;
}

export interface StatusRowChipsProps {
  /** The runway chip and the account popup (WPAR-AREQ3); absent: neither. */
  account?: AccountChipProps | undefined;
  /** The chips to show, in the status row's order; none hides everything. */
  chips: StatusChip[];
  /** The cost popup's content; `null` when there is none to show. */
  costPopup: CostPopup | null;
  /** The context popup's usage rows; `null` when there is none to show. */
  contextPopup: ContextUsagePopup | null;
  /**
   * The endpoint's rows of the context popup (`context-breakdown-vm`): files with their line
   * ranges, parts, largest results and cache; `null` shows none.
   */
  contextBreakdown?: ContextBreakdownView | null | undefined;
  /** The context popup opened: the page asks the breakdown endpoint (and only then). */
  onContextOpen?: (() => void) | undefined;
  /** Refresh was pressed: the page asks the breakdown endpoint again. */
  onContextRefresh?: (() => void) | undefined;
  /** One second passed while a time left counts down: the page re-renders the rows. It asks nothing. */
  onContextTick?: (() => void) | undefined;
  /** The **Show real cost** checkbox changed. */
  onShowRealCostChange: (value: boolean) => void;
  /** Words for a refused write of the choice. */
  preferenceError?: string | null | undefined;
  /**
   * Draw only the spend chips (cost and rate, which open the cost popup) or
   * only the context chip, where a page splits them (the instructions card's
   * bottom row: the spend at its left, the context at its right). Absent: all.
   */
  only?: 'spend' | 'context';
  /**
   * More of the cost popup, after its figures: the instructions card puts the
   * choice of agents there (the operator, 2026-11-19: "The choice of agents is
   * nested inside the popup menu for the money spend"). With it, a spend chip
   * shows even before the session has a usage source (`$ —`).
   */
  costPopupExtra?: JSX.Element;
  /**
   * One rounded chip of segments (the instructions card's centre group, the
   * operator 2026-11-19: "[model | $spent ◔]"): `leading` (the model's
   * button), then the spend and its rate apart, as the TUI's session viewer
   * shows them (`$12.34` and `$4.20/h`), and the context as a small pie whose
   * figure is its tooltip. Absent: separate chips.
   */
  grouped?: { leading?: JSX.Element };
  /** A popup open from the start (a story's). */
  initialOpen?: 'cost' | 'context' | 'account';
}

type PopupKind = 'cost' | 'context' | 'account';

/** The chips of the row: the usage summary's three and the runway (WPAR-AREQ3). */
type ChipId = StatusChipId | 'runway';

/** A chip of the row; the runway chip carries its tone. */
type RowChip = Omit<StatusChip, 'id'> & { id: ChipId; tone?: RunwaySegment['tone'] };

/** What a chip opens: the cost and the rate chips open the cost popup, the runway chip the account popup. */
const POPUP_OF_CHIP: Record<ChipId, PopupKind> = {
  cost: 'cost',
  rate: 'cost',
  runway: 'account',
  context: 'context',
};

/** A popup's accessible name. */
function popupLabel(kind: PopupKind): string {
  switch (kind) {
    case 'cost':
      return format(t`Session cost`);
    case 'context':
      return format(t`Context usage`);
    case 'account':
      return accountLabel();
  }
}

/** The account popup's name and the cost popup's `Account` row. */
const accountLabel = () => format(t({ ctx: 'a subscription account' })`Account`);

/** An empty section of a popup. */
const noneLabel = () => format(t({ ctx: 'an empty list' })`None`);

/** The cost popup's account button: the account, then what the button opens. */
function accountButtonLabel(account: string): string {
  return format(
    t({
      comment: 'account: the subscription account name, often an email address',
    })`Account ${account}. Open the account popup`,
  );
}

/** The sparkline's text alternative: how many minutes it draws. */
function sparklineLabel(count: number): string {
  return format(
    tn(
      'Spending rate of each minute of the session, {$count} minute',
      'Spending rate of each minute of the session, {$count} minutes',
      { count },
    ),
  );
}

/** The runway chip's accessible name: the time left before the account rotates. */
function runwayLabel(time: string): string {
  return format(
    t({
      comment: 'time: the time left before the account rotates, such as 1h40m',
    })`Runway to rotation: ${time}. Open the account popup`,
  );
}

/** The tone of the runway chip: the warning color under 30 minutes, the error color while limited. */
const TONE_CLASS: Record<RunwaySegment['tone'], string> = {
  normal: '',
  warning: 'text-status-warning-text',
  error: 'text-status-error-text',
};

const CHIP_CLASS =
  'inline-flex min-w-0 flex-shrink-0 items-center gap-1 rounded-full border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-xs text-secondary transition-colors hover:border-brand-primary/50 hover:text-heading focus:outline-none focus-ring';

/** The popup's width (POP-7). */
const POPUP_WIDTH_PX = 352;

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** The sparkline's polyline points in a `width` x `height` box; a flat history is a flat line. */
export function sparklinePoints(history: readonly number[], width: number, height: number): string {
  if (history.length === 0) return '';
  const top = Math.max(...history, 0);
  const step = history.length > 1 ? width / (history.length - 1) : 0;
  return history
    .map((value, index) => {
      const x = history.length > 1 ? index * step : width / 2;
      const y = top > 0 ? height - (value / top) * height : height;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(' ');
}

function Rows(props: { rows: PopupRow[]; testId?: string }) {
  return (
    <dl class="grid grid-cols-[1fr_auto] gap-x-3 gap-y-0.5" data-testid={props.testId}>
      <Index each={props.rows}>
        {row => (
          <>
            <dt class="min-w-0 truncate text-secondary" title={row().title}>
              {row().label}
            </dt>
            <dd class="text-end tabular-nums text-heading">{row().value}</dd>
          </>
        )}
      </Index>
    </dl>
  );
}

function Section(props: { section: PopupSection; testId: string }) {
  return (
    <section data-testid={props.testId}>
      <h3 class="popup-section-label px-0 pb-1 mt-2" title={props.section.title}>
        {props.section.heading}
      </h3>
      <Show
        when={props.section.rows.length > 0}
        fallback={<p class="text-muted">{props.section.emptyNote ?? noneLabel()}</p>}
      >
        <Rows rows={props.section.rows} />
      </Show>
    </section>
  );
}

/**
 * The cost popup's account rows (SVSB-AREQ17): the account in use with its plan, then its
 * 5-hour and weekly limits with their resets, the value in the error color while a window is
 * limited. The windows wrap between them, never inside one. With `onOpenAccount` the account
 * is a button that opens the account popup in the cost popup's place.
 */
function CostPopupAccountRows(props: {
  account: CostPopupAccount;
  onOpenAccount?: (() => void) | undefined;
}) {
  return (
    <dl class="mt-1 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5" data-testid="cost-popup-account">
      <dt class="text-secondary">{accountLabel()}</dt>
      <dd class="min-w-0 text-end text-heading">
        <Show
          when={props.onOpenAccount}
          fallback={<span data-testid="cost-popup-account-name">{props.account.account}</span>}
        >
          {open => (
            <button
              type="button"
              class="max-w-full truncate text-end hover:underline focus-visible:underline"
              data-testid="cost-popup-account-name"
              aria-label={accountButtonLabel(props.account.account)}
              onClick={() => open()()}
            >
              {props.account.account}
            </button>
          )}
        </Show>
      </dd>
      <Show when={props.account.limits}>
        {limits => (
          <>
            <dt class="text-secondary">{format(t({ ctx: 'usage limits' })`Limits`)}</dt>
            <dd
              class={`text-end tabular-nums ${limits().limited ? 'text-status-error' : 'text-heading'}`}
              data-testid="cost-popup-limits"
              data-limited={limits().limited ? 'true' : 'false'}
            >
              <Index each={limits().parts}>
                {(part, index) => (
                  <span class="inline-block whitespace-nowrap">
                    {index > 0 ? '\u00a0· ' : ''}
                    {part()}
                  </span>
                )}
              </Index>
            </dd>
          </>
        )}
      </Show>
    </dl>
  );
}

function CostPopupBody(props: {
  popup: CostPopup;
  onShowRealCostChange: (value: boolean) => void;
  preferenceError?: string | null | undefined;
  account?: JSX.Element | undefined;
}) {
  return (
    <>
      {/* The checkbox is the popup's first row, so it stays reachable on a short screen. */}
      <label class="flex items-center gap-2 text-heading">
        <input
          type="checkbox"
          data-testid="show-real-cost-checkbox"
          checked={props.popup.showRealCost}
          onChange={event => props.onShowRealCostChange(event.currentTarget.checked)}
        />
        <span>{format(t`Show real cost`)}</span>
      </label>
      <Show when={props.preferenceError}>
        <p role="alert" class="text-status-error" data-testid="show-real-cost-error">
          {props.preferenceError}
        </p>
      </Show>
      {/* The account in use, its limits and their resets, right below the checkbox (SVSB-AREQ17). */}
      {props.account}

      <Index each={props.popup.figures}>
        {figure => (
          <div class="mt-2" data-testid={`cost-popup-figure-${figure().figure}`}>
            <div class="flex items-baseline justify-between gap-3">
              <span class="text-secondary" title={figure().title}>
                {figure().name}
              </span>
              <span class="tabular-nums text-heading">{figure().text}</span>
            </div>
            <Index each={figure().basis}>
              {line => <p class="popup-item-meta ps-3">{line()}</p>}
            </Index>
          </div>
        )}
      </Index>

      <Show when={props.popup.savings}>
        {savings => (
          <div class="mt-2" data-testid="cost-popup-savings">
            <Rows rows={[savings()]} />
          </div>
        )}
      </Show>

      <Show when={props.popup.lineage}>
        {lineage => (
          <div class="mt-2" data-testid="cost-popup-lineage">
            <Rows rows={[lineage()]} />
            <Show when={props.popup.lineageNote}>
              <p class="popup-item-meta ps-3">{props.popup.lineageNote}</p>
            </Show>
          </div>
        )}
      </Show>

      <section class="mt-2" data-testid="cost-popup-rate">
        <h3 class="popup-section-label px-0 pb-1">{props.popup.rate.heading}</h3>
        <Rows rows={props.popup.rate.rows} />
        <svg
          role="img"
          aria-label={sparklineLabel(props.popup.rate.history.length)}
          data-testid="cost-popup-sparkline"
          data-bucket-count={props.popup.rate.history.length}
          viewBox="0 0 200 24"
          class="mt-1 h-6 w-full text-brand-primary"
          preserveAspectRatio="none"
        >
          <polyline
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            points={sparklinePoints(props.popup.rate.history, 200, 22)}
            transform="translate(0 1)"
          />
        </svg>
      </section>

      <Index each={props.popup.breakdowns}>
        {(section, index) => (
          <Section section={section()} testId={`cost-popup-breakdown-${index}`} />
        )}
      </Index>

      <Show when={props.popup.notes.length > 0}>
        <div class="popup-item-meta mt-2" data-testid="cost-popup-notes">
          <Index each={props.popup.notes}>{note => <p>{note()}</p>}</Index>
        </div>
      </Show>
    </>
  );
}

/** A list of breakdown rows: the label may be long (a path), so it wraps rather than truncates. */
function BreakdownRows(props: { rows: BreakdownRow[]; testId: string }) {
  return (
    <dl class="grid grid-cols-[1fr_auto] gap-x-3 gap-y-0.5" data-testid={props.testId}>
      <Index each={props.rows}>
        {row => (
          <>
            <dt class="min-w-0 break-all text-secondary" classList={{ 'ps-3': row().indent }}>
              {row().label}
            </dt>
            <dd class="text-end tabular-nums text-heading">{row().value}</dd>
          </>
        )}
      </Index>
    </dl>
  );
}

function BreakdownHeading(props: { children: string }) {
  return <h3 class="popup-section-label px-0 pb-1 mt-2">{props.children}</h3>;
}

/**
 * The endpoint's rows (SVSB § Context breakdown): `counting...` while the usage rows are
 * already drawn, then the files with their line ranges first, the parts, the largest results
 * and the cache; each refusal in words in place of the rows. Refresh asks again.
 */
function BreakdownBody(props: {
  view: ContextBreakdownView;
  onRefresh?: (() => void) | undefined;
}) {
  return (
    <div data-testid="context-breakdown" data-status={props.view.status}>
      <BreakdownHeading>{format(t`Files in context`)}</BreakdownHeading>
      <Show when={props.view.loadingNote}>
        <p class="text-muted" role="status" data-testid="context-breakdown-loading">
          {props.view.loadingNote}
        </p>
      </Show>
      <Show when={props.view.errorWords}>
        <p class="text-status-error" role="alert" data-testid="context-breakdown-error">
          {props.view.errorWords}
        </p>
      </Show>
      <Show when={props.view.staleNote}>
        <p class="text-muted" role="status" data-testid="context-breakdown-stale">
          {props.view.staleNote}
        </p>
      </Show>
      <Show when={props.view.status === 'ready'}>
        <Show
          when={props.view.files.length > 0}
          fallback={<p class="text-muted">{props.view.filesNote}</p>}
        >
          <BreakdownRows rows={props.view.files} testId="context-breakdown-files" />
        </Show>
        <Show when={props.view.filesOmitted}>
          {omitted => <BreakdownRows rows={[omitted()]} testId="context-breakdown-omitted" />}
        </Show>
        <BreakdownHeading>{format(t`Prompt parts`)}</BreakdownHeading>
        <BreakdownRows rows={props.view.parts} testId="context-breakdown-parts" />
        <Show when={props.view.largest.length > 0}>
          <BreakdownHeading>{format(t`Largest results`)}</BreakdownHeading>
          <BreakdownRows rows={props.view.largest} testId="context-breakdown-largest" />
        </Show>
        <BreakdownHeading>{format(t({ ctx: 'prompt cache' })`Cache`)}</BreakdownHeading>
        <BreakdownRows rows={props.view.cache} testId="context-breakdown-cache" />
        <Show when={props.view.footnote}>
          <p class="popup-item-meta mt-1" data-testid="context-breakdown-footnote">
            {props.view.footnote}
          </p>
        </Show>
      </Show>
      <Show when={props.onRefresh && props.view.status !== 'idle'}>
        <button
          type="button"
          class="btn btn-secondary btn-sm mt-2"
          data-testid="context-breakdown-refresh"
          disabled={!props.view.canRefresh}
          onClick={() => props.onRefresh?.()}
        >
          {format(t({ ctx: 'verb' })`Refresh`)}
        </button>
      </Show>
    </div>
  );
}

function ContextPopupBody(props: {
  popup: ContextUsagePopup;
  breakdown?: ContextBreakdownView | null | undefined;
  onRefresh?: (() => void) | undefined;
}) {
  return (
    <>
      <Show
        when={props.popup.occupancy}
        fallback={<p class="text-muted">{format(t`No main-conversation request yet`)}</p>}
      >
        <dl class="grid grid-cols-[1fr_auto] gap-x-3 gap-y-0.5" data-testid="context-popup-usage">
          <dt class="text-secondary">{format(t({ ctx: 'context window' })`Occupancy`)}</dt>
          <dd class="text-end tabular-nums text-heading" data-testid="context-popup-occupancy">
            {props.popup.occupancy}
          </dd>
          <dt class="text-secondary">{format(t({ ctx: 'AI model' })`Model`)}</dt>
          <dd
            class="text-end tabular-nums text-heading"
            title={props.popup.modelId ?? undefined}
            data-testid="context-popup-model"
          >
            {props.popup.model}
          </dd>
          <Index each={props.popup.tokens}>
            {row => (
              <>
                <dt class="text-secondary">{row().label}</dt>
                <dd class="text-end tabular-nums text-heading">{row().value}</dd>
              </>
            )}
          </Index>
        </dl>
      </Show>
      {/* The endpoint's rows: below the usage rows, which never wait for them. */}
      <Show when={props.breakdown && props.breakdown.status !== 'idle' ? props.breakdown : null}>
        {view => <BreakdownBody view={view()} onRefresh={props.onRefresh} />}
      </Show>
      <section data-testid="context-popup-compactions">
        <h3 class="popup-section-label px-0 pb-1 mt-2">{format(t`Compactions`)}</h3>
        <Show
          when={props.popup.compactions.length > 0}
          fallback={<p class="text-muted">{noneLabel()}</p>}
        >
          <Rows rows={props.popup.compactions} />
        </Show>
      </section>
      <Show when={props.popup.notes.length > 0}>
        <div class="popup-item-meta mt-2" data-testid="context-popup-notes">
          <Index each={props.popup.notes}>{note => <p>{note()}</p>}</Index>
        </div>
      </Show>
    </>
  );
}

/**
 * The account popup's body (SVSB § Account popup): the Switch Account button first, so it is
 * in view when the popup opens, then the notes of the operator's switch, then the active
 * account, its windows and the alternates. A pinned session's button is `aria-disabled`
 * (it stays focusable, so its reason is read) and does nothing.
 */
function AccountPopupBody(props: { account: AccountChipProps; reasonId: string }) {
  return (
    <>
      <Show when={props.account.button}>
        {button => (
          <div class="mb-2 flex items-baseline gap-3" data-testid="account-switch-row">
            <button
              type="button"
              data-testid="account-switch-button"
              aria-disabled={button().state === 'disabled' ? 'true' : undefined}
              aria-describedby={button().state === 'disabled' ? props.reasonId : undefined}
              class="rounded border px-2 py-0.5 focus:outline-none focus-ring"
              classList={{
                'border-brand-primary/60 text-heading hover:bg-surface-hover':
                  button().state === 'enabled',
                'cursor-not-allowed border-bdr-subtle text-muted': button().state === 'disabled',
              }}
              onClick={() => {
                if (button().state === 'enabled') props.account.onSwitch();
              }}
            >
              {switchButtonLabel()}
            </button>
            <Show when={button().state === 'disabled' ? button() : null}>
              {disabled => (
                <span id={props.reasonId} class="text-muted" data-testid="account-switch-reason">
                  {(disabled() as { reason: string }).reason}
                </span>
              )}
            </Show>
          </div>
        )}
      </Show>
      <Show when={props.account.notes.length > 0}>
        <div class="mb-2 text-muted" role="status" data-testid="account-switch-notes">
          <Index each={props.account.notes}>{note => <p>{note()}</p>}</Index>
        </div>
      </Show>
      <div data-testid="account-popup-rows">
        <Index each={props.account.rows}>
          {row => (
            // Read through accessors: an `Index` slot is reused when the row at its place changes.
            <Switch>
              <Match when={row().kind === 'heading'}>
                <h3
                  class="popup-section-label px-0 pb-1 mt-2 first:mt-0"
                  data-testid="account-popup-heading"
                >
                  {(row() as { text: string }).text}
                </h3>
              </Match>
              <Match when={row().kind === 'note'}>
                <p class="text-muted" data-testid="account-popup-note">
                  {(row() as { text: string }).text}
                </p>
              </Match>
              <Match when={row().kind === 'figure'}>
                <div
                  class="flex items-baseline justify-between gap-3"
                  data-testid="account-popup-figure"
                  data-label={(row() as { label: string }).label}
                >
                  <span class="min-w-0 truncate text-secondary">
                    {(row() as { label: string }).label}
                  </span>
                  <span class="tabular-nums text-heading">
                    {(row() as { value: string }).value}
                  </span>
                </div>
              </Match>
            </Switch>
          )}
        </Index>
      </div>
    </>
  );
}

let instanceCounter = 0;

/**
 * The spend chip shown before a usage source exists, when the cost popup has
 * more to offer. Its name is a getter, formatted in the current locale.
 */
const NO_SPEND_CHIP: StatusChip = {
  id: 'cost',
  text: '$ —',
  get ariaLabel() {
    return format(t`Session cost: none yet. Open the cost popup and the choice of agents`);
  },
};

/** The context chip's pie: the part used as an arc, the figure in its tooltip. */
function ContextPie(props: { fraction: number }) {
  const r = 5.5;
  const circumference = 2 * Math.PI * r;
  const tone = () =>
    props.fraction >= 0.9
      ? 'text-status-error'
      : props.fraction >= 0.7
        ? 'text-status-warning'
        : 'text-brand';
  return (
    <svg
      class={`h-3.5 w-3.5 -rotate-90 ${tone()}`}
      viewBox="0 0 14 14"
      aria-hidden="true"
      data-testid="context-pie"
      data-fraction={props.fraction.toFixed(2)}
    >
      <circle cx="7" cy="7" r={r} fill="none" stroke="var(--ring-track)" stroke-width="2" />
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-dasharray={`${(props.fraction * circumference).toFixed(2)} ${circumference.toFixed(2)}`}
      />
    </svg>
  );
}

/** `base` in the color of `tone` in place of the text color, for the runway chip. */
function withTone(base: string, tone: RunwaySegment['tone'] | undefined): string {
  return tone && tone !== 'normal' ? base.replace('text-secondary', TONE_CLASS[tone]) : base;
}

const SEGMENT_CLASS =
  'inline-flex h-full items-center gap-1 px-2 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading focus:outline-none focus-ring focus-visible:ring-inset ';

export function StatusRowChips(props: StatusRowChipsProps) {
  const id = `status-row-${++instanceCounter}`;
  /**
   * The runway chip (WPAR-AREQ3), when the page serves one: in the status row's order, after the
   * spend chips and before the context chip, and only where all the chips are drawn.
   */
  const runwayChip = (): RowChip | null => {
    const segment = props.account?.segment;
    if (!segment || props.only !== undefined) return null;
    return {
      id: 'runway',
      text: segment.text,
      tone: segment.tone,
      ariaLabel: runwayLabel(segment.text.replace('⟳', '').trim()),
    };
  };
  const chips = (): RowChip[] => {
    const shown: RowChip[] = props.chips.filter(chip =>
      props.only === 'spend'
        ? POPUP_OF_CHIP[chip.id] === 'cost'
        : props.only === 'context'
          ? POPUP_OF_CHIP[chip.id] === 'context'
          : true,
    );
    const spend = props.only !== 'context';
    const withSpend =
      spend && props.costPopupExtra && !shown.some(chip => chip.id === 'cost')
        ? [NO_SPEND_CHIP, ...shown]
        : shown;
    const runway = runwayChip();
    if (!runway) return withSpend;
    const at = withSpend.findIndex(chip => chip.id === 'context');
    return at < 0
      ? [...withSpend, runway]
      : [...withSpend.slice(0, at), runway, ...withSpend.slice(at)];
  };
  const popupId = (kind: PopupKind) => `${id}-${kind}-popup`;

  const [open, setOpen] = createSignal<{ kind: PopupKind; chip: ChipId } | null>(null);
  // A story's popup opens once its chip is in the document.
  let initialDone = false;
  onMount(() =>
    createEffect(() => {
      const initial = props.initialOpen;
      if (initialDone || !initial) return;
      const chip = chips().find(c => POPUP_OF_CHIP[c.id] === initial);
      if (!chip) return;
      initialDone = true;
      queueMicrotask(() => setOpen({ kind: initial, chip: chip.id }));
    }),
  );
  const [position, setPosition] = createSignal<AnchoredPopupPosition>({
    top: 0,
    left: 0,
    width: POPUP_WIDTH_PX,
    maxHeight: 0,
  });
  const chipRefs = new Map<ChipId, HTMLButtonElement>();
  let popupRef: HTMLDivElement | undefined;

  const anchor = () => {
    const current = open();
    return current ? chipRefs.get(current.chip) : undefined;
  };

  const close = (returnFocus: boolean) => {
    const chip = anchor();
    setOpen(null);
    if (returnFocus) chip?.focus();
  };

  // A popup whose content went away (the usage source left) closes with it.
  createEffect(() => {
    const current = open();
    if (!current) return;
    const content =
      current.kind === 'cost'
        ? (props.costPopup ?? props.costPopupExtra ?? props.account?.costRows)
        : current.kind === 'account'
          ? // Opened from the cost popup's Account row, it needs no runway chip.
            current.chip === 'runway'
            ? props.account?.segment
            : props.account
          : props.contextPopup;
    if (!content || chips().length === 0) setOpen(null);
  });

  // While a popup is open: it takes the focus, Esc and an outside click close it, and the
  // viewport's changes move it with its chip.
  createEffect(() => {
    if (!open() || typeof document === 'undefined') return;
    const place = () => {
      const chip = anchor();
      if (chip) setPosition(anchoredPopupPosition(chip, POPUP_WIDTH_PX));
    };
    const stopFollowing = followAnchor(anchor, place);
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (popupRef?.contains(target) || anchor()?.contains(target))) return;
      // The Switch Account picker is a modal, drawn on the body (Modal's portal), so
      // its backdrop is not inside the popup's element: a click in it is not outside.
      if (props.account?.picker && target instanceof Element) {
        if (target.closest('[data-testid="account-picker-backdrop"]')) return;
      }
      close(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      // While the Switch Account picker is open over the popup it takes every key: its own
      // handler makes Esc Back and then closes it, and the popup stays open under it.
      if (event.key === 'Escape' && !props.account?.picker) {
        event.preventDefault();
        event.stopPropagation();
        close(true);
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('keydown', onKeyDown, true);
    // The popup is in the document once this effect has run; focus its first
    // control. The cost popup's first control is a setting (Show real cost),
    // not its action: the popup itself takes the focus, so it does not open
    // with a ring on the checkbox; Tab reaches the checkbox first.
    const kind = open()?.kind;
    queueMicrotask(() => {
      // A popup closed (or re-rendered) meanwhile is not focused.
      if (!popupRef?.isConnected) return;
      const first = kind === 'cost' ? null : popupRef.querySelector<HTMLElement>(FOCUSABLE);
      (first ?? popupRef).focus();
    });
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown, true);
      stopFollowing();
    });
  });

  // The context popup asks the breakdown endpoint when it opens, and at no other time.
  createEffect(() => {
    if (open()?.kind === 'context') untrack(() => props.onContextOpen?.());
  });

  // The account popup asks the hub again for the account's limits and the alternates when it
  // opens (SVSB § Account popup), and at no other time.
  createEffect(() => {
    if (open()?.kind === 'account') untrack(() => props.account?.onOpen());
  });

  // A time left counts down once a second while the popup shows one; this asks nothing.
  createEffect(() => {
    if (open()?.kind !== 'context' || !props.contextBreakdown?.ticking) return;
    const timer = setInterval(() => props.onContextTick?.(), 1000);
    onCleanup(() => clearInterval(timer));
  });

  // Tab and Shift+Tab stay inside the popup.
  const trapTab = (event: KeyboardEvent) => {
    if (event.key !== 'Tab' || !popupRef) return;
    const focusable = [...popupRef.querySelectorAll<HTMLElement>(FOCUSABLE)];
    if (focusable.length === 0) {
      event.preventDefault();
      popupRef.focus();
      return;
    }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const active = document.activeElement;
    if (event.shiftKey && (active === first || active === popupRef)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  };

  /**
   * The cost popup's account rows; a click on `Account` opens the account popup in the cost
   * popup's place, at the same chip (one popup is open at a time, SVSB-AREQ11).
   */
  const costAccountRows = () => {
    const account = props.account;
    const rows = account?.costRows;
    if (!rows) return undefined;
    return (
      <CostPopupAccountRows
        account={rows}
        onOpenAccount={() => {
          const current = open();
          if (current) setOpen({ kind: 'account', chip: current.chip });
        }}
      />
    );
  };

  const toggle = (chip: RowChip) => {
    const current = open();
    if (current?.chip === chip.id) {
      close(true);
      return;
    }
    setOpen({ kind: POPUP_OF_CHIP[chip.id], chip: chip.id });
  };

  const items = () => (
    <Index each={chips()}>
      {chip => (
        <>
          <button
            type="button"
            // The chips shown change as the row's data arrives (the runway chip joins late), and an
            // `Index` slot is reused for another chip then: the anchor of a popup follows the id.
            ref={element =>
              createEffect(() => {
                const chipId = chip().id;
                chipRefs.set(chipId, element);
                onCleanup(() => {
                  if (chipRefs.get(chipId) === element) chipRefs.delete(chipId);
                });
              })
            }
            class={withTone(
              props.grouped
                ? // In the instructions card the rate gives up its room before
                  // the whole group does (a container query on the card).
                  chip().id === 'rate'
                  ? SEGMENT_CLASS.replace('inline-flex', 'hidden @min-[600px]:inline-flex')
                  : SEGMENT_CLASS
                : CHIP_CLASS,
              chip().tone,
            )}
            data-testid={`status-chip-${chip().id}`}
            data-tone={chip().tone}
            aria-label={chip().ariaLabel}
            title={props.grouped && chip().id === 'context' ? chip().text : chip().title}
            aria-haspopup="dialog"
            aria-expanded={open()?.chip === chip().id}
            aria-controls={open()?.chip === chip().id ? popupId(open()!.kind) : undefined}
            onClick={() => toggle(chip())}
          >
            <Show when={props.grouped && chip().id === 'context'} fallback={chip().text}>
              <ContextPie fraction={chip().fraction ?? 0} />
            </Show>
          </button>
          <Show when={open()?.chip === chip().id ? open() : null} keyed>
            {current => (
              // Portalled: the instruction card is a size container, which
              // would offset a fixed popup from its chip (and clip it).
              <Portal>
                <div
                  ref={element => (popupRef = element)}
                  id={popupId(current.kind)}
                  role="dialog"
                  aria-modal="true"
                  aria-label={popupLabel(current.kind)}
                  tabindex="-1"
                  data-testid={`${current.kind}-popup`}
                  class="popup-surface fixed z-50 max-h-[70vh] overflow-y-auto p-3 text-[13px] focus:outline-none"
                  style={anchoredPopupStyle(position())}
                  onKeyDown={trapTab}
                >
                  {/* Not keyed: a new frame updates the rows in place, so the focus and the
                    scroll position of an open popup survive it. */}
                  <Show when={current.kind === 'cost' && props.costPopup}>
                    <CostPopupBody
                      popup={props.costPopup!}
                      onShowRealCostChange={props.onShowRealCostChange}
                      preferenceError={props.preferenceError}
                      account={costAccountRows()}
                    />
                  </Show>
                  <Show when={current.kind === 'cost' && !props.costPopup}>
                    {costAccountRows()}
                  </Show>
                  <Show when={current.kind === 'cost' && props.costPopupExtra}>
                    <div class={props.costPopup ? 'mt-2' : ''} data-testid="cost-popup-extra">
                      {props.costPopupExtra}
                    </div>
                  </Show>
                  <Show when={current.kind === 'context' && props.contextPopup}>
                    <ContextPopupBody
                      popup={props.contextPopup!}
                      breakdown={props.contextBreakdown}
                      onRefresh={props.onContextRefresh}
                    />
                  </Show>
                  <Show when={current.kind === 'account' && props.account}>
                    <AccountPopupBody account={props.account!} reasonId={`${id}-account-reason`} />
                    {/* Inside the popup, so a click or a key in the picker is not outside it. */}
                    <Show when={props.account?.picker}>
                      {picker => <AccountPickerDialog vm={picker()} />}
                    </Show>
                  </Show>
                </div>
              </Portal>
            )}
          </Show>
        </>
      )}
    </Index>
  );
  return (
    <Show when={props.grouped} fallback={items()}>
      {grouped => (
        <div
          // It shrinks (the model name truncates) rather than run under the
          // composer's buttons on a narrow card (CARD-10, CARD-14); its edge is
          // the controls' boundary, >= 3:1 (CARD-11).
          class="inline-flex h-6 min-w-0 shrink items-stretch divide-x divide-bdr-subtle overflow-hidden rounded-full border border-bdr-interactive bg-surface-hover/60"
          data-testid="usage-chip-group"
        >
          <Show when={grouped().leading}>{grouped().leading}</Show>
          <div class="inline-flex flex-none items-stretch">{items()}</div>
        </div>
      )}
    </Show>
  );
}

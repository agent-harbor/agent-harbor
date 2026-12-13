/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeatureCatalog — the Feature Catalog renderer (specs/Feature-Catalog-WebUI.md,
 * specs/Specialized-Spec-Renderers.md § Feature catalog). One implementation for
 * every place a catalog shows: the right sidebar's Specs tab (narrow, widened
 * or maximized) and any page that embeds it.
 *
 * Three views over the same features — List (priority groups in dependency
 * order), Graph (the dependency DAG, layered) and Milestones (the plan
 * mapping, with its ordering problems) — and one detail panel: inline under
 * the selected row when narrow, a column beside the view when wide. What the
 * session changed is marked on every row and node and itemised in the
 * detail; "Changes only" narrows to it. A priority (badge drag, arrow keys or
 * the picker) and a status (the detail's menu) are written when set, as UI
 * actions, each with its state on its row (specs/UI-Actions-On-Session-Files.md
 * UIA-AREQ10); comments are staged and sent to the Manager as one turn.
 */

import {
  createEffect,
  createMemo,
  createSignal,
  For,
  Match,
  on,
  onCleanup,
  onMount,
  Show,
  Switch,
  type JSX,
} from 'solid-js';
import { STATUS_DOT_CLASS, statusTone } from '../common/status-tone.js';
import { CommentComposer, type CommentDestination } from '../common/CommentComposer.js';
import {
  catalogProblems,
  changeSummaryText,
  computeFeatureCatalogStats,
  dependentsOf,
  downstreamOf,
  featureMatches,
  layoutGraph,
  milestoneGroups,
  priorityBand,
  priorityGroups,
  priorityNumber,
  priorityScale,
  PRIORITY_BAND_LABEL,
  stepPriority,
  summarizeChanges,
  upstreamOf,
  featureEditKey,
  withFieldEdits,
  FEATURE_STATUSES,
  type CatalogProblem,
  type FeatureEditField,
  type FeatureFieldEdit,
  type FeatureChange,
  type FeatureComment,
  type FeatureEntry,
  type FeatureField,
  type FeaturePriority,
  type FieldChange,
  type PriorityPrecision,
} from '../../viewmodel/feature-catalog-vm.js';
import { format, t, tn, verbatim } from '../../l10n';

// =============================================================================
// Props
// =============================================================================

export type FeatureCatalogView = 'list' | 'graph' | 'milestones';

export interface FeatureCatalogProps {
  features: FeatureEntry[];
  /** What the session changed, per feature id (`diffCatalog`); absent: nothing marked. */
  changes?: ReadonlyMap<string, FeatureChange>;
  /** The catalog's name in the header (the project). */
  title?: string;
  /** The sidebar filter box's text: narrows every view. */
  filter?: string;
  precision?: PriorityPrecision;
  onPrecisionChange?: (precision: PriorityPrecision) => void;
  /**
   * The operator's edits by `featureEditKey`, with their states (UIA-AREQ10):
   * saving, saved, conflict, not saved, refused.
   */
  edits?: Readonly<Record<string, FeatureFieldEdit>>;
  /** Writes a field (a UI action). Absent: priorities and statuses are read-only. */
  onSetField?: (featureId: string, field: FeatureEditField, value: string) => void;
  /** A not-saved edit's Retry (the same intent). */
  onRetryEdit?: (featureId: string, field: FeatureEditField) => void;
  /** A conflict's Re-apply (the operator's value over the file's). */
  onReapplyEdit?: (featureId: string, field: FeatureEditField) => void;
  /** A conflict's Keep, a not-saved or refused edit's Dismiss. */
  onDismissEdit?: (featureId: string, field: FeatureEditField) => void;
  /** The operator's staged comments (SSR-AREQ16), sent to the Manager as one turn. */
  comments?: readonly FeatureComment[];
  /** Stages a comment; absent: no comment affordance. */
  onAddComment?: (comment: Omit<FeatureComment, 'id'>) => void;
  onRemoveComment?: (id: string) => void;
  onDiscardComments?: () => void;
  /** Sends the staged comments (to the Manager); the bar shows while it runs. */
  onSendComments?: () => Promise<void> | void;
  /** Where sending lands (this conversation, a new one). */
  sendDestination?: CommentDestination;
  /** Renders an org section (technical description, related specs, notes). */
  renderOrg?: (org: string) => JSX.Element;
  /** Opens a feature's file in the source view. */
  onOpenSource?: (featureId: string) => void;
  initialView?: FeatureCatalogView;
  initialSelected?: string;
  initialChangesOnly?: boolean;
  /** Forces the wide (two-column) layout; absent: measured (≥ 760 px). */
  wide?: boolean;
}

// =============================================================================
// Presentation constants
// =============================================================================

const WIDE_AT = 760;

/** A status's name, as a label (a chip, the status menu, a row). */
function statusLabel(status: FeatureEntry['status']): string {
  switch (status) {
    case 'proposed':
      return format(t({ ctx: 'feature status' })`Proposed`);
    case 'approved':
      return format(t({ ctx: 'feature status' })`Approved`);
    case 'in_progress':
      return format(t({ ctx: 'feature status' })`In progress`);
    case 'completed':
      return format(t({ ctx: 'feature status' })`Completed`);
    case 'deferred':
      return format(t({ ctx: 'feature status' })`Deferred`);
  }
}

/**
 * A status's name inside a sentence ("you set in progress"), lower case; a
 * value that is no status (the file's own text) as it is.
 */
function statusInSentence(value: string): string {
  switch (value) {
    case 'proposed':
      return format(t({ ctx: 'feature status, in a sentence' })`proposed`);
    case 'approved':
      return format(t({ ctx: 'feature status, in a sentence' })`approved`);
    case 'in_progress':
      return format(t({ ctx: 'feature status, in a sentence' })`in progress`);
    case 'completed':
      return format(t({ ctx: 'feature status, in a sentence' })`completed`);
    case 'deferred':
      return format(t({ ctx: 'feature status, in a sentence' })`deferred`);
    default:
      return value.toLowerCase();
  }
}

function statusDot(status: FeatureEntry['status']): string {
  if (status === 'approved') return STATUS_DOT_CLASS.queued;
  if (status === 'deferred') return STATUS_DOT_CLASS.skipped;
  return STATUS_DOT_CLASS[statusTone(status)];
}

function complexityLabel(complexity: FeatureEntry['complexity']): string {
  switch (complexity) {
    case 'trivial':
      return format(t({ ctx: 'feature complexity' })`trivial`);
    case 'low':
      return format(t({ ctx: 'feature complexity' })`low`);
    case 'medium':
      return format(t({ ctx: 'feature complexity' })`medium`);
    case 'high':
      return format(t({ ctx: 'feature complexity' })`high`);
    case 'very_high':
      return format(t({ ctx: 'feature complexity' })`very high`);
  }
}

/** A priority's badge: the error tone for critical, warning for high, then quieter. */
function priorityTone(p: FeaturePriority): string {
  const n = priorityNumber(p);
  if (n <= 2) return 'chip-error';
  if (n <= 4) return 'chip-warning';
  if (n <= 6) return 'chip-brand';
  return 'chip-neutral';
}

/** A field's name: in the change list and as the detail's section headings. */
function fieldLabel(field: FeatureField): string {
  switch (field) {
    case 'name':
      return format(t({ ctx: 'feature field' })`Title`);
    case 'status':
      return format(t({ ctx: 'feature field' })`Status`);
    case 'priority':
      return format(t({ ctx: 'feature field' })`Priority`);
    case 'complexity':
      return format(t({ ctx: 'feature field' })`Complexity`);
    case 'origin':
      return format(t({ ctx: 'feature field' })`Origin`);
    case 'milestone':
      return format(t({ ctx: 'feature field' })`Milestone`);
    case 'estimatedEffort':
      return format(t({ ctx: 'feature field' })`Effort`);
    case 'description':
      return format(t({ ctx: 'feature field' })`Description`);
    case 'dependsOn':
      return format(t({ ctx: 'feature field' })`Depends on`);
    case 'acceptanceCriteria':
      return format(t({ ctx: 'feature field' })`Acceptance criteria`);
    case 'technical':
      return format(t({ ctx: 'feature field' })`Technical description`);
    case 'notes':
      return format(t({ ctx: 'feature field' })`Notes`);
  }
}

/** The chip of a dependency or a criterion the session added. */
const addedChipText = (): string => format(t({ ctx: 'feature change' })`added`);

/** The milestone group of the features in none. */
const noMilestoneText = (): string => format(t`Not in a milestone`);

/** An edit note's Dismiss (a not-saved or a refused edit). */
const dismissLabel = (): string => format(t({ ctx: 'verb' })`Dismiss`);

function changeChip(change: FeatureChange | undefined): { text: string; cls: string } | undefined {
  if (!change) return undefined;
  switch (change.kind) {
    case 'added':
      return { text: format(t({ ctx: 'feature change' })`new`), cls: 'chip-success' };
    case 'removed':
      return { text: format(t({ ctx: 'feature change' })`removed`), cls: 'chip-error' };
    case 'edited':
      return { text: format(t({ ctx: 'feature change' })`edited`), cls: 'chip-brand' };
    case 'modified': {
      const p = change.fields.find(f => f.field === 'priority');
      if (p && change.fields.length === 1)
        return { text: `${p.before} → ${p.after}`, cls: 'chip-brand' };
      return { text: format(t({ ctx: 'feature change' })`changed`), cls: 'chip-brand' };
    }
  }
}

// =============================================================================
// Priority badge: drag to scrub, arrows to step, click for the picker
// =============================================================================

function PriorityBadge(props: {
  feature: FeatureEntry;
  /** The priority shown (under its edit, or as written). */
  value: FeaturePriority;
  /** The value is an edit in flight or in question (a ring). */
  marked: boolean;
  precision: PriorityPrecision;
  editable: boolean;
  onChange: (p: FeaturePriority) => void;
}): JSX.Element {
  const [preview, setPreview] = createSignal<FeaturePriority | null>(null);
  const [open, setOpen] = createSignal(false);
  let start: { y: number; moved: boolean } | undefined;
  let root: HTMLSpanElement | undefined;

  const shown = () => preview() ?? props.value;
  const label = () => {
    const priority = shown();
    const band = PRIORITY_BAND_LABEL[priority];
    const written = props.feature.priority;
    return props.marked && priority !== written
      ? format(
          t({
            comment:
              'priority: the priority shown (P1..P10); band: its name (critical, high, ...); written: the priority the file has',
          })`Priority ${priority} (${band}); the file says ${written}`,
        )
      : format(
          t({
            comment: 'priority: the priority (P1..P10); band: its name (critical, high, ...)',
          })`Priority ${priority} (${band})`,
        );
  };
  const dragTitle = () => {
    const priority = label();
    return format(
      t({
        comment: 'priority: the name of the badge, as in "Priority P3 (high)"',
      })`${priority}. Drag up or down, or use the arrow keys`,
    );
  };
  const pickerName = () => {
    const feature = props.feature.name;
    return format(t({ comment: 'feature: the title of the feature' })`Priority of ${feature}`);
  };

  const onPointerDown = (e: PointerEvent) => {
    if (!props.editable || (e.button ?? 0) !== 0) return;
    e.stopPropagation();
    start = { y: e.clientY ?? 0, moved: false };
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
  };
  const onPointerMove = (e: PointerEvent) => {
    if (!start) return;
    const steps = Math.round(((e.clientY ?? start.y) - start.y) / 14);
    if (steps !== 0) start.moved = true;
    if (start.moved) setPreview(stepPriority(props.value, steps, props.precision));
  };
  const onPointerUp = (e: PointerEvent) => {
    if (!start) return;
    e.stopPropagation();
    const p = preview();
    const moved = start.moved;
    start = undefined;
    setPreview(null);
    if (moved && p && p !== props.value) props.onChange(p);
    else if (!moved) setOpen(v => !v);
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (!props.editable) return;
    if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      e.preventDefault();
      e.stopPropagation();
      const next = stepPriority(props.value, e.key === 'ArrowUp' ? -1 : 1, props.precision);
      if (next !== props.value) props.onChange(next);
    } else if (e.key === 'Escape' && open()) {
      e.stopPropagation();
      setOpen(false);
    }
  };
  const closeOnOutside = (e: PointerEvent) => {
    if (open() && root && !root.contains(e.target as Node)) setOpen(false);
  };
  onMount(() => document.addEventListener('pointerdown', closeOnOutside));
  onCleanup(() => document.removeEventListener('pointerdown', closeOnOutside));

  return (
    <span class="relative inline-flex flex-none" ref={root}>
      <button
        type="button"
        class={`chip ${priorityTone(shown())} w-10 justify-center tabular-nums ${
          props.editable ? 'cursor-ns-resize touch-none' : 'cursor-default'
        } ${props.marked || preview() ? 'ring-2 ring-brand-primary/70' : ''}`}
        aria-label={label()}
        title={props.editable ? dragTitle() : label()}
        aria-haspopup={props.editable ? 'listbox' : undefined}
        aria-expanded={props.editable ? open() : undefined}
        data-testid={`feature-priority-${props.feature.id}`}
        data-priority={shown()}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onClick={e => {
          e.stopPropagation();
          // Enter or Space (a click with no pointer) opens the picker too.
          if (props.editable && e.detail === 0) setOpen(v => !v);
        }}
        onKeyDown={onKeyDown}
      >
        {shown()}
      </button>
      <Show when={open() && props.editable}>
        <div
          class="popup-surface absolute start-0 top-full z-30 mt-1 flex gap-0.5 p-1"
          role="listbox"
          aria-label={pickerName()}
          data-testid={`feature-priority-picker-${props.feature.id}`}
          onClick={e => e.stopPropagation()}
        >
          <For each={priorityScale(props.precision)}>
            {p => (
              <button
                type="button"
                role="option"
                aria-selected={priorityBand(props.value, props.precision) === p}
                class={`chip ${priorityTone(p)} w-9 justify-center ${
                  priorityBand(props.value, props.precision) === p
                    ? 'ring-2 ring-brand-primary/70'
                    : ''
                }`}
                title={PRIORITY_BAND_LABEL[p]}
                data-testid={`feature-priority-option-${p}`}
                onClick={() => {
                  setOpen(false);
                  if (p !== props.value) props.onChange(p);
                }}
              >
                {p}
              </button>
            )}
          </For>
        </div>
      </Show>
    </span>
  );
}

// =============================================================================
// Component
// =============================================================================

export function FeatureCatalog(props: FeatureCatalogProps): JSX.Element {
  const [view, setView] = createSignal<FeatureCatalogView>(props.initialView ?? 'list');
  const [selectedId, setSelectedId] = createSignal<string | null>(props.initialSelected ?? null);
  const [changesOnly, setChangesOnly] = createSignal(props.initialChangesOnly ?? false);
  const [localPrecision, setLocalPrecision] = createSignal<PriorityPrecision>('coarse');
  const [measuredWide, setMeasuredWide] = createSignal(false);
  const [sending, setSending] = createSignal(false);
  const [sendError, setSendError] = createSignal<string | undefined>();
  let root: HTMLDivElement | undefined;

  const precision = () => props.precision ?? localPrecision();
  const setPrecision = (p: PriorityPrecision) => {
    setLocalPrecision(p);
    props.onPrecisionChange?.(p);
  };
  const wide = () => props.wide ?? measuredWide();
  const editable = () => props.onSetField !== undefined;
  const edits = () => props.edits ?? {};
  const editOf = (id: string, field: FeatureEditField) => edits()[featureEditKey(id, field)];
  const editHandlers = (id: string) => ({
    onRetry: (field: FeatureEditField) => props.onRetryEdit?.(id, field),
    onReapply: (field: FeatureEditField) => props.onReapplyEdit?.(id, field),
    onDismiss: (field: FeatureEditField) => props.onDismissEdit?.(id, field),
  });
  const changes = () => props.changes ?? new Map<string, FeatureChange>();

  onMount(() => {
    if (!root || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(entries => {
      const w = entries[0]?.contentRect.width ?? 0;
      setMeasuredWide(w >= WIDE_AT);
    });
    ro.observe(root);
    onCleanup(() => ro.disconnect());
  });

  /** The features as shown: each field under its edit. */
  const live = createMemo(() => withFieldEdits(props.features, edits()));
  const byId = createMemo(() => new Map(live().map(f => [f.id, f])));
  const removed = createMemo(() =>
    [...changes().entries()]
      .filter(([, c]) => c.kind === 'removed')
      .map(([, c]) => (c.kind === 'removed' ? c.before : undefined))
      .filter((f): f is FeatureEntry => f !== undefined),
  );
  const visible = (f: FeatureEntry) =>
    featureMatches(f, props.filter ?? '') && (!changesOnly() || changes().has(f.id));

  // The list's order is frozen between sorts (Feature-Catalog-WebUI.md § Sorting
  // Behavior): an edited priority does not move its row until "Sort now".
  const sortedGroups = () =>
    priorityGroups(live(), precision()).map(g => ({
      band: g.band,
      ids: g.features.map(f => f.id),
    }));
  const [frozen, setFrozen] = createSignal(sortedGroups());
  const priorities = () =>
    live()
      .map(f => `${f.id}:${f.priority}`)
      .join(' ');
  const [sortedPriorities, setSortedPriorities] = createSignal(priorities());
  const sortNow = () => {
    setFrozen(sortedGroups());
    setSortedPriorities(priorities());
  };
  // A new catalog (the poll read new files) or a new precision re-sorts. By
  // identity: a spread prop's getter can notify with the same features (an
  // edit's state changing), which must not re-sort.
  const features = createMemo(() => props.features);
  const precisionNow = createMemo(precision);
  createEffect(
    on(
      () => [features(), precisionNow()] as const,
      () => sortNow(),
      { defer: true },
    ),
  );
  const needsSort = () => priorities() !== sortedPriorities();
  const listGroups = createMemo(() => {
    const known = new Set(frozen().flatMap(g => g.ids));
    const groups = frozen().map(g => ({
      band: g.band,
      features: g.ids.map(id => byId().get(id)).filter((f): f is FeatureEntry => !!f && visible(f)),
    }));
    for (const f of live()) {
      if (known.has(f.id) || !visible(f)) continue;
      const band = priorityBand(f.priority, precision());
      const g = groups.find(x => x.band === band);
      if (g) g.features.push(f);
      else groups.push({ band, features: [f] });
    }
    return groups.filter(g => g.features.length > 0);
  });

  const stats = createMemo(() => computeFeatureCatalogStats(live()));
  /**
   * The header's counts, one item each, joined by " · " (as the change
   * summary). The English of the counted items does not vary with the count;
   * a translation may.
   */
  const statsText = () => {
    const s = stats();
    const total = s.total;
    const approved = s.byStatus.approved;
    const percent = s.completionPercent;
    const items = [
      format(
        tn(
          '{$total} features',
          '{$total} features',
          { total },
          {
            comment: 'total: features in the catalog (one item of a · separated summary)',
          },
        ),
      ),
      format(
        tn(
          '{$approved} approved',
          '{$approved} approved',
          { approved },
          {
            comment: 'approved: approved features (one item of a · separated summary)',
          },
        ),
      ),
      format(
        t({
          comment: 'percent: the share of completed features (one item of a · separated summary)',
        })`${percent}% done`,
      ),
    ];
    if (s.developerCount > 0) {
      const developers = s.developerCount;
      items.push(
        format(
          tn(
            '{$developers} developer-stated',
            '{$developers} developer-stated',
            { developers },
            {
              comment:
                'developers: features the developer stated (one item of a · separated summary)',
            },
          ),
        ),
      );
    }
    return items.join(' · ');
  };
  const changeText = createMemo(() => changeSummaryText(summarizeChanges(changes())));
  const problems = createMemo(() => catalogProblems(live()));
  const inversions = createMemo(() => {
    const m = new Map<string, string[]>();
    for (const p of problems()) {
      if (p.kind === 'priority_inversion')
        m.set(p.feature, [...(m.get(p.feature) ?? []), p.dependency]);
    }
    return m;
  });
  const blocking = createMemo(() => problems().filter(p => p.kind !== 'priority_inversion'));
  // The one open comment composer: on a feature, a criterion, or a selection.
  const [composing, setComposing] = createSignal<Omit<FeatureComment, 'id' | 'text'> | null>(null);
  const [draft, setDraft] = createSignal('');
  const commentsOf = (id: string) => (props.comments ?? []).filter(c => c.featureId === id);
  const commentCount = () => (props.comments ?? []).length;
  const openComposer = (target: Omit<FeatureComment, 'id' | 'text'>) => {
    setDraft('');
    setComposing(target);
  };
  const addComment = () => {
    const target = composing();
    if (!target || draft().trim() === '') return;
    props.onAddComment?.({ ...target, text: draft().trim() });
    setComposing(null);
    setDraft('');
  };
  const composer = (featureId: string) => (
    <Show when={composing()?.featureId === featureId ? composing() : undefined}>
      {target => (
        <div
          class="mt-1 rounded-lg border border-bdr-popup bg-surface-popup p-2.5 text-xs"
          data-testid={`feature-comment-composer-${featureId}`}
          onClick={e => e.stopPropagation()}
        >
          <CommentComposer
            quote={target().quote}
            regarding={regardingFeatureText(byId().get(featureId)?.name ?? featureId)}
            destination="staged"
            value={draft()}
            onInput={setDraft}
            sending={false}
            sent={false}
            onCancel={() => setComposing(null)}
            onSend={addComment}
            sendLabel={format(t({ ctx: 'add a comment' })`Add`)}
            testId={part => `feature-comment-${part}-${featureId}`}
          />
        </div>
      )}
    </Show>
  );
  const commenting = () => props.onAddComment !== undefined;

  const selected = () => {
    const id = selectedId();
    if (!id) return undefined;
    return byId().get(id) ?? removed().find(f => f.id === id);
  };
  const select = (id: string) => setSelectedId(prev => (prev === id ? null : id));
  const relation = createMemo(() => {
    const id = selectedId();
    if (!id) return { up: new Set<string>(), down: new Set<string>() };
    return { up: upstreamOf(live(), id), down: downstreamOf(live(), id) };
  });

  async function send() {
    if (!props.onSendComments) return;
    setSending(true);
    setSendError(undefined);
    try {
      await props.onSendComments();
    } catch (e) {
      setSendError(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  }

  const row = (f: FeatureEntry, extra?: () => JSX.Element) => (
    <FeatureRow
      feature={f}
      change={changes().get(f.id)}
      priorityEdit={editOf(f.id, 'priority')}
      statusEdit={editOf(f.id, 'status')}
      {...editHandlers(f.id)}
      selected={selectedId() === f.id}
      related={relation().up.has(f.id) ? 'up' : relation().down.has(f.id) ? 'down' : undefined}
      inversion={inversions().get(f.id)}
      needs={f.dependsOn.length}
      unblocks={dependentsOf(live(), f.id).length}
      precision={precision()}
      editable={editable()}
      onSetPriority={p => props.onSetField?.(f.id, 'priority', p)}
      onSelect={() => select(f.id)}
      comments={commentsOf(f.id).length}
      {...(commenting()
        ? { onComment: () => openComposer({ featureId: f.id, on: 'feature', quote: null }) }
        : {})}
      composer={selectedId() === f.id ? undefined : () => composer(f.id)}
      detail={!wide() && selectedId() === f.id ? () => detailPanel() : undefined}
      {...(extra ? { extra } : {})}
    />
  );

  const detailPanel = () => (
    <Show when={selected()}>
      {f => (
        <FeatureDetail
          feature={f()}
          all={live()}
          change={changes().get(f().id)}
          priorityEdit={editOf(f().id, 'priority')}
          statusEdit={editOf(f().id, 'status')}
          {...editHandlers(f().id)}
          inversion={inversions().get(f().id)}
          precision={precision()}
          editable={editable() && changes().get(f().id)?.kind !== 'removed'}
          onSetField={(field, value) => props.onSetField?.(f().id, field, value)}
          onSelect={id => setSelectedId(id)}
          onClose={() => setSelectedId(null)}
          comments={commentsOf(f().id)}
          composer={() => composer(f().id)}
          composing={composing()?.featureId === f().id ? composing() : null}
          {...(commenting()
            ? {
                onComment: (on: FeatureComment['on'], quote: string | null) =>
                  openComposer({ featureId: f().id, on, quote }),
              }
            : {})}
          {...(props.onRemoveComment ? { onRemoveComment: props.onRemoveComment } : {})}
          {...(props.renderOrg ? { renderOrg: props.renderOrg } : {})}
          {...(props.onOpenSource ? { onOpenSource: props.onOpenSource } : {})}
        />
      )}
    </Show>
  );

  return (
    <div
      ref={root}
      class="relative flex min-w-0 flex-col gap-2"
      data-testid="feature-catalog"
      data-layout={wide() ? 'wide' : 'narrow'}
    >
      {/* Header: what the catalog is, and what the session did to it. */}
      <header class="flex flex-col gap-1">
        <div class="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
          <h3 class="min-w-0 truncate text-sm font-semibold text-heading">
            {props.title ?? format(t`Feature catalog`)}
          </h3>
          <span class="text-[11px] text-muted tabular-nums" data-testid="feature-catalog-stats">
            {statsText()}
          </span>
        </div>
        <Show when={changeText()}>
          <p class="text-xs text-secondary" data-testid="feature-catalog-changes">
            <span class="font-medium text-heading">{format(t`This session:`)}</span> {changeText()}
          </p>
        </Show>
      </header>

      {/* Toolbar: view, precision, changes only, sort. Wraps rather than clips. */}
      <div
        class="flex flex-wrap items-center gap-2"
        role="toolbar"
        aria-label={format(t`Catalog view`)}
      >
        <div class="segmented" role="tablist" aria-label={format(t({ ctx: 'noun' })`View`)}>
          <For each={['list', 'graph', 'milestones'] as const}>
            {v => (
              <button
                type="button"
                role="tab"
                class="segmented-item"
                aria-selected={view() === v}
                data-testid={`feature-catalog-view-${v}`}
                onClick={() => setView(v)}
              >
                {v === 'list'
                  ? format(t({ ctx: 'catalog view' })`List`)
                  : v === 'graph'
                    ? format(t({ ctx: 'catalog view' })`Graph`)
                    : format(t({ ctx: 'catalog view' })`Milestones`)}
              </button>
            )}
          </For>
        </div>
        <div class="segmented" role="radiogroup" aria-label={format(t`Priority levels`)}>
          <button
            type="button"
            role="radio"
            class="segmented-item"
            aria-checked={precision() === 'coarse'}
            title={format(t`Five levels: P1, P3, P5, P7, P10`)}
            data-testid="feature-catalog-precision-coarse"
            onClick={() => setPrecision('coarse')}
          >
            {format(t`5 levels`)}
          </button>
          <button
            type="button"
            role="radio"
            class="segmented-item"
            aria-checked={precision() === 'fine'}
            title={format(t`Ten levels: P1 to P10`)}
            data-testid="feature-catalog-precision-fine"
            onClick={() => setPrecision('fine')}
          >
            10
          </button>
        </div>
        <Show when={changes().size > 0}>
          <button
            type="button"
            class={`btn btn-sm ${changesOnly() ? 'btn-secondary' : 'btn-ghost'}`}
            aria-pressed={changesOnly()}
            data-testid="feature-catalog-changes-only"
            onClick={() => setChangesOnly(v => !v)}
          >
            {changesOnly() ? '✓ ' : ''}
            {format(t`Changes only`)}
            <span class="text-muted tabular-nums">{changes().size}</span>
          </button>
        </Show>
        <Show when={needsSort() && view() !== 'graph'}>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            data-testid="feature-catalog-sort-now"
            title={format(t`Re-apply the priority and dependency order`)}
            onClick={sortNow}
          >
            {format(t`Sort now`)}
          </button>
        </Show>
      </div>

      <Show when={blocking().length > 0}>
        <ProblemsBanner problems={blocking()} byId={byId()} />
      </Show>

      <div
        class={
          wide()
            ? 'grid min-h-0 grid-cols-[minmax(0,1fr)_minmax(300px,380px)] gap-3'
            : 'flex flex-col'
        }
      >
        <div class="min-w-0">
          <Switch>
            <Match when={view() === 'list'}>
              <div class="flex flex-col gap-3" data-testid="feature-catalog-list">
                <For each={listGroups()}>
                  {g => (
                    <section aria-label={`${g.band} ${PRIORITY_BAND_LABEL[g.band]}`}>
                      <h4 class="mb-1 flex items-baseline gap-2 text-[11px] font-semibold uppercase tracking-wide text-secondary">
                        <span class="font-mono">
                          {precision() === 'coarse' ? bandRange(g.band) : g.band}
                        </span>
                        <span>{PRIORITY_BAND_LABEL[g.band]}</span>
                        <span class="font-normal text-muted">{g.features.length}</span>
                      </h4>
                      <ul class="flex flex-col gap-px">
                        <For each={g.features}>{f => <li>{row(f)}</li>}</For>
                      </ul>
                    </section>
                  )}
                </For>
                <Show when={removed().filter(visibleRemoved).length > 0}>
                  <section aria-label={format(t`Removed by this session`)}>
                    <h4 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-status-error-text">
                      {format(t({ ctx: 'feature change group' })`Removed`)}{' '}
                      <span class="font-normal text-muted">
                        {removed().filter(visibleRemoved).length}
                      </span>
                    </h4>
                    <ul class="flex flex-col gap-px">
                      <For each={removed().filter(visibleRemoved)}>{f => <li>{row(f)}</li>}</For>
                    </ul>
                  </section>
                </Show>
                <Show
                  when={listGroups().length === 0 && removed().filter(visibleRemoved).length === 0}
                >
                  <EmptyNote features={props.features.length} />
                </Show>
              </div>
            </Match>
            <Match when={view() === 'graph'}>
              <DependencyGraph
                features={live()}
                visible={visible}
                changes={changes()}
                selectedId={selectedId()}
                relation={relation()}
                onSelect={select}
              />
              <Show when={!wide()}>
                <div class="mt-2">{detailPanel()}</div>
              </Show>
            </Match>
            <Match when={view() === 'milestones'}>
              <div class="flex flex-col gap-3" data-testid="feature-catalog-milestones">
                <For
                  each={milestoneGroups(live(), precision())
                    .map(g => ({ ...g, features: g.features.filter(visible) }))
                    .filter(g => g.features.length > 0)}
                >
                  {g => (
                    <section
                      aria-label={g.milestone ?? noMilestoneText()}
                      data-testid={`feature-milestone-${g.milestone ?? 'none'}`}
                    >
                      <h4 class="mb-1 flex items-baseline gap-2 text-[11px] font-semibold uppercase tracking-wide text-secondary">
                        <span class="font-mono normal-case" dir={g.milestone ? 'ltr' : undefined}>
                          {g.milestone ?? noMilestoneText()}
                        </span>
                        <span class="font-normal text-muted">{g.features.length}</span>
                        <Show when={g.lateDependencies.size > 0}>
                          <span class="chip chip-warning">
                            {outOfOrderText(g.lateDependencies.size)}
                          </span>
                        </Show>
                      </h4>
                      <ul class="flex flex-col gap-px">
                        <For each={g.features}>
                          {f => (
                            <li>
                              {row(f, () => (
                                <For each={g.lateDependencies.get(f.id) ?? []}>
                                  {late => (
                                    <p
                                      class="text-[11px] text-status-warning-text"
                                      data-testid={`feature-late-dep-${f.id}-${late.dependency}`}
                                    >
                                      ⚠{' '}
                                      {lateDependencyText(
                                        byId().get(late.dependency)?.name ?? late.dependency,
                                        late.milestone,
                                      )}
                                    </p>
                                  )}
                                </For>
                              ))}
                            </li>
                          )}
                        </For>
                      </ul>
                    </section>
                  )}
                </For>
              </div>
            </Match>
          </Switch>
        </div>
        <Show when={wide()}>
          <aside class="min-w-0" aria-label={format(t`Feature detail`)}>
            <div class="sticky top-0">
              <Show
                when={selected()}
                fallback={
                  <p class="rounded-lg border border-dashed border-bdr-interactive p-3 text-xs text-muted">
                    {format(
                      t`Select a feature to read it: its description, acceptance criteria, dependencies and what this session changed.`,
                    )}
                  </p>
                }
              >
                {detailPanel()}
              </Show>
            </div>
          </aside>
        </Show>
      </div>

      {/* The staged comments: one turn to the Manager (priorities are written when set). */}
      <Show when={commentCount() > 0}>
        <div
          class="popup-surface sticky bottom-0 z-20 flex flex-wrap items-center gap-2 px-3 py-2"
          data-testid="feature-catalog-staged"
        >
          <span class="min-w-0 flex-1 text-xs text-primary">
            {notSentText(commentCount())}
            <Show when={props.sendDestination}>
              {destination => <span class="text-muted"> · {goesToManagerText(destination())}</span>}
            </Show>
            <Show when={sendError()}>
              <span class="block text-status-error-text">{sendError()}</span>
            </Show>
          </span>
          <button
            type="button"
            class="btn btn-ghost btn-sm"
            data-testid="feature-catalog-discard"
            onClick={() => props.onDiscardComments?.()}
          >
            {format(t({ ctx: 'verb' })`Discard`)}
          </button>
          <Show when={props.onSendComments}>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              aria-busy={sending()}
              disabled={sending()}
              data-testid="feature-catalog-send"
              onClick={() => void send()}
            >
              {format(t`Send to the Manager`)}
            </button>
          </Show>
        </div>
      </Show>
    </div>
  );

  function visibleRemoved(f: FeatureEntry) {
    return featureMatches(f, props.filter ?? '');
  }
}

/** A coarse band's range ("P3–P4"). */
function bandRange(band: FeaturePriority): string {
  const ranges: Partial<Record<FeaturePriority, string>> = {
    P1: 'P1–P2',
    P3: 'P3–P4',
    P5: 'P5–P6',
    P7: 'P7–P9',
    P10: 'P10',
  };
  return ranges[band] ?? band;
}

/**
 * "N out of order": a milestone's dependencies planned later than it. The
 * English does not vary with the count; a translation may.
 */
function outOfOrderText(count: number): string {
  return format(tn('{$count} out of order', '{$count} out of order', { count }));
}

/** A feature planned before a dependency: what it needs and where that is. */
function lateDependencyText(dependency: string, milestone: string | null): string {
  return milestone
    ? format(
        t({
          comment: 'dependency: a feature title; milestone: the milestone id it is planned in',
        })`Needs ${dependency}, which is in ${milestone}`,
      )
    : format(
        t({
          comment: 'dependency: a feature title',
        })`Needs ${dependency}, which is in no milestone`,
      );
}

/** The staged comments' count, not yet sent. */
function notSentText(count: number): string {
  return format(tn('{$count} comment not sent', '{$count} comments not sent', { count }));
}

/** Where the staged comments go ("in this conversation"). */
/** Where the staged comments go, a whole phrase per destination. */
function goesToManagerText(destination: CommentDestination): string {
  switch (destination) {
    case 'this-conversation':
      return format(t`goes to the Manager in this conversation`);
    case 'new-conversation':
      return format(t`goes to the Manager in a new conversation`);
    case 'origin-conversation':
      return format(t`goes to the Manager in the conversation it came from`);
    case 'staged':
      return format(t`goes to the Manager`);
  }
}

/** The comment composer's line for a comment on a whole feature. */
function regardingFeatureText(feature: string): string {
  return format(
    t({
      comment: 'feature: a feature name, as written in the catalog',
    })`Regarding the whole feature “${feature}”`,
  );
}

function EmptyNote(props: { features: number }): JSX.Element {
  return (
    <p class="py-6 text-center text-xs text-muted" data-testid="feature-catalog-empty">
      {props.features === 0
        ? format(t`No features yet: the discovery sweep has not written any.`)
        : format(t`No feature matches the filter.`)}
    </p>
  );
}

function ProblemsBanner(props: {
  problems: CatalogProblem[];
  byId: Map<string, FeatureEntry>;
}): JSX.Element {
  const name = (id: string) => props.byId.get(id)?.name ?? id;
  const titleText = () => {
    const count = props.problems.length;
    return format(
      t({
        comment: 'count: how many problems the catalog has',
      })`The catalog does not validate (${count})`,
    );
  };
  const problemText = (p: CatalogProblem): string => {
    if (p.kind === 'missing_dependency') {
      const feature = name(p.feature);
      const dependency = p.dependency;
      return format(
        t({
          comment: 'feature: a feature title; dependency: the id it names',
        })`${feature} depends on “${dependency}”, which is no feature file`,
      );
    }
    if (p.kind === 'cycle') {
      const cycle = `${p.features.map(name).join(' → ')} → ${name(p.features[0]!)}`;
      return format(
        t({
          comment: 'cycle: feature titles joined by arrows, back to the first',
        })`Dependency cycle: ${cycle}`,
      );
    }
    return '';
  };
  return (
    <div
      class="rounded-lg border border-status-warning/40 bg-status-warning-bg px-3 py-2 text-xs text-primary"
      role="status"
      data-testid="feature-catalog-problems"
    >
      <p class="mb-0.5 font-medium text-status-warning-text">{titleText()}</p>
      <ul class="list-disc ps-4">
        <For each={props.problems}>{p => <li>{problemText(p)}</li>}</For>
      </ul>
    </div>
  );
}

// =============================================================================
// The edits' states (UIA-AREQ10)
// =============================================================================

/** A ring on the control while its edit is in flight or in question. */
function marked(edit: FeatureFieldEdit | undefined): boolean {
  return !!edit && edit.state !== 'saved';
}

function valueLabel(field: FeatureEditField, value: string | null | undefined): string {
  if (!value) return format(t({ ctx: 'feature value' })`none`);
  return field === 'status' ? statusInSentence(value) : value;
}

/**
 * One line per edit of a feature: saving, saved, a conflict with the file's
 * value and Re-apply / Keep, not saved with Retry / Dismiss, or refused.
 */
function EditNotes(props: {
  id: string;
  edits: readonly (FeatureFieldEdit | undefined)[];
  onRetry: (field: FeatureEditField) => void;
  onReapply: (field: FeatureEditField) => void;
  onDismiss: (field: FeatureEditField) => void;
}): JSX.Element {
  const shown = () => props.edits.filter((e): e is FeatureFieldEdit => !!e);
  const action = (label: string, testId: string, run: () => void) => (
    <button
      type="button"
      class="rounded px-1 font-medium text-brand underline-offset-2 hover:underline focus-visible:underline"
      data-testid={testId}
      onClick={e => {
        e.stopPropagation();
        run();
      }}
      onKeyDown={e => e.stopPropagation()}
    >
      {label}
    </button>
  );
  return (
    <For each={shown()}>
      {edit => {
        const v = (x: string | null | undefined) => valueLabel(edit.field, x);
        const tid = `feature-edit-${props.id}-${edit.field}`;
        // The texts of the edit's states; `value`, `previous` and `current`
        // are a priority (P3) or a status in lower case.
        const savingText = () => {
          const value = v(edit.to);
          return edit.field === 'priority'
            ? format(
                t({ comment: 'value: the priority being saved (P3)' })`saving priority ${value}…`,
              )
            : format(
                t({
                  comment: 'value: the status being saved, lower case',
                })`saving status ${value}…`,
              );
        };
        const savedText = () => {
          const previous = v(edit.from);
          return format(
            t({ comment: 'previous: the value before the edit' })`was ${previous} · saved`,
          );
        };
        const conflictText = () => {
          const value = v(edit.to);
          const current = v(edit.current);
          return format(
            t({
              comment: 'value: what the operator set; current: what the file has now',
            })`you set ${value}; the file now has ${current}`,
          );
        };
        const reapplyText = () => {
          const value = v(edit.to);
          return format(t({ comment: 'value: what the operator set' })`Re-apply ${value}`);
        };
        const keepText = () => {
          const current = v(edit.current);
          return format(t({ comment: 'current: what the file has now' })`Keep ${current}`);
        };
        const notSavedText = () => {
          const value = v(edit.to);
          const message = edit.message ?? '';
          return format(
            t({
              comment: 'value: what the operator set; message: why it failed (from the server)',
            })`${value} not saved: ${message}`,
          );
        };
        const refusedText = () => {
          const value = v(edit.to);
          const message = edit.message ?? '';
          return format(
            t({
              comment:
                'value: what the operator set; message: why it was refused (from the server)',
            })`${value} refused: ${message}`,
          );
        };
        return (
          <p
            class="mt-0.5 flex flex-wrap items-baseline gap-x-1.5 text-[11px]"
            data-testid={tid}
            data-state={edit.state}
            role={edit.state === 'conflict' || edit.state === 'not_saved' ? 'status' : undefined}
          >
            <Switch>
              <Match when={edit.state === 'saving'}>
                <span class="text-muted">{savingText()}</span>
              </Match>
              <Match when={edit.state === 'saved'}>
                <span class="text-status-success-text">{savedText()}</span>
              </Match>
              <Match when={edit.state === 'conflict'}>
                <span class="text-status-warning-text" title={edit.message}>
                  {conflictText()}
                </span>
                {action(reapplyText(), `${tid}-reapply`, () => props.onReapply(edit.field))}
                {action(keepText(), `${tid}-keep`, () => props.onDismiss(edit.field))}
              </Match>
              <Match when={edit.state === 'not_saved'}>
                <span class="text-status-error-text" title={edit.message}>
                  {notSavedText()}
                </span>
                {action(format(t({ ctx: 'verb' })`Retry`), `${tid}-retry`, () =>
                  props.onRetry(edit.field),
                )}
                {action(dismissLabel(), `${tid}-dismiss`, () => props.onDismiss(edit.field))}
              </Match>
              <Match when={edit.state === 'refused'}>
                <span class="text-status-error-text">{refusedText()}</span>
                {action(dismissLabel(), `${tid}-dismiss`, () => props.onDismiss(edit.field))}
              </Match>
            </Switch>
          </p>
        );
      }}
    </For>
  );
}

// =============================================================================
// Row
// =============================================================================

function FeatureRow(props: {
  feature: FeatureEntry;
  change: FeatureChange | undefined;
  priorityEdit: FeatureFieldEdit | undefined;
  statusEdit: FeatureFieldEdit | undefined;
  onRetry: (field: FeatureEditField) => void;
  onReapply: (field: FeatureEditField) => void;
  onDismiss: (field: FeatureEditField) => void;
  selected: boolean;
  related: 'up' | 'down' | undefined;
  inversion: string[] | undefined;
  needs: number;
  unblocks: number;
  precision: PriorityPrecision;
  editable: boolean;
  onSetPriority: (p: FeaturePriority) => void;
  onSelect: () => void;
  /** How many staged comments the feature has. */
  comments: number;
  /** Opens a comment on the whole feature; absent: no comment button. */
  onComment?: () => void;
  /** The open comment composer, when it is this row's. */
  composer: (() => JSX.Element) | undefined;
  detail: (() => JSX.Element) | undefined;
  extra?: () => JSX.Element;
}): JSX.Element {
  const f = () => props.feature;
  const chip = () => changeChip(props.change);
  const removed = () => props.change?.kind === 'removed';
  const commentLabel = () => {
    const feature = f().name;
    return format(t({ comment: 'feature: the title of the feature' })`Comment on ${feature}`);
  };
  // The English does not vary with the count; a translation may.
  const needsText = () => {
    const count = props.needs;
    return format(
      tn(
        'needs {$count}',
        'needs {$count}',
        { count },
        {
          comment: 'count: how many features this one depends on',
        },
      ),
    );
  };
  const unblocksText = () => {
    const count = props.unblocks;
    return format(
      tn(
        'unblocks {$count}',
        'unblocks {$count}',
        { count },
        {
          comment: 'count: how many features depend on this one',
        },
      ),
    );
  };
  return (
    <div
      class={`group rounded-md ${
        props.selected
          ? 'bg-[color-mix(in_oklab,var(--brand-primary)_12%,transparent)]'
          : props.related
            ? 'bg-surface-hover/60'
            : 'hover:bg-surface-hover/50'
      }`}
      data-testid={`feature-row-${f().id}`}
      data-change={props.change?.kind ?? 'none'}
    >
      <div
        role="button"
        tabIndex={0}
        aria-expanded={props.selected}
        data-testid={`feature-row-open-${f().id}`}
        class="flex min-w-0 cursor-pointer items-start gap-2 px-2 py-1.5"
        onClick={() => props.onSelect()}
        onKeyDown={e => {
          if (e.target !== e.currentTarget) return;
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            props.onSelect();
          }
        }}
      >
        <PriorityBadge
          feature={f()}
          value={f().priority}
          marked={marked(props.priorityEdit)}
          precision={props.precision}
          editable={props.editable && !removed()}
          onChange={props.onSetPriority}
        />
        <div class="min-w-0 flex-1">
          <div class="flex min-w-0 items-center gap-1.5">
            <span
              class={`h-2 w-2 flex-none rounded-full ${statusDot(f().status)}`}
              aria-hidden="true"
            />
            <span
              class={`min-w-0 truncate text-[13px] ${removed() ? 'text-muted line-through' : 'text-primary'} ${
                f().status === 'deferred' ? 'text-muted' : ''
              }`}
              title={f().name}
              dir="auto"
            >
              {f().name}
            </span>
            <Show when={f().origin === 'developer'}>
              <span
                class="flex-none text-[11px] text-brand"
                title={format(t`Stated by the developer: an authoritative requirement`)}
                aria-label={format(t({ ctx: 'feature origin' })`developer-stated`)}
              >
                ◆
              </span>
            </Show>
            <span class="ms-auto flex flex-none items-center gap-1">
              <Show when={chip()}>
                {c => (
                  <span class={`chip ${c().cls}`} data-testid={`feature-change-${f().id}`}>
                    {c().text}
                  </span>
                )}
              </Show>
              <Show when={props.onComment}>
                {comment => (
                  <CommentButton
                    count={props.comments}
                    label={commentLabel()}
                    testId={`feature-comment-${f().id}`}
                    onClick={() => comment()()}
                  />
                )}
              </Show>
            </span>
          </div>
          <div class="flex min-w-0 flex-wrap gap-x-2 text-[11px] text-muted">
            <span>{statusLabel(f().status)}</span>
            <span>{complexityLabel(f().complexity)}</span>
            <Show when={f().milestone}>
              <span class="font-mono" dir="ltr">
                {f().milestone}
              </span>
            </Show>
            <Show when={props.needs > 0}>
              <span title={fieldLabel('dependsOn')}>{needsText()}</span>
            </Show>
            <Show when={props.unblocks > 0}>
              <span title={format(t`Depended on by`)}>{unblocksText()}</span>
            </Show>
            <Show when={props.inversion}>
              <span
                class="text-status-warning-text"
                title={format(t`Depends on a lower-priority feature`)}
              >
                ⚠ {format(t`priority below a dependency`)}
              </span>
            </Show>
          </div>
          <EditNotes
            id={f().id}
            edits={[props.priorityEdit, props.statusEdit]}
            onRetry={props.onRetry}
            onReapply={props.onReapply}
            onDismiss={props.onDismiss}
          />
          <Show when={props.extra}>{extra => extra()()}</Show>
        </div>
      </div>
      <Show when={props.composer}>{c => <div class="px-2 pb-2 empty:hidden">{c()()}</div>}</Show>
      <Show when={props.detail}>{detail => <div class="px-2 pb-2">{detail()()}</div>}</Show>
    </div>
  );
}

/**
 * A comment button's name with its staged count: "Comment on X (2 not sent)".
 * The English does not vary with the count; a translation may.
 */
function notSentName(label: string, count: number): string {
  return format(
    tn(
      '{$label} ({$count} not sent)',
      '{$label} ({$count} not sent)',
      { count, label },
      {
        comment: 'label: the button name, as in "Comment on Search"; count: staged comments',
      },
    ),
  );
}

/**
 * The comment affordance of a row or a criterion: a speech-bubble icon button,
 * quiet until the row is hovered or focused (always shown where nothing
 * hovers, and while comments are staged), with the staged count.
 */
function CommentButton(props: {
  count: number;
  label: string;
  testId: string;
  onClick: () => void;
}): JSX.Element {
  return (
    <button
      type="button"
      class={`inline-flex h-6 min-w-6 flex-none items-center justify-center gap-0.5 rounded px-1 text-[11px] text-secondary hover:bg-surface-hover hover:text-heading focus-visible:opacity-100 ${
        props.count > 0
          ? 'text-brand opacity-100'
          : 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 [@media(hover:none)]:opacity-100'
      }`}
      aria-label={props.count > 0 ? notSentName(props.label, props.count) : props.label}
      title={props.label}
      data-testid={props.testId}
      // Keep a text selection: a mouse-down on a button would clear it first.
      onMouseDown={e => e.preventDefault()}
      onClick={e => {
        e.stopPropagation();
        props.onClick();
      }}
    >
      <svg
        class="h-3.5 w-3.5"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M8 10h8M8 14h5m-9 6 3.5-3H19a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h0z"
        />
      </svg>
      <Show when={props.count > 0}>
        <span class="tabular-nums">{props.count}</span>
      </Show>
    </button>
  );
}

// =============================================================================
// Detail
// =============================================================================

function FeatureDetail(props: {
  feature: FeatureEntry;
  all: FeatureEntry[];
  change: FeatureChange | undefined;
  priorityEdit: FeatureFieldEdit | undefined;
  statusEdit: FeatureFieldEdit | undefined;
  onRetry: (field: FeatureEditField) => void;
  onReapply: (field: FeatureEditField) => void;
  onDismiss: (field: FeatureEditField) => void;
  inversion: string[] | undefined;
  precision: PriorityPrecision;
  editable: boolean;
  onSetField: (field: FeatureEditField, value: string) => void;
  onSelect: (id: string) => void;
  onClose: () => void;
  renderOrg?: (org: string) => JSX.Element;
  onOpenSource?: (featureId: string) => void;
  /** The feature's staged comments. */
  comments: readonly FeatureComment[];
  /** The open composer (the catalog's one), and what it is on. */
  composer: () => JSX.Element;
  composing: Omit<FeatureComment, 'id' | 'text'> | null;
  /** Opens a comment: on the feature, a criterion, or the selection. */
  onComment?: (on: FeatureComment['on'], quote: string | null) => void;
  onRemoveComment?: (id: string) => void;
}): JSX.Element {
  const f = () => props.feature;
  let article: HTMLElement | undefined;
  /** The header's Comment: on the text selected in this feature, else the whole feature. */
  const commentOnSelectionOrFeature = () => {
    const sel = typeof window !== 'undefined' ? window.getSelection() : null;
    const inside =
      sel && !sel.isCollapsed && article && sel.anchorNode && article.contains(sel.anchorNode);
    const quote = inside ? sel.toString().trim() : '';
    props.onComment?.(quote ? 'selection' : 'feature', quote || null);
  };
  const criterionComposing = (text: string) =>
    props.composing?.on === 'criterion' && props.composing.quote === text;
  const byId = () => new Map(props.all.map(x => [x.id, x]));
  const criterionIndex = (text: string) =>
    (f().acceptanceCriteria ?? []).findIndex(c => c.text === text);
  const dependents = () => dependentsOf(props.all, f().id);
  const fieldChange = (field: FeatureField): FieldChange | undefined =>
    props.change?.kind === 'modified'
      ? props.change.fields.find(c => c.field === field)
      : undefined;
  const addedCriteria = () => new Set(fieldChange('acceptanceCriteria')?.added ?? []);
  const section = (title: string, org: string | undefined, testId: string) => (
    <Show when={org}>
      {text => (
        <section data-testid={testId}>
          <h5 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">{title}</h5>
          {props.renderOrg ? (
            props.renderOrg(text())
          ) : (
            <pre class="whitespace-pre-wrap font-sans text-xs text-secondary" dir="auto">
              {text()}
            </pre>
          )}
        </section>
      )}
    </Show>
  );
  const depLink = (id: string) => {
    const dep = byId().get(id);
    return (
      <li class="flex min-w-0 items-center gap-1.5">
        <span
          class={`h-2 w-2 flex-none rounded-full ${dep ? statusDot(dep.status) : 'bg-status-error'}`}
          aria-hidden="true"
        />
        <Show
          when={dep}
          fallback={
            <span class="truncate text-xs text-status-error-text">{noSuchFeatureText(id)}</span>
          }
        >
          {d => (
            <button
              type="button"
              class="min-w-0 truncate text-start text-xs text-brand hover:underline"
              onClick={() => props.onSelect(id)}
              dir="auto"
            >
              {d().name}
            </button>
          )}
        </Show>
        <Show when={dep}>
          {d => <span class="flex-none font-mono text-[11px] text-muted">{d().priority}</span>}
        </Show>
        <Show when={fieldChange('dependsOn')?.added?.includes(id)}>
          <span class="chip chip-success">{addedChipText()}</span>
        </Show>
      </li>
    );
  };
  return (
    <article
      ref={article}
      class="flex flex-col gap-3 rounded-lg border border-bdr-interactive bg-surface-elevated p-3"
      data-testid="feature-detail"
      data-feature={f().id}
    >
      <header class="flex items-start gap-2">
        <div class="min-w-0 flex-1">
          <h4
            class={`text-sm font-semibold text-heading ${props.change?.kind === 'removed' ? 'line-through' : ''}`}
            dir="auto"
          >
            {f().name}
          </h4>
          <p class="truncate font-mono text-[11px] text-muted" title={f().path ?? f().id} dir="ltr">
            {f().path ?? format(verbatim(`${f().id}.org`))}
          </p>
        </div>
        <Show when={props.onComment}>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            data-testid="feature-detail-comment"
            title={format(t`Comment to the Manager: on the selected text, or on the whole feature`)}
            // Keep the selection: a mouse-down on a button would clear it first.
            onMouseDown={e => e.preventDefault()}
            onClick={commentOnSelectionOrFeature}
          >
            {format(t({ ctx: 'verb' })`Comment`)}
          </button>
        </Show>
        <Show when={props.onOpenSource && props.change?.kind !== 'removed'}>
          <button
            type="button"
            class="btn btn-ghost btn-sm"
            data-testid="feature-open-source"
            onClick={() => props.onOpenSource?.(f().id)}
          >
            {format(t({ ctx: 'open the source file' })`Source`)}
          </button>
        </Show>
        <button
          type="button"
          class="btn btn-ghost btn-sm"
          aria-label={format(t`Close the feature`)}
          onClick={() => props.onClose()}
        >
          ✕
        </button>
      </header>

      <Show when={props.composing && props.composing.on !== 'criterion'}>{props.composer()}</Show>
      <Show when={props.comments.length > 0}>
        <section data-testid="feature-staged-comments">
          <h5 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-brand">
            {format(t`Your comments · not sent`)}
          </h5>
          <ul class="flex flex-col gap-1">
            <For each={props.comments}>
              {c => (
                <li
                  class="flex items-start gap-1.5 rounded-md bg-surface-inset px-2 py-1 text-xs"
                  data-testid={`feature-staged-comment-${c.id}`}
                >
                  <span class="min-w-0 flex-1">
                    <Show when={c.quote}>
                      {q => (
                        <span class="block truncate text-[11px] text-muted">
                          {quotedText(c.on, q())}
                        </span>
                      )}
                    </Show>
                    <span class="text-primary" dir="auto">
                      {c.text}
                    </span>
                  </span>
                  <Show when={props.onRemoveComment}>
                    <button
                      type="button"
                      class="btn btn-ghost btn-sm h-6 px-1"
                      aria-label={format(t`Remove the comment`)}
                      data-testid={`feature-remove-comment-${c.id}`}
                      onClick={() => props.onRemoveComment?.(c.id)}
                    >
                      ✕
                    </button>
                  </Show>
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>

      <div class="flex flex-wrap items-center gap-1.5">
        <PriorityBadge
          feature={f()}
          value={f().priority}
          marked={marked(props.priorityEdit)}
          precision={props.precision}
          editable={props.editable}
          onChange={p => props.onSetField('priority', p)}
        />
        <Show
          when={props.editable}
          fallback={
            <span
              class={`chip ${f().status === 'completed' ? 'chip-success' : f().status === 'in_progress' ? 'chip-active' : f().status === 'approved' ? 'chip-queued' : 'chip-neutral'}`}
            >
              {statusLabel(f().status)}
            </span>
          }
        >
          <select
            class={`h-6 min-w-0 rounded-md ps-1.5 pe-6 text-[11px] ${
              marked(props.statusEdit) ? 'ring-2 ring-brand-primary/70' : ''
            }`}
            aria-label={statusMenuName(f().name)}
            data-testid={`feature-status-${f().id}`}
            value={f().status}
            onChange={e => props.onSetField('status', e.currentTarget.value)}
          >
            <For each={FEATURE_STATUSES}>
              {status => <option value={status}>{statusLabel(status)}</option>}
            </For>
          </select>
        </Show>
        <Show when={f().origin}>
          <span
            class={`chip ${f().origin === 'developer' ? 'chip-brand' : 'chip-neutral'}`}
            title={
              f().origin === 'developer'
                ? format(t`Stated by the developer: authoritative, agents must not drop it`)
                : format(t`Discovered by the agents: revisable`)
            }
          >
            {f().origin === 'developer'
              ? format(t({ ctx: 'feature origin' })`Developer-stated`)
              : format(t({ ctx: 'feature origin' })`Agent-proposed`)}
          </span>
        </Show>
        <span class="chip chip-neutral">{complexityLabel(f().complexity)}</span>
        <Show when={f().milestone}>
          <span class="chip chip-neutral font-mono" dir="ltr">
            {f().milestone}
          </span>
        </Show>
        <Show when={f().estimatedEffort}>
          <span class="text-[11px] text-muted">{f().estimatedEffort}</span>
        </Show>
      </div>
      <EditNotes
        id={f().id}
        edits={[props.priorityEdit, props.statusEdit]}
        onRetry={props.onRetry}
        onReapply={props.onReapply}
        onDismiss={props.onDismiss}
      />
      <Show when={props.inversion}>
        {deps => (
          <p class="text-[11px] text-status-warning-text">
            ⚠ {inversionText(deps().map(d => byId().get(d)?.name ?? d))}
          </p>
        )}
      </Show>

      <Show when={props.change && props.change.kind !== 'removed'}>
        <ChangeList change={props.change!} />
      </Show>

      <Show when={f().description}>
        <p
          class="text-[13px] leading-relaxed text-primary"
          data-testid="feature-description"
          dir="auto"
        >
          {f().description}
        </p>
      </Show>

      <Show when={(f().acceptanceCriteria ?? []).length > 0}>
        <section>
          <h5 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
            {fieldLabel('acceptanceCriteria')}{' '}
            <span class="font-normal">
              {(f().acceptanceCriteria ?? []).filter(c => c.done).length}/
              {(f().acceptanceCriteria ?? []).length}
            </span>
          </h5>
          <ul class="flex flex-col gap-1" data-testid="feature-criteria">
            <For each={f().acceptanceCriteria}>
              {c => (
                <li class="group text-xs">
                  <div class="flex items-start gap-1.5">
                    <span
                      class={c.done ? 'text-status-success-text' : 'text-muted'}
                      aria-label={
                        c.done
                          ? format(t({ ctx: 'acceptance criterion' })`met`)
                          : format(t({ ctx: 'acceptance criterion' })`open`)
                      }
                    >
                      {c.done ? '☑' : '☐'}
                    </span>
                    <span class="min-w-0 flex-1 text-secondary" dir="auto">
                      {c.text}
                    </span>
                    <Show when={addedCriteria().has(c.text)}>
                      <span class="chip chip-success">{addedChipText()}</span>
                    </Show>
                    <Show when={props.onComment}>
                      {comment => (
                        <CommentButton
                          count={
                            props.comments.filter(x => x.on === 'criterion' && x.quote === c.text)
                              .length
                          }
                          label={format(t`Comment on this criterion`)}
                          testId={`feature-criterion-comment-${f().id}-${criterionIndex(c.text)}`}
                          onClick={() => comment()('criterion', c.text)}
                        />
                      )}
                    </Show>
                  </div>
                  <Show when={criterionComposing(c.text)}>{props.composer()}</Show>
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>

      <div class="grid grid-cols-1 gap-3 @[480px]:grid-cols-2">
        <section>
          <h5 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
            {fieldLabel('dependsOn')} <span class="font-normal">{f().dependsOn.length}</span>
          </h5>
          <Show
            when={f().dependsOn.length > 0}
            fallback={<p class="text-xs text-muted">{format(t`Nothing: a root.`)}</p>}
          >
            <ul class="flex flex-col gap-0.5">
              <For each={f().dependsOn}>{depLink}</For>
            </ul>
          </Show>
        </section>
        <section>
          <h5 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
            {format(t`Needed by`)} <span class="font-normal">{dependents().length}</span>
          </h5>
          <Show
            when={dependents().length > 0}
            fallback={<p class="text-xs text-muted">{format(t`Nothing yet.`)}</p>}
          >
            <ul class="flex flex-col gap-0.5">
              <For each={dependents()}>{d => depLink(d.id)}</For>
            </ul>
          </Show>
        </section>
      </div>

      {section(fieldLabel('technical'), f().technical, 'feature-technical')}
      {section(format(t`Related specs`), f().relatedSpecs, 'feature-related')}
      {section(fieldLabel('notes'), f().notes, 'feature-notes')}
      <Show when={f().reportedBy}>
        {by => <p class="text-[11px] text-muted">{reportedByText(by())}</p>}
      </Show>
    </article>
  );
}

/** A dependency id no feature file has. */
function noSuchFeatureText(id: string): string {
  return format(t({ comment: 'id: the feature id the dependency names' })`${id} (no such feature)`);
}

/** A staged comment's quote, with what it is on. */
function quotedText(on: FeatureComment['on'], quote: string): string {
  return on === 'criterion'
    ? format(t({ comment: 'quote: the acceptance criterion commented on' })`Criterion: “${quote}”`)
    : format(t({ comment: 'quote: the text commented on' })`Regarding: “${quote}”`);
}

/** The status menu's accessible name. */
function statusMenuName(feature: string): string {
  return format(t({ comment: 'feature: the title of the feature' })`Status of ${feature}`);
}

/** A priority inversion: the lower-priority features this one depends on. */
function inversionText(features: readonly string[]): string {
  const count = features.length;
  const names = features.join(', ');
  return format(
    tn(
      'Depends on lower-priority {$names}: raise it or lower this one.',
      'Depends on lower-priority {$names}: raise them or lower this one.',
      { count, names },
      { comment: 'names: the titles of the features, comma separated; count: how many' },
    ),
  );
}

/** Who reported a feature. */
function reportedByText(reporters: readonly string[]): string {
  const names = reporters.join(', ');
  return format(
    t({ comment: 'names: who reported the feature, comma separated' })`Reported by ${names}`,
  );
}

function ChangeList(props: { change: FeatureChange }): JSX.Element {
  return (
    <section
      class="rounded-md border border-brand-primary/30 bg-[color-mix(in_oklab,var(--brand-primary)_6%,transparent)] px-2.5 py-2"
      data-testid="feature-change-list"
    >
      <h5 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-brand">
        {format(t`Changed in this session`)}
      </h5>
      <Switch>
        <Match when={props.change.kind === 'added'}>
          <p class="text-xs text-secondary">
            {format(t`A new feature: the session wrote this file.`)}
          </p>
        </Match>
        <Match when={props.change.kind === 'edited'}>
          <p class="text-xs text-secondary">
            {format(
              t`The file was edited; open the Diff view for the lines (the record has no patch to compare fields with).`,
            )}
          </p>
        </Match>
        <Match when={props.change.kind === 'modified' && props.change}>
          {c => (
            <ul class="flex flex-col gap-1 text-xs">
              <For each={(c() as Extract<FeatureChange, { kind: 'modified' }>).fields}>
                {fc => (
                  <li class="min-w-0" data-testid={`feature-field-change-${fc.field}`}>
                    <span class="font-medium text-heading">{fieldLabel(fc.field)}</span>{' '}
                    <Show
                      when={fc.added || fc.removed}
                      fallback={
                        <Show
                          when={['description', 'technical', 'notes'].includes(fc.field)}
                          fallback={
                            <span class="text-secondary">
                              <span class="line-through decoration-status-error/70">
                                {fc.before ?? '—'}
                              </span>
                              {' → '}
                              <span class="text-primary">{fc.after ?? '—'}</span>
                            </span>
                          }
                        >
                          <span class="text-secondary">
                            {format(t({ ctx: 'feature change' })`reworded`)}
                          </span>
                          <Show when={fc.field === 'description' && fc.before}>
                            <span class="mt-0.5 block text-[11px] text-muted line-through">
                              {fc.before}
                            </span>
                          </Show>
                        </Show>
                      }
                    >
                      <span class="text-secondary">
                        <Show when={(fc.added ?? []).length > 0}>
                          <span class="text-status-success-text">+{(fc.added ?? []).length} </span>
                        </Show>
                        <Show when={(fc.removed ?? []).length > 0}>
                          <span class="text-status-error-text">−{(fc.removed ?? []).length} </span>
                        </Show>
                        <Show when={fc.field === 'dependsOn'}>
                          (
                          {[
                            ...(fc.added ?? []).map(x => `+${x}`),
                            ...(fc.removed ?? []).map(x => `−${x}`),
                          ].join(', ')}
                          )
                        </Show>
                      </span>
                      <Show
                        when={fc.field === 'acceptanceCriteria' && (fc.removed ?? []).length > 0}
                      >
                        <ul class="mt-0.5">
                          <For each={fc.removed}>
                            {r => <li class="text-[11px] text-muted line-through">{r}</li>}
                          </For>
                        </ul>
                      </Show>
                    </Show>
                  </li>
                )}
              </For>
            </ul>
          )}
        </Match>
      </Switch>
    </section>
  );
}

// =============================================================================
// Graph
// =============================================================================

const NODE_W = 152;
const NODE_H = 44;
const GAP_X = 12;
const GAP_Y = 36;
const PAD = 8;

/** A graph node's accessible name: its title, priority and status. */
function nodeName(feature: FeatureEntry): string {
  const name = feature.name;
  const priority = feature.priority;
  const status = statusLabel(feature.status);
  return format(
    t({
      comment: 'name: the feature title; priority: P1..P10; status: its status',
    })`${name}, ${priority}, ${status}`,
  );
}

function DependencyGraph(props: {
  features: FeatureEntry[];
  visible: (f: FeatureEntry) => boolean;
  changes: ReadonlyMap<string, FeatureChange>;
  selectedId: string | null;
  relation: { up: Set<string>; down: Set<string> };
  onSelect: (id: string) => void;
}): JSX.Element {
  const graph = createMemo(() => layoutGraph(props.features));
  const widest = () => Math.max(1, ...graph().layers.map(l => l.length));
  const width = () => PAD * 2 + widest() * NODE_W + (widest() - 1) * GAP_X;
  const height = () =>
    PAD * 2 + graph().layers.length * NODE_H + Math.max(0, graph().layers.length - 1) * GAP_Y;
  const pos = createMemo(() => {
    const m = new Map<string, { x: number; y: number }>();
    graph().layers.forEach((ids, li) => {
      const rowW = ids.length * NODE_W + (ids.length - 1) * GAP_X;
      const x0 = (width() - rowW) / 2;
      ids.forEach((id, slot) =>
        m.set(id, { x: x0 + slot * (NODE_W + GAP_X), y: PAD + li * (NODE_H + GAP_Y) }),
      );
    });
    return m;
  });
  const byId = createMemo(() => new Map(props.features.map(f => [f.id, f])));
  const lit = (id: string) =>
    !props.selectedId ||
    id === props.selectedId ||
    props.relation.up.has(id) ||
    props.relation.down.has(id);
  const edgeState = (from: string, to: string): 'up' | 'down' | 'dim' | 'rest' => {
    const s = props.selectedId;
    if (!s) return 'rest';
    if ((to === s || props.relation.up.has(to)) && (props.relation.up.has(from) || from === s))
      return 'up';
    if ((from === s || props.relation.down.has(from)) && props.relation.down.has(to)) return 'down';
    return 'dim';
  };
  // A graph wider than the frame opens centred on its roots, not on its left edge.
  let frame: HTMLDivElement | undefined;
  onMount(() => {
    if (frame && frame.scrollWidth > frame.clientWidth) {
      frame.scrollLeft = (frame.scrollWidth - frame.clientWidth) / 2;
    }
  });
  return (
    <div
      ref={frame}
      class="overflow-auto rounded-lg border border-bdr-subtle bg-surface-inset"
      data-testid="feature-catalog-graph"
    >
      <Show when={props.features.length > 0} fallback={<EmptyNote features={0} />}>
        <div class="relative mx-auto" style={{ width: `${width()}px`, height: `${height()}px` }}>
          <svg
            class="pointer-events-none absolute inset-0"
            width={width()}
            height={height()}
            aria-hidden="true"
          >
            <defs>
              <marker
                id="fc-arrow"
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path d="M0,0 L8,4 L0,8 z" fill="currentColor" />
              </marker>
            </defs>
            <For each={graph().edges}>
              {e => {
                const a = () => pos().get(e.from)!;
                const b = () => pos().get(e.to)!;
                const d = () => {
                  const x1 = a().x + NODE_W / 2;
                  const y1 = a().y + NODE_H;
                  const x2 = b().x + NODE_W / 2;
                  const y2 = b().y;
                  const my = (y1 + y2) / 2;
                  return `M${x1},${y1} C${x1},${my} ${x2},${my} ${x2},${y2 - 2}`;
                };
                const state = () => edgeState(e.from, e.to);
                return (
                  <path
                    d={d()}
                    fill="none"
                    marker-end="url(#fc-arrow)"
                    stroke-width={state() === 'up' || state() === 'down' ? 2 : 1.25}
                    class={
                      state() === 'up'
                        ? 'text-brand-primary'
                        : state() === 'down'
                          ? 'text-status-active'
                          : state() === 'dim'
                            ? 'text-bdr-subtle'
                            : 'text-bdr-interactive'
                    }
                    stroke="currentColor"
                    data-edge={`${e.from}->${e.to}`}
                  />
                );
              }}
            </For>
          </svg>
          <For each={graph().nodes}>
            {n => {
              const f = () => byId().get(n.id)!;
              const p = () => pos().get(n.id)!;
              const chip = () => changeChip(props.changes.get(n.id));
              return (
                <button
                  type="button"
                  class={`absolute flex flex-col justify-center gap-0.5 rounded-md border px-2 text-start transition-opacity ${
                    props.selectedId === n.id
                      ? 'border-brand-primary bg-[color-mix(in_oklab,var(--brand-primary)_16%,var(--surface-elevated))]'
                      : 'border-bdr-interactive bg-surface-elevated hover:border-brand-primary/60'
                  } ${lit(n.id) && props.visible(f()) ? '' : 'opacity-35'}`}
                  style={{
                    left: `${p().x}px`,
                    top: `${p().y}px`,
                    width: `${NODE_W}px`,
                    height: `${NODE_H}px`,
                  }}
                  aria-pressed={props.selectedId === n.id}
                  aria-label={nodeName(f())}
                  data-testid={`feature-node-${n.id}`}
                  data-layer={n.layer}
                  onClick={() => props.onSelect(n.id)}
                >
                  <span class="flex min-w-0 items-center gap-1">
                    <span
                      class={`h-1.5 w-1.5 flex-none rounded-full ${statusDot(f().status)}`}
                      aria-hidden="true"
                    />
                    <span class="min-w-0 truncate text-xs text-primary" title={f().name} dir="auto">
                      {f().name}
                    </span>
                  </span>
                  <span class="flex items-center gap-1">
                    <span class={`chip ${priorityTone(f().priority)} h-4 px-1`}>
                      {f().priority}
                    </span>
                    <Show when={chip()}>
                      {c => <span class={`chip ${c().cls} h-4 px-1`}>{c().text}</span>}
                    </Show>
                  </span>
                </button>
              );
            }}
          </For>
        </div>
      </Show>
      <p class="border-t border-bdr-subtle px-2 py-1 text-[11px] text-muted">
        {format(t`Arrows point from a dependency to what needs it.`)}{' '}
        {format(t`Select a feature to trace it:`)}{' '}
        <span class="text-brand">{format(t({ ctx: 'dependency direction' })`upstream`)}</span>,{' '}
        <span class="text-status-active-text">
          {format(t({ ctx: 'dependency direction' })`downstream`)}
        </span>
        .
      </p>
    </div>
  );
}

export default FeatureCatalog;

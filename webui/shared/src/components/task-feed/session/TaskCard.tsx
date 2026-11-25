/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskCard — Adaptive dashboard card for active/completed/failed tasks.
 *
 * Three size tiers driven by task count:
 *   hero     (1 task)  — full-width, rich detail, phase-specific panels
 *   expanded (2-3)     — medium cards with extra detail over compact
 *   compact  (4+)      — dense cards, current default
 *
 * Phase-aware content shows research threads, feature catalogs, milestone
 * timelines, or review status depending on the current execution phase.
 *
 * Its frame, surfaces, status pill and action button are the dashboard
 * session card's (`SessionCardView`; DASH-20/71): one card family.
 */

import { Show, For, type JSX } from 'solid-js';

import {
  CardActivityRow,
  CardProgressRow,
  CardStatusGlyph,
  SESSION_CARD_ACTION,
  SESSION_CARD_STOP,
  sessionCardSurface,
  statusPillClass,
} from './SessionCardView.js';
import { STATUS_DOT_CLASS, statusTone } from '../../common/status-tone.js';

// =============================================================================
// Types
// =============================================================================

export type InputState = 'normal' | 'blocked' | 'feedback';
export type CardSize = 'hero' | 'expanded' | 'compact';
export type TaskPhase = 'research' | 'planning' | 'implementation' | 'review' | 'completed';

export interface ActivityLine {
  text: string;
  elapsed: string;
  type: 'thinking' | 'tool' | 'file_edit' | 'read';
}

export interface ResearchThread {
  id: string;
  query: string;
  status: 'active' | 'completed';
}

export interface FeatureCatalogSummary {
  totalFeatures: number;
  byStatus: { proposed: number; approved: number; inProgress: number; completed: number };
  topFeatures: Array<{ name: string; priority: string }>;
}

export interface MilestoneInfo {
  name: string;
  status: 'pending' | 'in_progress' | 'completed' | 'failed';
}

export interface TaskCardProps {
  taskId: string;
  title: string;
  agentName: string;
  currentMilestone?: string;
  progress?: { completed: number; total: number };
  executiveSummary?: string;
  activity: ActivityLine[];
  inputState: InputState;
  feedbackPreview?: string;
  status: 'running' | 'paused' | 'completed' | 'failed' | 'queued';
  onClick?: () => void;
  onProgressClick?: () => void;
  onStop?: () => void;
  /** Card size tier — defaults to 'compact' */
  cardSize?: CardSize;
  /** Current execution phase */
  phase?: TaskPhase;
  /** Research threads (visible in research phase) */
  researchThreads?: ResearchThread[];
  /** Feature catalog summary (visible in planning/research phase) */
  featureCatalog?: FeatureCatalogSummary;
  /** All milestones (visible in expanded/hero during implementation) */
  milestones?: MilestoneInfo[];
  /** Elapsed time since task started */
  elapsed?: string;
}

// =============================================================================
// Constants
// =============================================================================

const PHASE_LABEL: Record<TaskPhase, string> = {
  research: 'Research',
  planning: 'Planning',
  implementation: 'Implementation',
  review: 'Review',
  completed: 'Complete',
};

/**
 * A phase is not a status: its chip is neutral, told apart by its label and
 * a 12 px icon, so Planning never reads as waiting (amber) or Review as
 * feedback (cyan) (DASH-12/72).
 */
const PHASE_ICON: Record<TaskPhase, string> = {
  // A magnifier.
  research: 'M11 18a7 7 0 100-14 7 7 0 000 14zM20 20l-4-4',
  // A list.
  planning: 'M9 6h11M9 12h11M9 18h11M4.5 6h.01M4.5 12h.01M4.5 18h.01',
  // Code brackets.
  implementation: 'M8 7l-5 5 5 5M16 7l5 5-5 5',
  // An eye.
  review:
    'M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12zM12 14.5a2.5 2.5 0 100-5 2.5 2.5 0 000 5z',
  // A check.
  completed: 'M5 12.5l4.5 4.5L19 7.5',
};

function PhaseChip(props: { phase: TaskPhase }): JSX.Element {
  return (
    <span
      class="ml-auto inline-flex flex-shrink-0 items-center gap-1 rounded bg-surface-hover px-1.5 py-px text-xs font-medium text-secondary"
      data-testid="task-card-phase"
    >
      <svg
        class="h-3 w-3"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path d={PHASE_ICON[props.phase]} />
      </svg>
      {PHASE_LABEL[props.phase]}
    </span>
  );
}

const STATUS_LABEL: Record<TaskCardProps['status'], string> = {
  running: 'Running',
  paused: 'Paused',
  completed: 'Completed',
  failed: 'Failed',
  queued: 'Queued',
};

// =============================================================================
// Sub-components for phase-specific content
// =============================================================================

function ResearchPanel(props: { threads: ResearchThread[]; size: CardSize }): JSX.Element {
  const active = () => props.threads.filter(t => t.status === 'active').length;
  const completed = () => props.threads.filter(t => t.status === 'completed').length;
  const maxThreads = () => (props.size === 'hero' ? 6 : props.size === 'expanded' ? 4 : 2);

  return (
    <div class="mt-2 pl-6">
      <div class="flex items-center gap-2 mb-1.5">
        <span class="text-xs font-medium text-secondary">Research Threads</span>
        <span class="text-xs text-muted font-mono">
          {active()} active · {completed()} done
        </span>
      </div>
      <div class="space-y-1">
        <For each={props.threads.slice(0, maxThreads())}>
          {thread => (
            <div class="flex items-center gap-1.5 text-xs">
              <span
                class={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${
                  thread.status === 'active'
                    ? `${STATUS_DOT_CLASS.active} animate-pulse`
                    : STATUS_DOT_CLASS.neutral
                }`}
              />
              <span
                class={`truncate flex-1 ${thread.status === 'active' ? 'text-primary' : 'text-muted'}`}
              >
                {thread.query}
              </span>
            </div>
          )}
        </For>
        <Show when={props.threads.length > maxThreads()}>
          <span class="text-xs text-muted pl-3">+{props.threads.length - maxThreads()} more</span>
        </Show>
      </div>
    </div>
  );
}

function FeatureCatalogPanel(props: {
  featureCatalog: FeatureCatalogSummary;
  size: CardSize;
}): JSX.Element {
  const fm = () => props.featureCatalog;
  const maxFeatures = () => (props.size === 'hero' ? 8 : props.size === 'expanded' ? 4 : 0);

  return (
    <div class="mt-2 pl-6">
      <div class="flex items-center gap-2 mb-1.5">
        <span class="text-xs font-medium text-secondary">Feature Catalog</span>
        <span class="text-xs text-muted font-mono">{fm().totalFeatures} features</span>
      </div>

      {/* Status breakdown bar */}
      <div class="flex items-center gap-1 mb-1.5">
        <Show when={fm().byStatus.completed > 0}>
          <div
            class="h-1.5 rounded-full bg-status-success"
            style={{ width: `${(fm().byStatus.completed / fm().totalFeatures) * 100}%` }}
          />
        </Show>
        <Show when={fm().byStatus.inProgress > 0}>
          <div
            class="h-1.5 rounded-full bg-status-active"
            style={{ width: `${(fm().byStatus.inProgress / fm().totalFeatures) * 100}%` }}
          />
        </Show>
        <Show when={fm().byStatus.approved > 0}>
          <div
            class="h-1.5 rounded-full bg-status-queued"
            style={{ width: `${(fm().byStatus.approved / fm().totalFeatures) * 100}%` }}
          />
        </Show>
        <Show when={fm().byStatus.proposed > 0}>
          <div
            class="h-1.5 rounded-full bg-bdr-interactive"
            style={{ width: `${(fm().byStatus.proposed / fm().totalFeatures) * 100}%` }}
          />
        </Show>
      </div>

      {/* Feature list (expanded/hero only) */}
      <Show when={maxFeatures() > 0}>
        <div class="space-y-0.5">
          <For each={fm().topFeatures.slice(0, maxFeatures())}>
            {f => (
              <div class="flex items-center gap-1.5 text-xs">
                <span class="text-muted font-mono w-5 text-right flex-shrink-0">{f.priority}</span>
                <span class="text-secondary truncate">{f.name}</span>
              </div>
            )}
          </For>
          <Show when={fm().topFeatures.length > maxFeatures()}>
            <span class="text-xs text-muted pl-6">
              +{fm().topFeatures.length - maxFeatures()} more
            </span>
          </Show>
        </div>
      </Show>
    </div>
  );
}

function MilestoneTimeline(props: { milestones: MilestoneInfo[]; size: CardSize }): JSX.Element {
  const maxItems = () => (props.size === 'hero' ? 10 : 5);

  return (
    <div class="mt-2 pl-6">
      <div class="text-xs font-medium text-secondary mb-1.5">Milestones</div>
      <div class="space-y-0.5">
        <For each={props.milestones.slice(0, maxItems())}>
          {m => (
            <div class="flex items-center gap-1.5 text-xs">
              <span
                class={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${STATUS_DOT_CLASS[statusTone(m.status)]} ${
                  m.status === 'in_progress' ? 'animate-pulse' : ''
                }`}
              />
              <span
                class={`truncate ${m.status === 'completed' ? 'text-muted line-through' : m.status === 'in_progress' ? 'text-primary' : 'text-muted'}`}
              >
                {m.name}
              </span>
            </div>
          )}
        </For>
        <Show when={props.milestones.length > maxItems()}>
          <span class="text-xs text-muted pl-3">+{props.milestones.length - maxItems()} more</span>
        </Show>
      </div>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

export function TaskCard(props: TaskCardProps): JSX.Element {
  const size = () => props.cardSize ?? 'compact';
  const phase = () => props.phase ?? 'implementation';
  const isTerminal = () => props.status === 'completed' || props.status === 'failed';
  const isHero = () => size() === 'hero';
  const isExpanded = () => size() === 'expanded';
  const isCompact = () => size() === 'compact';
  const hasNestedInteractiveControls = () => Boolean(props.onProgressClick || props.onStop);
  const headingId = () => `task-card-heading-${props.taskId.replace(/[^A-Za-z0-9_-]/g, '-')}`;
  const metaId = () => `task-card-meta-${props.taskId.replace(/[^A-Za-z0-9_-]/g, '-')}`;
  const statusLabel = () => STATUS_LABEL[props.status];

  const activateFromKeyboard: JSX.EventHandlerUnion<HTMLElement, KeyboardEvent> = event => {
    if (!props.onClick || event.currentTarget !== event.target) return;
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    props.onClick();
  };

  // Feedback is a chip on the card, not a tinted card (DASH-72).
  const borderClass = () =>
    sessionCardSurface({ waiting: props.inputState === 'blocked', status: props.status });

  const pct = () => {
    if (!props.progress || props.progress.total === 0) return 0;
    return Math.round((props.progress.completed / props.progress.total) * 100);
  };

  const activityLimit = () => (isHero() ? 8 : isExpanded() ? 5 : 3);

  const titleSize = () =>
    isHero()
      ? 'text-lg font-bold'
      : isExpanded()
        ? 'text-[15px] font-semibold'
        : 'text-[13px] font-semibold';

  const metaSize = () => (isHero() ? 'text-[13px]' : 'text-xs');

  return (
    <article
      class={`rounded-lg border transition-colors cursor-pointer ${borderClass()} ${
        isHero() ? 'px-6 py-5' : isExpanded() ? 'px-5 py-4' : 'px-4 py-3'
      } focus-visible:ring-2 focus-visible:ring-brand focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page focus-visible:outline-none`}
      style={{ ...(isTerminal() ? {} : { 'min-height': isHero() ? '200px' : '120px' }) }}
      onClick={() => props.onClick?.()}
      onKeyDown={activateFromKeyboard}
      role={props.onClick && !hasNestedInteractiveControls() ? 'button' : undefined}
      tabIndex={props.onClick ? 0 : undefined}
      aria-label={props.onClick ? `Open task ${statusLabel()}: ${props.title}` : undefined}
      aria-labelledby={!props.onClick ? headingId() : undefined}
      aria-describedby={metaId()}
      data-testid={`task-card-${props.taskId}`}
    >
      {/* Title row */}
      <div class={`flex items-start gap-2 ${isHero() ? 'mb-3' : 'mb-1.5'}`}>
        {/* The session card's status glyph (one card family, DASH-20). */}
        <CardStatusGlyph status={props.status} running={props.status === 'running'} />
        <h3
          id={headingId()}
          class={`${titleSize()} text-primary/90 leading-snug flex-1 ${isCompact() ? 'line-clamp-2' : ''}`}
        >
          {props.title}
        </h3>
      </div>

      <div
        id={metaId()}
        class={`flex min-w-0 flex-wrap items-center gap-1.5 pl-6 ${isHero() ? 'mb-3' : 'mb-1.5'}`}
      >
        <span
          aria-label={`Status: ${statusLabel()}`}
          class={`${metaSize()} rounded border px-1.5 py-0.5 font-medium ${statusPillClass(props.status)}`}
        >
          {statusLabel()}
        </span>
        <span class={`${metaSize()} min-w-0 truncate text-secondary`}>{props.agentName}</span>
        <Show when={props.elapsed}>
          <span class={`${metaSize()} font-mono text-muted`}>· {props.elapsed}</span>
        </Show>
        {/* The phase: one slot on every tier, the row's right end. */}
        <Show when={props.phase && !isTerminal()}>
          <PhaseChip phase={phase()} />
        </Show>
      </div>

      {/* Progress + milestone: the session card's progress row. */}
      <Show when={props.progress}>
        {progress => (
          <div class="mb-1.5 pl-6">
            <CardProgressRow
              percent={pct()}
              count={`${progress().completed}/${progress().total}`}
              label={props.currentMilestone}
              state={props.status === 'completed' ? 'done' : 'active'}
              wide={isHero()}
              onClick={props.onProgressClick}
            />
          </div>
        )}
      </Show>

      {/* Executive summary */}
      <Show when={props.executiveSummary}>
        <p
          class={`${isHero() ? 'text-[13px]' : 'text-xs'} text-secondary leading-relaxed mb-1.5 pl-6 ${isCompact() ? 'truncate' : ''}`}
        >
          {props.executiveSummary}
        </p>
      </Show>

      {/* Phase-specific panels (hero/expanded only) */}
      <Show when={!isCompact()}>
        {/* Research threads */}
        <Show when={props.researchThreads && props.researchThreads.length > 0}>
          <ResearchPanel threads={props.researchThreads!} size={size()} />
        </Show>

        {/* Feature catalog */}
        <Show when={props.featureCatalog}>
          <FeatureCatalogPanel featureCatalog={props.featureCatalog!} size={size()} />
        </Show>

        {/* Milestone timeline (implementation/review phase, expanded+) */}
        <Show
          when={
            props.milestones &&
            props.milestones.length > 0 &&
            (phase() === 'implementation' || phase() === 'review')
          }
        >
          <MilestoneTimeline milestones={props.milestones!} size={size()} />
        </Show>
      </Show>

      {/* Input state banner */}
      <Show when={props.inputState === 'blocked'}>
        <div
          class={`flex items-center gap-1.5 mb-1.5 ml-6 px-2 py-1 rounded bg-status-waiting-bg border border-status-waiting/25`}
        >
          <span class="w-1.5 h-1.5 rounded-full bg-status-waiting animate-pulse" />
          <span class={`${metaSize()} text-status-waiting-text font-medium`}>Needs input</span>
          <Show when={props.feedbackPreview}>
            <span class={`${metaSize()} text-status-waiting-text truncate flex-1`}>
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>
      <Show when={props.inputState === 'feedback'}>
        <div
          class={`flex items-center gap-1.5 mb-1.5 ml-6 px-2 py-1 rounded bg-brand-primary/8 border border-brand/15`}
        >
          <span class="w-1.5 h-1.5 rounded-full bg-brand-primary" />
          <span class={`${metaSize()} text-brand font-medium`}>Feedback</span>
          <Show when={props.feedbackPreview}>
            <span class={`${metaSize()} text-secondary truncate flex-1`}>
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>

      {/* Activity: the session card's rows (CardActivityRow). */}
      <Show when={props.activity.length > 0}>
        <div class={`pl-6 ${isHero() ? 'mt-3' : 'mt-1.5'} space-y-0.5`}>
          <For each={props.activity.slice(0, activityLimit())}>
            {line => <CardActivityRow text={line.text} kind={line.type} elapsed={line.elapsed} />}
          </For>
          <Show when={props.activity.length > activityLimit()}>
            <span class="pl-5 text-xs text-muted">
              +{props.activity.length - activityLimit()} more
            </span>
          </Show>
        </div>
      </Show>

      {/* Stop action */}
      <Show when={props.onStop && !isTerminal()}>
        <div class={`flex justify-end ${isHero() ? 'mt-3' : 'mt-1.5'}`}>
          <button
            onClick={e => {
              e.stopPropagation();
              props.onStop?.();
            }}
            class={`${SESSION_CARD_ACTION} ${SESSION_CARD_STOP}`}
          >
            Stop
          </button>
        </div>
      </Show>
    </article>
  );
}

export default TaskCard;

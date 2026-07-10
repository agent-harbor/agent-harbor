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
 */

import { Show, For, type JSX } from 'solid-js';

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

const TYPE_ICON: Record<ActivityLine['type'], string> = {
  thinking: '◐',
  tool: '$',
  file_edit: '±',
  read: '◎',
};

const TYPE_COLOR: Record<ActivityLine['type'], string> = {
  thinking: 'text-purple-400/80',
  tool: 'text-cyan-400/80',
  file_edit: 'text-green-400/80',
  read: 'text-blue-400/80',
};

const PHASE_LABEL: Record<TaskPhase, string> = {
  research: 'Research',
  planning: 'Planning',
  implementation: 'Implementation',
  review: 'Review',
  completed: 'Complete',
};

const PHASE_COLOR: Record<TaskPhase, string> = {
  research: 'text-violet-400 bg-violet-500/10 border-violet-500/20',
  planning: 'text-amber-400 bg-amber-500/10 border-amber-500/20',
  implementation: 'text-blue-400 bg-blue-500/10 border-blue-500/20',
  review: 'text-cyan-400 bg-cyan-500/10 border-cyan-500/20',
  completed: 'text-emerald-400 bg-emerald-500/10 border-emerald-500/20',
};

const STATUS_LABEL: Record<TaskCardProps['status'], string> = {
  running: 'Running',
  paused: 'Paused',
  completed: 'Completed',
  failed: 'Failed',
  queued: 'Queued',
};

const STATUS_CLASS: Record<TaskCardProps['status'], string> = {
  running: 'border-emerald-500/20 bg-emerald-500/10 text-emerald-300',
  paused: 'border-amber-500/20 bg-amber-500/10 text-amber-300',
  completed: 'border-emerald-500/20 bg-emerald-500/10 text-emerald-300',
  failed: 'border-red-500/25 bg-red-500/10 text-red-300',
  queued: 'border-gray-500/20 bg-gray-500/10 text-gray-300',
};

// =============================================================================
// Sub-components for phase-specific content
// =============================================================================

function ResearchPanel(props: { threads: ResearchThread[]; size: CardSize }): JSX.Element {
  const active = () => props.threads.filter(t => t.status === 'active').length;
  const completed = () => props.threads.filter(t => t.status === 'completed').length;
  const maxThreads = () => (props.size === 'hero' ? 6 : props.size === 'expanded' ? 4 : 2);

  return (
    <div class="mt-2 pl-4">
      <div class="flex items-center gap-2 mb-1.5">
        <span class="text-[10px] text-violet-400 font-medium">Research Threads</span>
        <span class="text-[10px] text-gray-500 font-mono">
          {active()} active · {completed()} done
        </span>
      </div>
      <div class="space-y-1">
        <For each={props.threads.slice(0, maxThreads())}>
          {thread => (
            <div class="flex items-center gap-1.5 text-[10px]">
              <span
                class={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${
                  thread.status === 'active' ? 'bg-violet-400 animate-pulse' : 'bg-gray-600'
                }`}
              />
              <span
                class={`truncate flex-1 ${thread.status === 'active' ? 'text-gray-300' : 'text-gray-500'}`}
              >
                {thread.query}
              </span>
            </div>
          )}
        </For>
        <Show when={props.threads.length > maxThreads()}>
          <span class="text-[10px] text-gray-600 pl-3">
            +{props.threads.length - maxThreads()} more
          </span>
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
    <div class="mt-2 pl-4">
      <div class="flex items-center gap-2 mb-1.5">
        <span class="text-[10px] text-amber-400 font-medium">Feature Catalog</span>
        <span class="text-[10px] text-gray-500 font-mono">{fm().totalFeatures} features</span>
      </div>

      {/* Status breakdown bar */}
      <div class="flex items-center gap-1 mb-1.5">
        <Show when={fm().byStatus.completed > 0}>
          <div
            class="h-1.5 rounded-full bg-emerald-400/60"
            style={{ width: `${(fm().byStatus.completed / fm().totalFeatures) * 100}%` }}
          />
        </Show>
        <Show when={fm().byStatus.inProgress > 0}>
          <div
            class="h-1.5 rounded-full bg-blue-400/60"
            style={{ width: `${(fm().byStatus.inProgress / fm().totalFeatures) * 100}%` }}
          />
        </Show>
        <Show when={fm().byStatus.approved > 0}>
          <div
            class="h-1.5 rounded-full bg-amber-400/60"
            style={{ width: `${(fm().byStatus.approved / fm().totalFeatures) * 100}%` }}
          />
        </Show>
        <Show when={fm().byStatus.proposed > 0}>
          <div
            class="h-1.5 rounded-full bg-gray-600/60"
            style={{ width: `${(fm().byStatus.proposed / fm().totalFeatures) * 100}%` }}
          />
        </Show>
      </div>

      {/* Feature list (expanded/hero only) */}
      <Show when={maxFeatures() > 0}>
        <div class="space-y-0.5">
          <For each={fm().topFeatures.slice(0, maxFeatures())}>
            {f => (
              <div class="flex items-center gap-1.5 text-[10px]">
                <span class="text-gray-500 font-mono w-5 text-right flex-shrink-0">
                  {f.priority}
                </span>
                <span class="text-gray-400 truncate">{f.name}</span>
              </div>
            )}
          </For>
          <Show when={fm().topFeatures.length > maxFeatures()}>
            <span class="text-[10px] text-gray-600 pl-6">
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
    <div class="mt-2 pl-4">
      <div class="text-[10px] text-blue-400 font-medium mb-1.5">Milestones</div>
      <div class="space-y-0.5">
        <For each={props.milestones.slice(0, maxItems())}>
          {m => (
            <div class="flex items-center gap-1.5 text-[10px]">
              <span
                class={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${
                  m.status === 'completed'
                    ? 'bg-emerald-400'
                    : m.status === 'in_progress'
                      ? 'bg-blue-400 animate-pulse'
                      : m.status === 'failed'
                        ? 'bg-red-400'
                        : 'bg-gray-600'
                }`}
              />
              <span
                class={`truncate ${m.status === 'completed' ? 'text-gray-500 line-through' : m.status === 'in_progress' ? 'text-gray-300' : 'text-gray-500'}`}
              >
                {m.name}
              </span>
            </div>
          )}
        </For>
        <Show when={props.milestones.length > maxItems()}>
          <span class="text-[10px] text-gray-600 pl-3">
            +{props.milestones.length - maxItems()} more
          </span>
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

  const borderClass = () => {
    if (props.inputState === 'blocked') return 'border-amber-500/25 bg-amber-500/[0.06]';
    if (props.inputState === 'feedback') return 'border-cyan-500/20 bg-cyan-500/[0.05]';
    if (props.status === 'failed')
      return 'border-white/[0.08] bg-white/[0.05] border-l-2 border-l-red-500/40';
    if (props.status === 'completed') return 'border-white/[0.06] bg-white/[0.03]';
    return 'border-white/[0.08] bg-white/[0.05]';
  };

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

  const metaSize = () => (isHero() ? 'text-[12px]' : isExpanded() ? 'text-[11px]' : 'text-[10px]');

  return (
    <article
      class={`rounded-lg border transition-colors hover:border-white/[0.14] cursor-pointer ${borderClass()} ${
        isHero() ? 'px-6 py-5' : isExpanded() ? 'px-5 py-4' : 'px-4 py-3'
      } focus-visible:ring-2 focus-visible:ring-cyan-400/70 focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page focus-visible:outline-none`}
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
      {/* Header: phase badge + elapsed (hero/expanded) */}
      <Show when={!isCompact() && props.phase && !isTerminal()}>
        <div class="flex items-center gap-2 mb-2">
          <span
            class={`text-[10px] font-medium px-2 py-0.5 rounded border ${PHASE_COLOR[phase()]}`}
          >
            {PHASE_LABEL[phase()]}
          </span>
          <Show when={props.elapsed}>
            <span class={`${metaSize()} text-gray-500 font-mono`}>{props.elapsed}</span>
          </Show>
        </div>
      </Show>

      {/* Title row */}
      <div class={`flex items-start gap-2 ${isHero() ? 'mb-3' : 'mb-1.5'}`}>
        <Show
          when={props.status !== 'completed'}
          fallback={
            <svg
              class={`${isHero() ? 'w-5 h-5' : 'w-4 h-4'} text-emerald-400 flex-shrink-0 mt-0.5`}
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2.5"
                d="M5 13l4 4L19 7"
              />
            </svg>
          }
        >
          <span
            class={`${isHero() ? 'w-2.5 h-2.5 mt-2' : 'w-2 h-2 mt-1.5'} rounded-full flex-shrink-0 ${
              props.status === 'running'
                ? 'bg-emerald-400 animate-pulse'
                : props.status === 'failed'
                  ? 'bg-red-400'
                  : props.status === 'paused'
                    ? 'bg-amber-400'
                    : 'bg-gray-500'
            }`}
          />
        </Show>
        <h3
          id={headingId()}
          class={`${titleSize()} text-primary/90 leading-snug flex-1 ${isCompact() ? 'line-clamp-2' : ''}`}
        >
          {props.title}
        </h3>
      </div>

      <div
        id={metaId()}
        class={`flex min-w-0 flex-wrap items-center gap-1.5 ${isHero() ? 'mb-3 pl-5' : 'mb-1.5 pl-4'}`}
      >
        <span
          aria-label={`Status: ${statusLabel()}`}
          class={`${metaSize()} rounded border px-1.5 py-0.5 font-medium ${STATUS_CLASS[props.status]}`}
        >
          {statusLabel()}
        </span>
        <span class={`${metaSize()} min-w-0 truncate text-white/40`}>{props.agentName}</span>
      </div>

      {/* Progress + milestone */}
      <Show when={props.progress}>
        <div class={`flex items-center gap-2 mb-1.5 ${isHero() ? 'pl-5' : 'pl-4'}`}>
          <Show
            when={props.onProgressClick}
            fallback={
              <div class="flex items-center gap-1.5">
                <div
                  class={`${isHero() ? 'w-24 h-2' : isExpanded() ? 'w-20 h-1.5' : 'w-16 h-1.5'} bg-white/[0.06] rounded-full overflow-hidden transition-colors`}
                >
                  <div class="h-full bg-blue-400/60 rounded-full" style={{ width: `${pct()}%` }} />
                </div>
                <span class={`${metaSize()} text-gray-500 font-mono tabular-nums`}>
                  {props.progress!.completed}/{props.progress!.total}
                </span>
              </div>
            }
          >
            <button
              onClick={e => {
                e.stopPropagation();
                props.onProgressClick?.();
              }}
              class="flex items-center gap-1.5 cursor-pointer group"
              title="View milestones & sessions"
            >
              <div
                class={`${isHero() ? 'w-24 h-2' : isExpanded() ? 'w-20 h-1.5' : 'w-16 h-1.5'} bg-white/[0.06] rounded-full overflow-hidden group-hover:bg-white/[0.1] transition-colors`}
              >
                <div class="h-full bg-blue-400/60 rounded-full" style={{ width: `${pct()}%` }} />
              </div>
              <span
                class={`${metaSize()} text-gray-500 group-hover:text-gray-400 font-mono tabular-nums`}
              >
                {props.progress!.completed}/{props.progress!.total}
              </span>
            </button>
          </Show>
          <Show when={props.currentMilestone}>
            <span class={`${metaSize()} text-gray-500 truncate`}>· {props.currentMilestone}</span>
          </Show>
          {/* Phase badge inline for compact */}
          <Show when={isCompact() && props.phase && !isTerminal()}>
            <span
              class={`text-[9px] font-medium px-1.5 py-px rounded border ml-auto ${PHASE_COLOR[phase()]}`}
            >
              {PHASE_LABEL[phase()]}
            </span>
          </Show>
        </div>
      </Show>

      {/* Executive summary */}
      <Show when={props.executiveSummary}>
        <p
          class={`${isHero() ? 'text-[13px]' : 'text-[11px]'} text-gray-400 leading-relaxed mb-1.5 ${isHero() ? 'pl-5' : 'pl-4'} ${isCompact() ? 'truncate' : ''}`}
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
          class={`flex items-center gap-1.5 mb-1.5 ${isHero() ? 'ml-5' : 'ml-4'} px-2 py-1 rounded bg-amber-500/8 border border-amber-500/15`}
        >
          <span class="w-1.5 h-1.5 rounded-full bg-amber-400 animate-pulse" />
          <span class={`${metaSize()} text-amber-400 font-medium`}>Needs input</span>
          <Show when={props.feedbackPreview}>
            <span class={`${metaSize()} text-amber-300/60 truncate flex-1`}>
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>
      <Show when={props.inputState === 'feedback'}>
        <div
          class={`flex items-center gap-1.5 mb-1.5 ${isHero() ? 'ml-5' : 'ml-4'} px-2 py-1 rounded bg-cyan-500/8 border border-cyan-500/15`}
        >
          <span class="w-1.5 h-1.5 rounded-full bg-cyan-400" />
          <span class={`${metaSize()} text-cyan-400 font-medium`}>Feedback</span>
          <Show when={props.feedbackPreview}>
            <span class={`${metaSize()} text-cyan-300/60 truncate flex-1`}>
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>

      {/* Activity */}
      <Show when={props.activity.length > 0}>
        <div
          class={`${isHero() ? 'mt-3 pl-5' : 'mt-1.5 pl-4'} ${isHero() ? 'space-y-1' : 'space-y-0.5'}`}
        >
          <For each={props.activity.slice(0, activityLimit())}>
            {line => (
              <div class={`flex items-center gap-1.5 ${metaSize()} leading-snug`}>
                <span class={`w-3.5 text-center flex-shrink-0 font-mono ${TYPE_COLOR[line.type]}`}>
                  {TYPE_ICON[line.type]}
                </span>
                <span class="text-gray-400 truncate flex-1">{line.text}</span>
                <span class="text-gray-500 flex-shrink-0 font-mono tabular-nums w-8 text-right">
                  {line.elapsed}
                </span>
              </div>
            )}
          </For>
          <Show when={props.activity.length > activityLimit()}>
            <span class={`${metaSize()} text-gray-600 pl-5`}>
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
            class={`${metaSize()} text-gray-300 hover:text-red-400 cursor-pointer px-2.5 py-0.5 rounded bg-white/[0.05] hover:bg-red-500/15 border border-white/[0.12] hover:border-red-500/25 transition-colors`}
          >
            Stop
          </button>
        </div>
      </Show>
    </article>
  );
}

export default TaskCard;

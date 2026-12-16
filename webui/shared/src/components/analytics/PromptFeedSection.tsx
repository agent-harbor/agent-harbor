/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PromptFeedSection component (Platform-Analytics PM3).
 *
 * Renders the per-user prompt feed appended to the global Analytics screen when
 * it is scoped to a selected user: that user's authored messages (task prompts,
 * follow-up instructions, feedback responses) across all their sessions/tasks,
 * for human review of prompting quality. The reviewed user's message is shown
 * PROMINENTLY (full text, primary visual weight); surrounding agent
 * responses/activity are shown as SECONDARY, de-emphasized context. Each item
 * links into its session activity timeline and Task Details, and the feed can be
 * filtered by project, time range, and agent/model.
 *
 * There is deliberately NO automated prompt-quality scoring — the feed surfaces
 * raw material for human judgment only, so this component renders NO
 * verdict/score/rating.
 *
 * Pure view: all semantic state comes from the `prompt-feed-view-vm` ViewModel
 * (`buildPromptFeedView` / `filterPromptFeed`); this component only maps that
 * state to layout + styling. It is rendered ONLY on the commercial deployment
 * for an AUTHORIZED reviewer — the caller wraps it in the `promptFeed`
 * platform-capability + `canReviewPromptFeed` guards, so it is absent in
 * open-source deployments and for unauthorized viewers.
 */

import { For, Show, createMemo, createSignal } from 'solid-js';

import {
  filterPromptFeed,
  type PromptFeedFilter,
  type PromptFeedView,
} from '../../viewmodel/prompt-feed-view-vm.js';
import { format, t } from '../../l10n';

export interface PromptFeedSectionProps {
  /** The derived prompt-feed view (from `buildPromptFeedView`). */
  view: PromptFeedView;
}

const card = 'rounded-xl border border-bdr-subtle bg-surface-card p-4';

/** Human label for the authored-content kind. */
function kindLabel(kind: string): string {
  switch (kind) {
    case 'task_prompt':
      return format(t`Task prompt`);
    case 'follow_up':
      return format(t`Follow-up`);
    case 'feedback_response':
      return format(t`Feedback response`);
    default:
      // An unknown kind is a server key: shown as-is.
      return kind;
  }
}

export const PromptFeedSection = (props: PromptFeedSectionProps) => {
  const [projectId, setProjectId] = createSignal<string | undefined>(undefined);
  const [agent, setAgent] = createSignal<string | undefined>(undefined);
  const [model, setModel] = createSignal<string | undefined>(undefined);
  const [fromTs, setFromTs] = createSignal<string | undefined>(undefined);
  const [toTs, setToTs] = createSignal<string | undefined>(undefined);

  const filter = createMemo<PromptFeedFilter>(() => {
    // Only include facets that are actively set (exactOptionalPropertyTypes: an
    // absent field must be omitted, not set to `undefined`).
    const f: PromptFeedFilter = {};
    const p = projectId();
    if (p !== undefined) f.projectId = p;
    const a = agent();
    if (a !== undefined) f.agent = a;
    const m = model();
    if (m !== undefined) f.model = m;
    const from = fromTs();
    if (from !== undefined) f.fromTs = from;
    const to = toTs();
    if (to !== undefined) f.toTs = to;
    return f;
  });

  const items = createMemo(() => filterPromptFeed(props.view, filter()));

  // '' resets the facet to "no filter"; any other value narrows the feed.
  const toFacet = (v: string): string | undefined => (v === '' ? undefined : v);

  return (
    <div class="flex flex-col gap-4" data-testid="prompt-feed">
      <div class="flex items-center justify-between">
        <h2 class="text-base font-bold text-heading">{format(t`Prompt feed`)}</h2>
        <span class="text-xs text-muted" dir="ltr" data-testid="prompt-feed-user">
          {props.view.userId}
        </span>
      </div>

      {/* Filters: project, agent/model, time range. */}
      <div class="flex flex-wrap gap-2" data-testid="prompt-feed-filters">
        <Show when={props.view.facets.projects.length > 0}>
          <select
            class="rounded-lg bg-surface-hover px-2 py-1 text-xs text-heading"
            data-testid="prompt-feed-filter-project"
            value={projectId() ?? ''}
            onChange={e => setProjectId(toFacet(e.currentTarget.value))}
          >
            <option value="">{format(t`All projects`)}</option>
            <For each={props.view.facets.projects}>
              {p => <option value={p.value}>{p.label}</option>}
            </For>
          </select>
        </Show>
        <Show when={props.view.facets.agents.length > 0}>
          <select
            class="rounded-lg bg-surface-hover px-2 py-1 text-xs text-heading"
            data-testid="prompt-feed-filter-agent"
            value={agent() ?? ''}
            onChange={e => setAgent(toFacet(e.currentTarget.value))}
          >
            <option value="">{format(t`All agents`)}</option>
            <For each={props.view.facets.agents}>
              {a => <option value={a.value}>{a.label}</option>}
            </For>
          </select>
        </Show>
        <Show when={props.view.facets.models.length > 0}>
          <select
            class="rounded-lg bg-surface-hover px-2 py-1 text-xs text-heading"
            data-testid="prompt-feed-filter-model"
            value={model() ?? ''}
            onChange={e => setModel(toFacet(e.currentTarget.value))}
          >
            <option value="">{format(t`All models`)}</option>
            <For each={props.view.facets.models}>
              {m => <option value={m.value}>{m.label}</option>}
            </For>
          </select>
        </Show>
        <input
          type="date"
          class="rounded-lg bg-surface-hover px-2 py-1 text-xs text-heading"
          data-testid="prompt-feed-filter-from"
          value={fromTs() ?? ''}
          onChange={e => setFromTs(toFacet(e.currentTarget.value))}
        />
        <input
          type="date"
          class="rounded-lg bg-surface-hover px-2 py-1 text-xs text-heading"
          data-testid="prompt-feed-filter-to"
          value={toTs() ?? ''}
          onChange={e => setToTs(toFacet(e.currentTarget.value))}
        />
      </div>

      <ul class="flex flex-col gap-3">
        <For
          each={items()}
          fallback={
            <li class="text-xs text-muted" data-testid="prompt-feed-empty">
              {format(t`No authored messages in scope.`)}
            </li>
          }
        >
          {item => (
            <li class={card} data-testid="prompt-feed-item" data-item-id={item.id}>
              <div class="mb-1 flex items-center justify-between">
                <span class="text-xs font-semibold uppercase tracking-wide text-brand-primary">
                  {kindLabel(item.kind)}
                </span>
                <span class="text-xs text-muted">{item.authoredAt}</span>
              </div>

              {/* PRIMARY: the reviewed user's authored message, full text. */}
              <p
                class="whitespace-pre-wrap text-base font-semibold text-heading"
                dir="auto"
                data-testid="prompt-feed-item-text"
              >
                {item.text}
              </p>

              {/* SECONDARY, de-emphasized: surrounding agent activity. */}
              <Show when={item.context.length > 0}>
                <ul
                  class="mt-2 space-y-1 border-s-2 border-bdr-subtle ps-3 text-xs text-muted"
                  data-testid="prompt-feed-item-context"
                >
                  <For each={item.context}>
                    {ctx => (
                      <li
                        dir="auto"
                        data-testid="prompt-feed-context-entry"
                        data-context-kind={ctx.kind}
                      >
                        {ctx.summary}
                      </li>
                    )}
                  </For>
                </ul>
              </Show>

              {/* Exploration: links into the session timeline + Task Details. */}
              <div class="mt-2 flex gap-3 text-xs">
                <a
                  class="text-brand-primary underline"
                  data-testid="prompt-feed-item-session-link"
                  href={item.links.sessionTimelineRoute}
                >
                  {format(t`Session timeline`)}
                </a>
                <a
                  class="text-brand-primary underline"
                  data-testid="prompt-feed-item-task-link"
                  href={item.links.taskDetailsRoute}
                >
                  {format(t`Task Details`)}
                </a>
              </div>
            </li>
          )}
        </For>
      </ul>
    </div>
  );
};

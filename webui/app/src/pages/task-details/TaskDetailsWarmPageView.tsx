/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Renders every task details page the cache keeps mounted
 * (specs/WebUI-Task-Details-Page.md, TDP-AREQ1). The page on screen keeps its
 * layout (`display: contents`, as if the wrapper were not there); a warm page is
 * removed from layout, the tab order and the accessibility tree (`hidden`,
 * `inert`, `aria-hidden`), so choosing Next only flips these attributes.
 */

import { ErrorBoundary, For, Suspense, createEffect } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { TaskDetailsLoadingPageView, TaskDetailsPageView } from './TaskDetailsPageView';
import type { TaskDetailsPagesVM } from './task-details-pages-vm';

/** Keeps `hidden` and `inert` on the element while `warm()` is true. Set as attributes, which every browser reflects. */
function warmWhen(warm: () => boolean): (element: HTMLElement) => void {
  return element =>
    createEffect(() => {
      element.toggleAttribute('hidden', warm());
      element.toggleAttribute('inert', warm());
    });
}

/**
 * One page. Its ViewModel is built here, below the page's own `<Suspense>`: a
 * resource registers with the boundary that is above it when it is created, so a
 * ViewModel built outside would register its resources with the app's root
 * boundary (`<Suspense>` with no fallback in app.tsx), and every reload of any
 * page's data would blank the whole app.
 */
function WarmEntry(props: { vm: TaskDetailsPagesVM; id: string }) {
  const page = props.vm.pageFor(props.id);
  return <TaskDetailsPageView vm={page} />;
}

/**
 * What a page shows when it failed twice: the error stays in this page (never the app's
 * boundary), with a way to build the page again. The first failure is retried by itself.
 */
function TaskDetailsPageFailed(props: { id: string; error: unknown; retry: () => void }) {
  return (
    <div
      class="flex flex-1 flex-col items-center justify-center gap-3 p-8 text-center"
      role="alert"
      data-testid="task-details-page-failed"
      data-session-id={props.id}
    >
      <p class="text-sm text-secondary">{format(t`This page could not be shown.`)}</p>
      <p class="max-w-prose text-xs text-muted">
        {String((props.error as Error)?.message ?? props.error)}
      </p>
      <button
        type="button"
        class="rounded border border-bdr px-3 py-1 text-sm hover:bg-surface-hover"
        data-testid="task-details-page-retry"
        onClick={props.retry}
      >
        {format(t`Try again`)}
      </button>
    </div>
  );
}

export function TaskDetailsWarmPageView(props: { vm: TaskDetailsPagesVM }) {
  // Keyed on the item's id (TDP-AREQ14): each id has its own page, so no
  // resource, terminal or timeline of one session can linger in another
  // (`resource.latest` keeps the previous value while the next one loads).
  // App-level state, such as the sidebar's session list, lives in the services
  // and survives. (`For` over ids, not a keyed `Show`: the keyed `Show` tracks
  // the page's own reads and rebuilds it in a loop.)
  return (
    <For each={props.vm.entries()}>
      {id => {
        const shown = () => props.vm.isShown(id);
        let failures = 0;
        return (
          <div
            class={shown() ? 'contents' : undefined}
            data-testid="warm-item"
            data-session-id={id}
            aria-hidden={shown() ? undefined : 'true'}
            ref={warmWhen(() => !shown())}
          >
            {/* One page failing must never take the app down (the root boundary): this page
                is built again once by itself, then offers "Try again". */}
            <ErrorBoundary
              fallback={(error, reset) => {
                if (failures < 1) {
                  failures += 1;
                  console.error(`Task page ${id} failed; building it again`, error);
                  queueMicrotask(reset);
                  return shown() ? <TaskDetailsLoadingPageView taskId={id} /> : null;
                }
                return (
                  <TaskDetailsPageFailed
                    id={id}
                    error={error}
                    retry={() => {
                      failures = 0;
                      reset();
                    }}
                  />
                );
              }}
            >
              <Suspense fallback={shown() ? <TaskDetailsLoadingPageView taskId={id} /> : null}>
                <WarmEntry vm={props.vm} id={id} />
              </Suspense>
            </ErrorBoundary>
          </div>
        );
      }}
    </For>
  );
}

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

import { For, Suspense, createEffect } from 'solid-js';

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
        return (
          <div
            class={shown() ? 'contents' : undefined}
            data-testid="warm-item"
            data-session-id={id}
            aria-hidden={shown() ? undefined : 'true'}
            ref={warmWhen(() => !shown())}
          >
            <Suspense fallback={shown() ? <TaskDetailsLoadingPageView taskId={id} /> : null}>
              <WarmEntry vm={props.vm} id={id} />
            </Suspense>
          </div>
        );
      }}
    </For>
  );
}

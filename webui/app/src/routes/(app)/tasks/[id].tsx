/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Details Page route. The page itself is `TaskDetailsPageView` driven by
 * `createTaskDetailsPageVM` (specs/WebUI-Testing-Architecture.md, WTA-AREQ3 and
 * WTA-AREQ8); this module only builds the ViewModel for the route's task and
 * renders the View, so Storybook renders the very same page.
 */

import { useParams } from '@solidjs/router';
import { For, Suspense } from 'solid-js';

import { createTaskDetailsPageVM } from '../../../pages/task-details/task-details-page-vm';
import {
  TaskDetailsLoadingState,
  TaskDetailsPageView,
} from '../../../pages/task-details/TaskDetailsPageView';

export default function TaskDetailsPage() {
  const params = useParams();
  return (
    <Suspense fallback={<TaskDetailsLoadingState taskId={params['id']} />}>
      {/*
        Keyed on the route's id (TDP-AREQ14): a navigation to another task
        builds a fresh page, so no resource, terminal or timeline of the first
        session can linger through the router's transition
        (`resource.latest` keeps the previous value while the next one loads).
        That lets Prev/Next be a client-side route change instead of a document
        reload. App-level state, such as the sidebar's session list, lives
        outside this key and survives it. (`For` over a one-element array, not a
        keyed `Show`: the keyed `Show` tracks the page's own reads and rebuilds
        it in a loop.)
      */}
      <For each={[params['id']]}>
        {() => <TaskDetailsPageView vm={createTaskDetailsPageVM()} />}
      </For>
    </Suspense>
  );
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Details Page route. The page itself is `TaskDetailsPageView` driven by
 * `createTaskDetailsPageVM` (specs/WebUI-Testing-Architecture.md, WTA-AREQ3,
 * WTA-AREQ4 and WTA-AREQ8); this module only obtains the page's services (the
 * live ones, unless a provider supplies others), builds the ViewModel for the
 * route's task and renders the View, so Storybook renders the very same page
 * over fake services.
 */

import { useParams } from '@solidjs/router';
import { For, Suspense } from 'solid-js';

import { useTaskDetailsServices } from '../../../pages/task-details/services-context';
import { createTaskDetailsPageVM } from '../../../pages/task-details/task-details-page-vm';
import {
  TaskDetailsLoadingPageView,
  TaskDetailsPageView,
} from '../../../pages/task-details/TaskDetailsPageView';

export default function TaskDetailsPage() {
  const params = useParams();
  const services = useTaskDetailsServices();
  return (
    <Suspense fallback={<TaskDetailsLoadingPageView taskId={params['id']} />}>
      {/*
        Keyed on the route's id (TDP-AREQ14): a navigation to another task
        builds a fresh page, so no resource, terminal or timeline of the first
        session can linger through the router's transition
        (`resource.latest` keeps the previous value while the next one loads).
        That lets Prev/Next be a client-side route change instead of a document
        reload. App-level state, such as the sidebar's session list, lives in
        the services and survives this key. (`For` over a one-element array, not
        a keyed `Show`: the keyed `Show` tracks the page's own reads and
        rebuilds it in a loop.)
      */}
      <For each={[params['id']]}>
        {() => <TaskDetailsPageView vm={createTaskDetailsPageVM(services)} />}
      </For>
    </Suspense>
  );
}

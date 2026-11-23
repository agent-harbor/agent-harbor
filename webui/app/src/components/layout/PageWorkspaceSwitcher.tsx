/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace switcher as the first crumb of a page's breadcrumb (the task
 * page, the home and conversation pages; operator, 2026-11-18: "a workspace
 * selector … the first item on the breadcrumbs"), followed by the crumbs'
 * chevron. Its data comes from the page's services
 * (`WorkspaceSwitcherServices`); without any it shows the default workspace,
 * named after `fallbackName` when the page knows the workspace's name.
 * In the `workspace-counts` top-bar layout (TopBarLayoutContext, TOP-60) the
 * crumb also shows the current workspace's issue and AREQ counters.
 */

import { Show, type JSX } from 'solid-js';

import { WorkspaceSwitcher } from './WorkspaceSwitcher';
import { useTopBarLayout } from '../../contexts/TopBarLayoutContext';
import {
  resolveWorkspaces,
  type WorkspaceSwitcherServices,
} from '../../viewmodel/workspace-switcher-services';

export interface PageWorkspaceSwitcherProps {
  services?: WorkspaceSwitcherServices | undefined;
  /** The workspace's name as the page knows it (the task's workspace). */
  fallbackName?: string | undefined;
  /** Draws the chevron that leads to the next crumb. */
  separator?: boolean;
}

export function PageWorkspaceSwitcher(props: PageWorkspaceSwitcherProps): JSX.Element {
  const resolved = () => resolveWorkspaces(props.services, props.fallbackName);
  const layout = useTopBarLayout();
  return (
    <>
      <WorkspaceSwitcher
        compact
        workspaces={resolved().workspaces}
        currentWorkspace={resolved().current}
        {...(props.services?.onSwitch ? { onSwitch: props.services.onSwitch } : {})}
        {...(props.services?.templatePicker
          ? { templatePicker: props.services.templatePicker }
          : {})}
        {...(props.services?.loadIndexSummary
          ? { loadIndexSummary: props.services.loadIndexSummary }
          : {})}
        inlineCounts={layout() === 'workspace-counts'}
      />
      <Show when={props.separator}>
        <svg
          class="hidden h-3 w-3 flex-none text-muted sm:block"
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
          data-testid="breadcrumb-separator"
        >
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
        </svg>
      </Show>
    </>
  );
}

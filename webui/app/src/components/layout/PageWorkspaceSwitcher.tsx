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
 * The crumb also shows the current workspace's issue and AREQ counters
 * (TOP-60).
 */

import { Show, type JSX } from 'solid-js';

import { WorkspaceSwitcher } from './WorkspaceSwitcher';
import {
  DEFAULT_WORKSPACE,
  resolveWorkspaces,
  type WorkspaceSwitcherServices,
} from '../../viewmodel/workspace-switcher-services';

export interface PageWorkspaceSwitcherProps {
  services?: WorkspaceSwitcherServices | undefined;
  /** The workspace's name as the page knows it (the task's workspace). */
  fallbackName?: string | undefined;
  /** Draws the chevron that leads to the next crumb. */
  separator?: boolean;
  /**
   * The id of the workspace the page is about, when it need not be the
   * selected one (a workspace's index page, WSIX-AREQ8): the crumb names it,
   * the popup keeps the selection. Not in the list: named by its id.
   */
  pageWorkspaceId?: string | undefined;
}

export function PageWorkspaceSwitcher(props: PageWorkspaceSwitcherProps): JSX.Element {
  const resolved = () => resolveWorkspaces(props.services, props.fallbackName);
  const shown = () => {
    const id = props.pageWorkspaceId;
    if (id === undefined) return undefined;
    return (
      resolved().workspaces.find(w => w.id === id) ?? {
        ...DEFAULT_WORKSPACE,
        id,
        name: id,
        slug: id,
        isDefault: false,
      }
    );
  };
  return (
    <>
      <WorkspaceSwitcher
        compact
        workspaces={resolved().workspaces}
        currentWorkspace={resolved().current}
        shownWorkspace={shown()}
        {...(props.services?.onSwitch ? { onSwitch: props.services.onSwitch } : {})}
        {...(props.services?.templatePicker
          ? { templatePicker: props.services.templatePicker }
          : {})}
        {...(props.services?.loadIndexSummary
          ? { loadIndexSummary: props.services.loadIndexSummary }
          : {})}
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

export interface PageTitleCrumbsProps {
  services?: WorkspaceSwitcherServices | undefined;
  /** The page's title, the crumb after the workspace (`h1`). */
  title: JSX.Element;
  /** What follows the title (metadata, a link), truncated with it. */
  children?: JSX.Element;
  /** The workspace the page is about, when it need not be the selected one (WSIX-AREQ8). */
  pageWorkspaceId?: string | undefined;
}

/**
 * The crumbs of a page that is not about one branch (the home and
 * conversation pages, the workspace index): the workspace item, its chevron,
 * and the page's title. One definition, so these pages' bars cannot drift.
 */
export function PageTitleCrumbs(props: PageTitleCrumbsProps): JSX.Element {
  return (
    <div class="flex min-w-0 items-center gap-2">
      <div class="flex flex-none items-center gap-1">
        <PageWorkspaceSwitcher
          services={props.services}
          pageWorkspaceId={props.pageWorkspaceId}
          separator
        />
      </div>
      <h1 class="min-w-0 truncate text-sm font-semibold text-heading">{props.title}</h1>
      {props.children}
    </div>
  );
}

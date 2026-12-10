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
 * (TOP-60). A page about one workspace (its index pages) names that one in
 * the crumb, with its counters, without changing the selected workspace
 * (specs/Workspace-Index.md, WSIX-AREQ8).
 */

import { Show, type JSX } from 'solid-js';

import { WorkspaceSwitcher } from './WorkspaceSwitcher';
import {
  pageWorkspace,
  resolveWorkspaces,
  type WorkspaceSwitcherServices,
} from '../../viewmodel/workspace-switcher-services';

export interface PageWorkspaceSwitcherProps {
  services?: WorkspaceSwitcherServices | undefined;
  /** The workspace's name as the page knows it (the task's workspace). */
  fallbackName?: string | undefined;
  /** Draws the chevron that leads to the next crumb. */
  separator?: boolean;
  /** The workspace the page is about, named in the crumb (WSIX-AREQ8); absent: the current one. */
  workspaceId?: string | undefined;
}

export function PageWorkspaceSwitcher(props: PageWorkspaceSwitcherProps): JSX.Element {
  const resolved = () => resolveWorkspaces(props.services, props.fallbackName);
  return (
    <>
      <WorkspaceSwitcher
        compact
        workspaces={resolved().workspaces}
        currentWorkspace={resolved().current}
        crumbWorkspace={
          props.workspaceId === undefined
            ? undefined
            : pageWorkspace(resolved().workspaces, props.workspaceId)
        }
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
  /** The workspace the page is about (its index pages, WSIX-AREQ8); absent: the current one. */
  workspaceId?: string | undefined;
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
          workspaceId={props.workspaceId}
          separator
        />
      </div>
      <h1 class="min-w-0 truncate text-sm font-semibold text-heading">{props.title}</h1>
      {props.children}
    </div>
  );
}

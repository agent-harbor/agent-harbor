/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin pages' breadcrumb: Admin, then the given items, the last one the
 * current page (no link).
 */

import { A } from '@solidjs/router';
import { For, Show, type JSX } from 'solid-js';

export interface AdminCrumb {
  label: string;
  /** Absent: the current page. */
  href?: string;
}

function Chevron(): JSX.Element {
  return (
    <svg class="h-5 w-5 text-secondary" fill="currentColor" viewBox="0 0 20 20" aria-hidden="true">
      <path
        fill-rule="evenodd"
        d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
        clip-rule="evenodd"
      />
    </svg>
  );
}

export function AdminBreadcrumb(props: { items: AdminCrumb[] }): JSX.Element {
  return (
    <nav class="flex" aria-label="Breadcrumb">
      <ol class="inline-flex items-center space-x-1 md:space-x-3">
        <li class="inline-flex items-center">
          <A
            href="/admin"
            class="inline-flex items-center text-sm font-medium text-secondary hover:text-primary"
          >
            Admin
          </A>
        </li>
        <For each={props.items}>
          {item => (
            <li {...(item.href === undefined ? { 'aria-current': 'page' as const } : {})}>
              <div class="flex items-center">
                <Chevron />
                <Show
                  when={item.href}
                  fallback={
                    <span class="ml-1 text-sm font-medium text-primary md:ml-2">{item.label}</span>
                  }
                >
                  {href => (
                    <A
                      href={href()}
                      class="ml-1 text-sm font-medium text-secondary hover:text-primary md:ml-2"
                    >
                      {item.label}
                    </A>
                  )}
                </Show>
              </div>
            </li>
          )}
        </For>
      </ol>
    </nav>
  );
}

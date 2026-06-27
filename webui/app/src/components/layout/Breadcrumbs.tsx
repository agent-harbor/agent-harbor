/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show } from 'solid-js';
import { A } from '@solidjs/router';

import { useBreadcrumbs } from '../../contexts/BreadcrumbContext.jsx';

export const Breadcrumbs = () => {
  const { breadcrumbs } = useBreadcrumbs();

  const crumbClass = (isLast: boolean) => `
    block min-w-0 truncate transition-colors
    ${isLast ? 'max-w-[18rem]' : 'max-w-[10rem]'}
  `;

  return (
    <div class="flex min-w-0 flex-1 justify-center px-3">
      <Show when={breadcrumbs().length > 0}>
        <nav
          class="flex min-w-0 max-w-full items-center space-x-1 overflow-hidden text-xs text-muted"
          aria-label="Breadcrumb"
        >
          <For each={breadcrumbs()}>
            {(crumb, index) => (
              <>
                {index() > 0 && <span class="mx-1 flex-shrink-0 text-muted">/</span>}
                {crumb.href ? (
                  <A
                    href={crumb.href}
                    title={crumb.label}
                    class={`${crumbClass(index() === breadcrumbs().length - 1)} hover:text-brand hover:underline`}
                  >
                    {crumb.label}
                  </A>
                ) : crumb.onClick ? (
                  <button
                    onClick={crumb.onClick}
                    title={crumb.label}
                    class={`${crumbClass(index() === breadcrumbs().length - 1)} hover:text-brand hover:underline`}
                  >
                    {crumb.label}
                  </button>
                ) : (
                  <span
                    title={crumb.label}
                    class={`${crumbClass(index() === breadcrumbs().length - 1)} font-medium text-primary`}
                  >
                    {crumb.label}
                  </span>
                )}
              </>
            )}
          </For>
        </nav>
      </Show>
    </div>
  );
};

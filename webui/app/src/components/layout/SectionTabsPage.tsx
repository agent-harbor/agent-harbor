/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A sectioned area of the app (the tenant Portal, the Admin plane) inside the
 * app frame: the area's label above a row of the app's underline tabs, one
 * link per section page, then the page. The same header as Settings, Arena
 * and Leaderboard (the small uppercase label, the `.tab` row), so these areas
 * look like the rest of the app (specs/Design-System/WebUI/portal-and-admin.md).
 * The page's title is the top bar's `h1`; the label here is an `h2`.
 */

import { A } from '@solidjs/router';
import { For, Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { NavItem, NavSection } from '../../lib/nav-registry';

export interface SectionTabsPageProps {
  /** The area's name ("Portal", "Admin"): the header's label. */
  label: string;
  /** The area's sections (nav-registry), already filtered by capability. */
  sections: NavSection[];
  /** Whether an item is the current page. */
  isActive: (item: NavItem) => boolean;
  /** The id of the page's scroll container (the e2e suites address it). */
  contentId?: string;
  children: JSX.Element;
}

/**
 * The current page among `sections` for `pathname`: an exact item on its own
 * path, else the item with the longest matching prefix (`/portal` is a prefix
 * of every portal path).
 */
export function activeSectionItem(sections: NavSection[], pathname: string): NavItem | undefined {
  let best: NavItem | undefined;
  for (const item of sections.flatMap(section => section.items)) {
    const matches = item.exact
      ? pathname === item.href
      : pathname === item.href || pathname.startsWith(`${item.href}/`);
    if (matches && (!best || item.href.length > best.href.length)) best = item;
  }
  return best;
}

export function SectionTabsPage(props: SectionTabsPageProps): JSX.Element {
  return (
    <div class="flex h-full flex-col">
      <div class="border-b border-bdr px-gutter-page">
        <h2 class="pt-4 pb-2 text-xs font-semibold uppercase tracking-wide text-secondary">
          {props.label}
        </h2>
        <nav
          // The first tab's underline starts at the page gutter, the content's
          // left edge (Design-System.md, "Insets and gutters").
          class="flex gap-1 overflow-x-auto"
          aria-label={(() => {
            const area = props.label;
            return format(
              t({
                comment: 'area: the name of a sectioned area of the app, e.g. Portal or Admin',
              })`${area} sections`,
            );
          })()}
          data-testid="section-tabs"
        >
          <For each={props.sections}>
            {(section, index) => (
              <div
                class="flex flex-none items-center gap-1"
                role="group"
                aria-label={section.title ?? props.label}
              >
                {/* A titled section follows a gap and its title, so the groups
                    (Organization, Billing, Compute) stay apparent (no divider
                    bar: the title separates them). The
                    title is the area label's small uppercase eyebrow, not a
                    tab: muted, 11 px, never underlined or clickable. */}
                <Show when={section.title}>
                  {title => (
                    <>
                      <Show when={index() > 0}>
                        <span class="w-4 flex-none" aria-hidden="true" />
                      </Show>
                      <span
                        class="cursor-default pe-1 text-[11px] font-semibold tracking-wide text-muted uppercase select-none"
                        aria-hidden="true"
                        data-testid="section-tabs-group-title"
                      >
                        {title()}
                      </span>
                    </>
                  )}
                </Show>
                <For each={section.items}>
                  {item => (
                    <A
                      href={item.href}
                      class="tab"
                      aria-current={props.isActive(item) ? 'page' : undefined}
                    >
                      {item.name}
                    </A>
                  )}
                </For>
              </div>
            )}
          </For>
        </nav>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto p-gutter-page" id={props.contentId}>
        {props.children}
      </div>
    </div>
  );
}

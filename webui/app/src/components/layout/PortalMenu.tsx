/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PortalMenu: the home screen's way to every portal page
 * (specs/WebUI-PRD.md § "Portal navigation from the home screen",
 * Account-Limits-Dashboard AL47).
 *
 * A disclosure navigation menu, the WAI-ARIA Authoring Practices pattern for
 * a site's navigation links (https://www.w3.org/WAI/ARIA/apg/patterns/disclosure/examples/disclosure-navigation/):
 * a button with `aria-expanded` and `aria-controls` shows or hides a panel of
 * ordinary links. The entries stay links (not `role="menuitem"`), so a
 * browser can open one in a new tab and a screen reader announces them as
 * links. The keyboard behaviour adds the arrow keys of a menu button
 * (https://www.w3.org/WAI/ARIA/apg/patterns/menu-button/) on top:
 *
 * - Enter or Space on the button toggles the panel (native button click).
 * - ArrowDown / ArrowUp on the button open it and focus the first / last link.
 * - In the panel, ArrowDown / ArrowUp move between links (wrapping), Home and
 *   End go to the first and last.
 * - Escape closes the panel and returns focus to the button.
 * - Tabbing out of the menu, clicking outside it or following a link closes it,
 *   and so does any other change of route (browser Back, a redirect): the
 *   `(app)` layout keeps one top bar mounted across `/`, `/analytics` and
 *   `/settings`, so the menu would otherwise stay open over the next page.
 *
 * The entries are the caller's: `Navbar` passes the nav registry's
 * `getHomePortalNavSections`, already gated by the deployment's capabilities.
 */

import { A, useLocation } from '@solidjs/router';
import { createEffect, createSignal, createUniqueId, For, on, onCleanup, Show } from 'solid-js';

import type { NavSection } from '../../lib/nav-registry';

export interface PortalMenuProps {
  /** The sections to list, already filtered for the current capabilities. */
  sections: NavSection[];
  /** Whether `href` is the current page (marks it `aria-current="page"`). */
  isActive: (href: string) => boolean;
}

/** The test id of a portal page's entry in the menu, from its `href`. */
function portalMenuEntryTestId(href: string): string {
  return `nav-portal-menu-${href.replace(/^\/portal\/?/, '') || 'home'}`;
}

export const PortalMenu = (props: PortalMenuProps) => {
  const [isOpen, setIsOpen] = createSignal(false);
  const panelId = `portal-menu-${createUniqueId()}`;
  let root: HTMLDivElement | undefined;
  let button: HTMLButtonElement | undefined;
  let panel: HTMLDivElement | undefined;

  const links = (): HTMLAnchorElement[] =>
    panel ? Array.from(panel.querySelectorAll<HTMLAnchorElement>('a[href]')) : [];

  // Closes on a pointer press outside the menu. Registered only while the
  // panel is open, so a closed menu costs no document listener.
  const onDocumentPointerDown = (event: PointerEvent) => {
    if (root && event.target instanceof Node && !root.contains(event.target)) close();
  };

  const open = () => {
    if (isOpen()) return;
    setIsOpen(true);
    document.addEventListener('pointerdown', onDocumentPointerDown);
  };

  const close = (options: { focusButton?: boolean } = {}) => {
    if (isOpen()) {
      setIsOpen(false);
      document.removeEventListener('pointerdown', onDocumentPointerDown);
    }
    if (options.focusButton) button?.focus();
  };

  onCleanup(() => document.removeEventListener('pointerdown', onDocumentPointerDown));

  // Any navigation closes the menu, not only a click on one of its entries.
  // `defer` skips the first run, so mounting the menu does not close it.
  const location = useLocation();
  createEffect(
    on(
      () => location.pathname,
      () => close(),
      { defer: true },
    ),
  );

  /** Focuses the link at `index`, wrapping around both ends. */
  const focusLink = (index: number) => {
    const all = links();
    if (all.length === 0) return;
    all[((index % all.length) + all.length) % all.length]!.focus();
  };

  const onButtonKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      open();
      // Solid renders the panel synchronously when `isOpen` changes.
      focusLink(event.key === 'ArrowDown' ? 0 : -1);
    } else if (event.key === 'Escape' && isOpen()) {
      event.preventDefault();
      close({ focusButton: true });
    }
  };

  const onPanelKeyDown = (event: KeyboardEvent) => {
    const all = links();
    const current = all.indexOf(document.activeElement as HTMLAnchorElement);
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        focusLink(current + 1);
        break;
      case 'ArrowUp':
        event.preventDefault();
        focusLink(current < 0 ? -1 : current - 1);
        break;
      case 'Home':
        event.preventDefault();
        focusLink(0);
        break;
      case 'End':
        event.preventDefault();
        focusLink(-1);
        break;
      case 'Escape':
        event.preventDefault();
        close({ focusButton: true });
        break;
    }
  };

  // Focus leaving the whole menu (Tab past the last link, Shift+Tab before the
  // button) closes it, so a closed-looking menu never holds hidden focus.
  const onFocusOut = (event: FocusEvent) => {
    const next = event.relatedTarget;
    if (next instanceof Node && root?.contains(next)) return;
    if (next === null) return; // focus went to the page itself (e.g. a click on a non-focusable area)
    close();
  };

  return (
    <div class="relative" ref={root} onFocusOut={onFocusOut}>
      <button
        ref={button}
        type="button"
        class={`
          inline-flex items-center gap-1 rounded-lg px-2 py-2 font-mono text-sm font-medium
          transition-all duration-200 sm:px-4
          focus-visible:ring-2 focus-visible:ring-cyan-400
          focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
        `}
        classList={{
          'bg-surface-hover text-heading': isOpen(),
          'text-secondary hover:text-heading hover:bg-surface-hover/50': !isOpen(),
        }}
        aria-expanded={isOpen()}
        aria-controls={panelId}
        aria-label="Portal pages"
        title="Portal pages"
        data-testid="nav-portal-menu"
        onClick={() => (isOpen() ? close() : open())}
        onKeyDown={onButtonKeyDown}
      >
        <svg
          class="h-4 w-4"
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M4 6h16M4 12h16M4 18h16"
          />
        </svg>
        <span class="hidden md:inline">Portal</span>
        <svg
          class={`h-3 w-3 transition-transform duration-200 ${isOpen() ? 'rotate-180' : ''}`}
          fill="none"
          viewBox="0 0 24 24"
          stroke="currentColor"
          stroke-width="2"
          aria-hidden="true"
        >
          <path stroke-linecap="round" stroke-linejoin="round" d="M19 9l-7 7-7-7" />
        </svg>
      </button>

      <Show when={isOpen()}>
        <div
          ref={panel}
          id={panelId}
          class="absolute right-0 top-full z-50 mt-1 max-h-[70vh] w-64 max-w-[calc(100vw-1.5rem)] overflow-y-auto rounded-lg border border-bdr-subtle bg-surface-page py-1 shadow-lg"
          data-testid="nav-portal-menu-panel"
          onKeyDown={onPanelKeyDown}
        >
          <For each={props.sections}>
            {section => {
              const headingId = `${panelId}-${createUniqueId()}`;
              return (
                <div class={section.title ? 'mt-1 border-t border-bdr-subtle pt-1' : ''}>
                  <Show when={section.title}>
                    <p
                      id={headingId}
                      class="px-3 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-wider text-muted"
                    >
                      {section.title}
                    </p>
                  </Show>
                  <ul
                    class="py-0.5"
                    {...(section.title
                      ? { 'aria-labelledby': headingId }
                      : { 'aria-label': 'Portal' })}
                  >
                    <For each={section.items}>
                      {item => (
                        <li>
                          <A
                            href={item.href}
                            class="flex items-center gap-3 px-3 py-2 font-mono text-sm transition-colors duration-150 focus:outline-none focus-visible:bg-surface-hover focus-visible:text-heading"
                            classList={{
                              'bg-surface-hover text-heading': props.isActive(item.href),
                              'text-secondary hover:bg-surface-hover/50 hover:text-heading':
                                !props.isActive(item.href),
                            }}
                            aria-current={props.isActive(item.href) ? 'page' : undefined}
                            data-testid={portalMenuEntryTestId(item.href)}
                            onClick={() => close()}
                          >
                            <svg
                              class="h-4 w-4 shrink-0"
                              fill="none"
                              stroke="currentColor"
                              viewBox="0 0 24 24"
                              aria-hidden="true"
                            >
                              <path
                                stroke-linecap="round"
                                stroke-linejoin="round"
                                stroke-width="2"
                                d={item.icon}
                              />
                            </svg>
                            <span class="truncate">{item.name}</span>
                          </A>
                        </li>
                      )}
                    </For>
                  </ul>
                </div>
              );
            }}
          </For>
        </div>
      </Show>
    </div>
  );
};

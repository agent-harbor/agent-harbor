/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HamburgerMenu: the top bar's way to every navigation destination
 * (specs/WebUI-Task-Details-Page.md, TDP-AREQ6 and TDP-AREQ8). It replaces the
 * "Agent Harbor" label; Portal, Account limits, Analytics and Settings live here
 * instead of taking room in the bar.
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
 * `getAppMenuSections`, already gated by the deployment's capabilities.
 *
 * Below them is the theme picker (top-bar.md TOP-64): a "Theme" row that
 * shows the current choice and expands, in place, the list of themes
 * (specs/Design-System/Themes.md) after "System (dark/light)", the default;
 * the chosen one is checked (`aria-pressed`). A pick applies and saves the
 * personal setting `ui.theme` at once and keeps the menu open, so the next
 * theme can be tried. The row and the themes are in the same arrow-key order
 * as the links.
 */

import { A, useLocation } from '@solidjs/router';
import { createEffect, createSignal, createUniqueId, For, on, onCleanup, Show } from 'solid-js';

import type { NavSection } from '../../lib/nav-registry';
import { useTheme } from '../../contexts/ThemeContext';
import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import {
  SYSTEM_THEME_LABEL,
  THEMES,
  themeInfo,
  themeLabel,
  type ThemeSetting,
} from '@agent-harbor/webui-shared/lib/themes';

export interface HamburgerMenuProps {
  /** The sections to list, already filtered for the current capabilities. */
  sections: NavSection[];
  /** Whether `href` is the current page (marks it `aria-current="page"`). */
  isActive: (href: string) => boolean;
}

/** The test id of a destination's entry in the menu, from its `href`. */
function menuEntryTestId(href: string): string {
  return `nav-menu-${href.replace(/^\//, '') || 'dashboard'}`;
}

export const HamburgerMenu = (props: HamburgerMenuProps) => {
  const [isOpen, setIsOpen] = createSignal(false);
  const panelId = `hamburger-menu-${createUniqueId()}`;
  let root: HTMLDivElement | undefined;
  let button: HTMLButtonElement | undefined;
  let panel: HTMLDivElement | undefined;

  const { selection, setSetting } = useTheme();
  const [themesOpen, setThemesOpen] = createSignal(false);
  const themeChoices: { value: ThemeSetting; label: string }[] = [
    { value: 'system', label: SYSTEM_THEME_LABEL },
    ...THEMES.map(theme => ({ value: theme.id, label: themeLabel(theme) })),
  ];
  const settingName = () => {
    const current = selection();
    return current === 'system' ? 'System' : themeInfo(current).name;
  };

  /** The panel's entries in arrow-key order: the links, the Theme row and its themes. */
  const links = (): HTMLElement[] =>
    panel ? Array.from(panel.querySelectorAll<HTMLElement>('a[href], button.popup-item')) : [];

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
      setThemesOpen(false);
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
    const current = all.indexOf(document.activeElement as HTMLElement);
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
          inline-flex items-center gap-1 rounded-lg px-2 py-2 text-sm font-medium sm:px-4
          ${barIconToneClass()} ${isOpen() ? 'bg-surface-hover text-heading' : ''}
        `}
        aria-expanded={isOpen()}
        aria-controls={panelId}
        aria-label="Menu"
        title="Menu"
        data-testid="nav-hamburger-menu"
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
      </button>

      <Show when={isOpen()}>
        <div
          ref={panel}
          id={panelId}
          class="popup-surface popup-list absolute left-0 top-full z-50 mt-1 max-h-[70vh] w-64 max-w-[calc(100vw-1rem)] overflow-y-auto"
          data-testid="nav-hamburger-menu-panel"
          onKeyDown={onPanelKeyDown}
        >
          <For each={props.sections}>
            {section => {
              const headingId = `${panelId}-${createUniqueId()}`;
              return (
                <div class={section.title ? 'popup-divider mx-0' : ''}>
                  <Show when={section.title}>
                    <p id={headingId} class="popup-section-label">
                      {section.title}
                    </p>
                  </Show>
                  <ul
                    {...(section.title
                      ? { 'aria-labelledby': headingId }
                      : { 'aria-label': 'Navigation' })}
                  >
                    <For each={section.items}>
                      {item => (
                        <li>
                          <A
                            href={item.href}
                            class="popup-item"
                            aria-current={props.isActive(item.href) ? 'page' : undefined}
                            data-testid={menuEntryTestId(item.href)}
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
          <div class="popup-divider mx-0">
            <button
              type="button"
              class="popup-item"
              aria-expanded={themesOpen()}
              data-testid="nav-menu-theme"
              onClick={() => setThemesOpen(!themesOpen())}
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
                  d="M7 21a4 4 0 01-4-4V5a2 2 0 012-2h4a2 2 0 012 2v12a4 4 0 01-4 4zm0 0h12a2 2 0 002-2v-4a2 2 0 00-2-2h-2.343M11 7.343l1.657-1.657a2 2 0 012.828 0l2.829 2.829a2 2 0 010 2.828l-8.486 8.485M7 17h.01"
                />
              </svg>
              <span class="flex-1 truncate">Theme</span>
              <span class="popup-item-meta truncate" data-testid="nav-menu-theme-current">
                {settingName()}
              </span>
              <svg
                class={`h-3.5 w-3.5 shrink-0 text-secondary transition-transform ${themesOpen() ? 'rotate-90' : ''}`}
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M9 5l7 7-7 7"
                />
              </svg>
            </button>
            <Show when={themesOpen()}>
              <ul aria-label="Theme" data-testid="nav-menu-theme-list">
                <For each={themeChoices}>
                  {choice => (
                    <li>
                      <button
                        type="button"
                        class="popup-item pl-8"
                        aria-pressed={selection() === choice.value}
                        data-testid={`nav-menu-theme-${choice.value}`}
                        onClick={() => setSetting(choice.value)}
                      >
                        <span class="flex-1 truncate">{choice.label}</span>
                        <span class="flex h-4 w-4 flex-none items-center justify-center">
                          <Show when={selection() === choice.value}>
                            <svg
                              class="h-4 w-4 text-brand-primary"
                              fill="none"
                              viewBox="0 0 24 24"
                              stroke="currentColor"
                              stroke-width="2"
                              aria-hidden="true"
                            >
                              <path
                                stroke-linecap="round"
                                stroke-linejoin="round"
                                d="M5 13l4 4L19 7"
                              />
                            </svg>
                          </Show>
                        </span>
                      </button>
                    </li>
                  )}
                </For>
              </ul>
            </Show>
          </div>
        </div>
      </Show>
    </div>
  );
};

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
 * Below them is the theme picker (top-bar.md TOP-64): a "Theme ▸" row that
 * shows the current choice and opens a cascading submenu beside the panel,
 * the WAI-ARIA menu pattern (https://www.w3.org/WAI/ARIA/apg/patterns/menubar/):
 * the row has `aria-haspopup="menu"` and `aria-expanded`; the submenu is a
 * `role="menu"` of `menuitemradio` items (the chosen one `aria-checked`),
 * "System (dark/light)" first, then every theme of
 * specs/Design-System/Themes.md, each with a live sample of the UI in that
 * theme (ThemePreview), two columns read top to bottom.
 *
 * - Hovering the row, a click, Enter, Space or → on it opens the submenu; a
 *   click, Enter, Space or → also moves focus to the checked item. Hovering
 *   another entry of the panel closes it.
 * - In the submenu ↑ / ↓ move (wrapping, down each column), Home / End go to
 *   the first and last; Enter or Space picks the theme, which applies and
 *   saves the personal setting `ui.theme` at once and keeps the submenu open,
 *   so the next one can be tried; ← or Escape closes it and returns focus to
 *   the row; Tab closes the whole menu.
 * - Where the submenu does not fit beside the panel on either side (a narrow
 *   screen, `submenuPosition`), it opens in place below the row instead, one
 *   column, with the same items and keys.
 */

import { A, useLocation } from '@solidjs/router';
import {
  createEffect,
  createSignal,
  createUniqueId,
  For,
  on,
  onCleanup,
  Show,
  type JSX,
} from 'solid-js';

import type { NavSection } from '../../lib/nav-registry';
import { useTheme } from '../../contexts/ThemeContext';
import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import {
  submenuPosition,
  type SubmenuPosition,
} from '@agent-harbor/webui-shared/lib/popup-position';
import {
  resolveTheme,
  SYSTEM_THEME_LABEL,
  THEMES,
  themeInfo,
  themeLabel,
  type ThemeSetting,
} from '@agent-harbor/webui-shared/lib/themes';
import { ThemePreview, THEME_PREVIEW_WIDTH_PX } from '../common/ThemePreview';

export interface HamburgerMenuProps {
  /** The sections to list, already filtered for the current capabilities. */
  sections: NavSection[];
  /** Whether `href` is the current page (marks it `aria-current="page"`). */
  isActive: (href: string) => boolean;
}

/** A theme item's inline padding (p-1.5) around its preview, both sides. */
const THEME_ITEM_PAD_PX = 12;
/** The submenu's width beside the panel: two columns of items, the gap, the list inset and border. */
export const THEME_SUBMENU_WIDTH_PX = 2 * (THEME_PREVIEW_WIDTH_PX + THEME_ITEM_PAD_PX) + 4 + 8 + 2;
/** The list's inset above the first item (.popup-list), so it lines up with the row. */
const POPUP_LIST_INSET_PX = 4;
/** How long the pointer may cross other entries on its way into the submenu. */
const SUBMENU_CLOSE_DELAY_MS = 250;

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
  const submenuId = `${panelId}-themes`;
  let themeRow: HTMLButtonElement | undefined;
  let submenu: HTMLDivElement | undefined;
  const [themesOpen, setThemesOpen] = createSignal(false);
  /** Where the open submenu sits beside the panel; `undefined`: in place (a narrow screen). */
  const [placement, setPlacement] = createSignal<SubmenuPosition | undefined>();
  const themeChoices: {
    value: ThemeSetting;
    label: string;
    name: string;
    inspiredBy?: string;
  }[] = [
    { value: 'system', label: SYSTEM_THEME_LABEL, name: SYSTEM_THEME_LABEL },
    ...THEMES.map(theme => ({
      value: theme.id,
      label: themeLabel(theme),
      name: theme.name,
      ...('inspiredBy' in theme ? { inspiredBy: theme.inspiredBy } : {}),
    })),
  ];
  const settingName = () => {
    const current = selection();
    return current === 'system' ? 'System' : themeInfo(current).name;
  };

  /** The panel's entries in arrow-key order: the links and the Theme row. */
  const links = (): HTMLElement[] =>
    panel
      ? Array.from(
          panel.querySelectorAll<HTMLElement>(
            "a[href], button.popup-item:not([role='menuitemradio'])",
          ),
        )
      : [];
  /** The submenu's theme items, in arrow-key order. */
  const themeItems = (): HTMLElement[] =>
    submenu ? Array.from(submenu.querySelectorAll<HTMLElement>("[role='menuitemradio']")) : [];

  let closeTimer: ReturnType<typeof setTimeout> | undefined;
  const cancelCloseTimer = () => {
    if (closeTimer !== undefined) clearTimeout(closeTimer);
    closeTimer = undefined;
  };
  onCleanup(cancelCloseTimer);

  /** The submenu's place beside the panel, or `undefined` when it does not fit there. */
  const place = () =>
    themeRow && panel
      ? submenuPosition(themeRow, panel, THEME_SUBMENU_WIDTH_PX, {
          inset: POPUP_LIST_INSET_PX,
          ...(submenu && placement() ? { height: submenu.offsetHeight } : {}),
        })
      : undefined;

  /** Opens the submenu (beside the panel, or in place); `focus` moves focus to the checked theme. */
  const openThemes = (options: { focus: boolean }) => {
    cancelCloseTimer();
    if (!themesOpen()) {
      setPlacement(place());
      setThemesOpen(true);
      // Measured now that it is drawn: moved up if it would leave the viewport.
      if (placement()) setPlacement(place());
    }
    if (options.focus) {
      const items = themeItems();
      (items.find(item => item.getAttribute('aria-checked') === 'true') ?? items[0])?.focus();
    }
  };

  const closeThemes = (options: { focusRow?: boolean } = {}) => {
    cancelCloseTimer();
    setThemesOpen(false);
    setPlacement(undefined);
    if (options.focusRow) themeRow?.focus();
  };

  /** The submenu's style beside the panel, relative to the menu's root. */
  const besideStyle = (): JSX.CSSProperties => {
    const at = placement();
    const origin = root?.getBoundingClientRect();
    if (!at || !origin) return {};
    return {
      left: `${at.left - origin.left}px`,
      top: `${at.top - origin.top}px`,
      width: `${THEME_SUBMENU_WIDTH_PX}px`,
      'max-height': `${at.maxHeight}px`,
    };
  };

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
      closeThemes();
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

  const onThemeRowKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'ArrowRight') {
      event.preventDefault();
      event.stopPropagation();
      openThemes({ focus: true });
    }
  };

  // Hovering the row opens the submenu beside the panel (not in place, which
  // would move the rows under the pointer); hovering another entry closes it,
  // after a moment, so the pointer can cross entries on its way in.
  const onPanelPointerOver = (event: PointerEvent) => {
    if (event.pointerType === 'touch') return;
    const entry = (event.target as Element | null)?.closest?.('.popup-item');
    if (!entry) return;
    if (entry === themeRow) {
      if (!themesOpen() && place()) openThemes({ focus: false });
      else cancelCloseTimer();
    } else if (themesOpen() && placement() && closeTimer === undefined) {
      closeTimer = setTimeout(() => {
        closeTimer = undefined;
        closeThemes();
      }, SUBMENU_CLOSE_DELAY_MS);
    }
  };

  const onSubmenuKeyDown = (event: KeyboardEvent) => {
    const items = themeItems();
    const current = items.indexOf(document.activeElement as HTMLElement);
    const focusItem = (index: number) =>
      items[((index % items.length) + items.length) % items.length]?.focus();
    let handled = true;
    switch (event.key) {
      case 'ArrowDown':
        focusItem(current + 1);
        break;
      case 'ArrowUp':
        focusItem(current < 0 ? -1 : current - 1);
        break;
      case 'Home':
        focusItem(0);
        break;
      case 'End':
        focusItem(-1);
        break;
      case 'ArrowLeft':
      case 'Escape':
        closeThemes({ focusRow: true });
        break;
      case 'Enter':
      case ' ':
        (document.activeElement as HTMLElement | null)?.click();
        break;
      case 'Tab':
        close({ focusButton: true });
        break;
      default:
        handled = false;
    }
    if (handled) {
      event.preventDefault();
      event.stopPropagation();
    }
  };

  /** The submenu, beside the panel or in place: one item per choice, each with its preview. */
  const ThemeSubmenu = (menuProps: { beside: boolean }) => {
    const rows = Math.ceil(themeChoices.length / 2);
    return (
      <div
        ref={submenu}
        id={submenuId}
        role="menu"
        aria-label="Theme"
        aria-orientation="vertical"
        class={
          menuProps.beside
            ? 'popup-surface popup-list absolute z-50 grid gap-1 overflow-y-auto'
            : 'grid gap-1 py-1 pl-6'
        }
        style={
          menuProps.beside
            ? {
                ...besideStyle(),
                'grid-template-rows': `repeat(${rows}, auto)`,
                'grid-auto-flow': 'column',
                'grid-auto-columns': `${THEME_PREVIEW_WIDTH_PX + THEME_ITEM_PAD_PX}px`,
              }
            : {}
        }
        data-testid="nav-menu-theme-list"
        data-placement={menuProps.beside ? placement()?.side : 'inline'}
        onKeyDown={onSubmenuKeyDown}
        onPointerEnter={cancelCloseTimer}
      >
        <For each={themeChoices}>
          {choice => (
            <button
              type="button"
              role="menuitemradio"
              tabindex="-1"
              aria-checked={selection() === choice.value}
              aria-label={choice.label}
              class="popup-item flex-col items-start gap-1 p-1.5"
              style={{ width: `${THEME_PREVIEW_WIDTH_PX + THEME_ITEM_PAD_PX}px` }}
              data-testid={`nav-menu-theme-${choice.value}`}
              onClick={() => setSetting(choice.value)}
            >
              <span class="flex w-full min-w-0 items-center gap-1.5">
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
                      <path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7" />
                    </svg>
                  </Show>
                </span>
                <span class="truncate">{choice.name}</span>
                <Show when={choice.inspiredBy}>
                  <span class="popup-item-meta ml-auto truncate">{choice.inspiredBy}</span>
                </Show>
              </span>
              <ThemePreview
                theme={choice.value === 'system' ? resolveTheme('system') : choice.value}
              />
            </button>
          )}
        </For>
      </div>
    );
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
          onPointerOver={onPanelPointerOver}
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
              ref={themeRow}
              type="button"
              class="popup-item"
              aria-haspopup="menu"
              aria-expanded={themesOpen()}
              aria-controls={themesOpen() ? submenuId : undefined}
              data-testid="nav-menu-theme"
              onClick={() => (themesOpen() ? closeThemes() : openThemes({ focus: true }))}
              onKeyDown={onThemeRowKeyDown}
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
                class={`h-3.5 w-3.5 shrink-0 text-secondary transition-transform ${themesOpen() && !placement() ? 'rotate-90' : ''}`}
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
            <Show when={themesOpen() && !placement()}>
              <ThemeSubmenu beside={false} />
            </Show>
          </div>
        </div>
      </Show>
      <Show when={isOpen() && themesOpen() && placement()}>
        <ThemeSubmenu beside={true} />
      </Show>
    </div>
  );
};

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ThemeList: the one list of theme choices (specs/Design-System/Themes.md
 * THM-5), shown by the hamburger menu's Theme submenu (top-bar.md TOP-64) and
 * by the Settings page's General tab (settings.md SET-51). "System
 * (dark/light)" first, then every theme of `THEMES`; each item is the theme's
 * name, the editor scheme it is modelled on as muted meta text (for System,
 * the theme it shows now: "→ Graphite"), a leading
 * brand check on the chosen one, and a live `ThemePreview` of the UI in that
 * theme.
 *
 * Both read and write the same state, `useTheme()` (the personal setting
 * `ui.theme`), so a choice in one is checked in the other at once. A choice
 * applies the theme immediately and saves it.
 *
 * Two layouts, two ARIA patterns (https://www.w3.org/WAI/ARIA/apg/):
 *
 * - `menu`: the items of a `role="menu"` are `menuitemradio`s
 *   (`aria-checked`), not tabbable (the host focuses one); ↑/↓ move
 *   (wrapping), Home/End go to the first and last, Enter or Space picks.
 *   Other keys (←, Escape, Tab) go to the host's `onKeyDown`. The host lays
 *   the items out (class, style).
 * - `page`: a `role="radiogroup"` of `radio`s in a grid of preview cards,
 *   one tab stop (the checked card, roving tabindex); every arrow key moves
 *   to the previous or next card (wrapping) and chooses it, Home/End the
 *   first and last; Space chooses the focused card; a click chooses.
 */

import { For, Show, splitProps, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { useTheme } from '../../contexts/ThemeContext';
import {
  resolveTheme,
  SYSTEM_THEME_LABEL,
  THEMES,
  themeInfo,
  themeLabel,
  type ThemeId,
  type ThemeSetting,
} from '@agent-harbor/webui-shared/lib/themes';
import { ThemePreview, THEME_PREVIEW_WIDTH_PX } from './ThemePreview';

/** An item's inline padding (p-1.5) around its preview, both sides. */
export const THEME_ITEM_PAD_PX = 12;
/** An item's width: the preview and its padding. */
export const THEME_ITEM_WIDTH_PX = THEME_PREVIEW_WIDTH_PX + THEME_ITEM_PAD_PX;

interface ThemeChoice {
  value: ThemeSetting;
  /** The accessible name: "Fjord (Nord-inspired)". */
  label: string;
  name: string;
  inspiredBy?: string;
}

/**
 * Every choice, in the order both lists show them. A function, not a module
 * constant: the labels are read when a list renders, so they follow a locale
 * change (specs/Localization.md § WebUI).
 */
export function themeChoices(): readonly ThemeChoice[] {
  return [
    { value: 'system', label: SYSTEM_THEME_LABEL, name: SYSTEM_THEME_LABEL },
    ...THEMES.map(theme => ({
      value: theme.id,
      label: themeLabel(theme),
      name: theme.name,
      ...('inspiredBy' in theme ? { inspiredBy: theme.inspiredBy } : {}),
    })),
  ];
}

/** How many choices the lists show (the system choice plus one per theme). */
export const THEME_CHOICE_COUNT = THEMES.length + 1;

export type ThemeListLayout = 'menu' | 'page';

export interface ThemeListProps
  extends Omit<JSX.HTMLAttributes<HTMLDivElement>, 'role' | 'onKeyDown' | 'ref'> {
  layout: ThemeListLayout;
  /** The items' test ids are `<prefix>-<choice>` (`nav-menu-theme-fjord`). */
  itemTestIdPrefix: string;
  ref?: HTMLDivElement | ((el: HTMLDivElement) => void) | undefined;
  /** Keys the list does not handle itself (in a menu: ←, Escape, Tab). */
  onKeyDown?: (event: KeyboardEvent) => void;
}

export function ThemeList(props: ThemeListProps) {
  const [local, rest] = splitProps(props, [
    'layout',
    'itemTestIdPrefix',
    'ref',
    'onKeyDown',
    'class',
  ]);
  const { selection, setSetting, setting, theme } = useTheme();
  /** What `system` shows now (the theme on screen while it is the setting, so an OS change follows). */
  const systemTheme = (): ThemeId => (setting() === 'system' ? theme() : resolveTheme('system'));
  const isMenu = () => local.layout === 'menu';
  let list: HTMLDivElement | undefined;

  const items = (): HTMLElement[] =>
    list ? Array.from(list.querySelectorAll<HTMLElement>('[data-theme-choice]')) : [];

  const onKeyDown = (event: KeyboardEvent) => {
    const all = items();
    const current = all.indexOf(document.activeElement as HTMLElement);
    /** Focuses the item at `index` (wrapping); on a page, also chooses it. */
    const go = (index: number) => {
      const item = all[((index % all.length) + all.length) % all.length];
      if (!item) return;
      if (!isMenu()) setSetting(item.dataset['themeChoice'] as ThemeSetting);
      item.focus();
    };
    const previous = () => go(current < 0 ? -1 : current - 1);
    let handled = true;
    switch (event.key) {
      case 'ArrowDown':
        go(current + 1);
        break;
      case 'ArrowUp':
        previous();
        break;
      case 'ArrowRight':
        if (isMenu()) handled = false;
        else go(current + 1);
        break;
      case 'ArrowLeft':
        if (isMenu()) handled = false;
        else previous();
        break;
      case 'Home':
        go(0);
        break;
      case 'End':
        go(-1);
        break;
      case 'Enter':
        if (isMenu()) (document.activeElement as HTMLElement | null)?.click();
        else handled = false;
        break;
      case ' ':
        (document.activeElement as HTMLElement | null)?.click();
        break;
      default:
        handled = false;
    }
    if (handled) {
      event.preventDefault();
      event.stopPropagation();
    } else {
      local.onKeyDown?.(event);
    }
  };

  return (
    <div
      {...rest}
      ref={el => {
        list = el;
        if (typeof local.ref === 'function') local.ref(el);
      }}
      role={isMenu() ? 'menu' : 'radiogroup'}
      aria-orientation={isMenu() ? 'vertical' : undefined}
      class={isMenu() ? (local.class ?? '') : `grid gap-3 ${local.class ?? ''}`}
      style={
        isMenu()
          ? rest.style
          : {
              'grid-template-columns': `repeat(auto-fill, ${THEME_ITEM_WIDTH_PX + 2}px)`,
              ...(typeof rest.style === 'object' ? rest.style : {}),
            }
      }
      onKeyDown={onKeyDown}
    >
      <For each={themeChoices()}>
        {choice => {
          const checked = () => selection() === choice.value;
          /** The meta text: the editor scheme, or for `system` the theme it shows now ("→ Graphite"). */
          const meta = () => {
            if (choice.value !== 'system') return choice.inspiredBy;
            const name = themeInfo(systemTheme()).name;
            return format(
              t({
                comment:
                  'name: the theme the System setting shows now; the arrow reads "currently"',
              })`→ ${name}`,
            );
          };
          return (
            <button
              type="button"
              role={isMenu() ? 'menuitemradio' : 'radio'}
              tabindex={isMenu() || !checked() ? '-1' : '0'}
              aria-checked={checked()}
              aria-label={choice.label}
              // A page card is the one frame (settings.md SET-51): the name row
              // on the card's inset, the preview full bleed under it (clipped
              // by the card's corners, no frame of its own), the choice the
              // card's brand edge and tint.
              class={
                isMenu()
                  ? 'popup-item flex-col items-start gap-1 p-1.5'
                  : `focus-visible-ring flex flex-col items-stretch overflow-hidden rounded-lg border text-start text-[13px] text-primary transition-colors ${
                      checked()
                        ? 'border-brand-primary bg-[color-mix(in_oklab,var(--brand-primary)_12%,transparent)] shadow-[inset_0_0_0_1px_var(--brand-primary)]'
                        : 'border-bdr hover:bg-surface-hover'
                    }`
              }
              style={isMenu() ? { width: `${THEME_ITEM_WIDTH_PX}px` } : {}}
              data-theme-choice={choice.value}
              data-testid={`${local.itemTestIdPrefix}-${choice.value}`}
              onClick={() => setSetting(choice.value)}
            >
              <span
                class="flex w-full min-w-0 items-center gap-1.5"
                classList={{ 'px-1.5 py-1.5': !isMenu() }}
              >
                <span class="flex h-4 w-4 flex-none items-center justify-center">
                  <Show when={checked()}>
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
                <Show when={meta()}>
                  <span class="popup-item-meta ms-auto truncate">{meta()}</span>
                </Show>
              </span>
              <ThemePreview
                theme={choice.value === 'system' ? systemTheme() : choice.value}
                {...(isMenu() ? { class: 'rounded-md' } : {})}
              />
            </button>
          );
        }}
      </For>
    </div>
  );
}

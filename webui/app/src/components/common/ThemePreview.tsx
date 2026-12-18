/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ThemePreview: a small live sample of the UI drawn in one theme
 * (top-bar.md TOP-64, specs/Design-System/Themes.md), whatever theme the page
 * shows. The theme is scoped to the sample: `data-theme="<id>"` on its frame,
 * plus the `light` class for a light-based theme, which app.css's theme
 * blocks also key on below the root. Inside, the sample reads the raw tokens
 * (`var(--surface-card)`, the `.btn`, `.input` and `.chip` classes), because
 * the Tailwind colour utilities are resolved on the root.
 *
 * It shows the page and a card, a primary button, an input, chips in four
 * status tones, a code line in the syntax colours and an added diff line,
 * as fills: no frame of its own and none around the card (the item that
 * holds it is the one frame, settings.md SET-51). It fills its item's width
 * (the menu item's inset: THEME_PREVIEW_WIDTH_PX; a page card: full bleed),
 * and the item rounds it (`class`). It is a picture: no focusable controls (it sits inside ThemeList's menu items
 * and radio cards), hidden from assistive technology (the item names the
 * theme).
 */

import { format, t, verbatim } from '@agent-harbor/webui-shared/l10n';
import { themeInfo, type ThemeId } from '@agent-harbor/webui-shared/lib/themes';

/** The sample's width in a menu item, px (the menu's grid columns are sized from it). */
export const THEME_PREVIEW_WIDTH_PX = 176;

/** The sample chips: one short status word per tone (a sample, so the words only need to fit). */
const CHIPS = [
  ['chip-active', t({ comment: 'A sample status chip in a theme preview: running' })`Run`],
  ['chip-success', t({ comment: 'A sample status chip in a theme preview: succeeded' })`Ok`],
  ['chip-waiting', t({ comment: 'A sample status chip in a theme preview: waiting' })`Wait`],
  ['chip-error', t({ comment: 'A sample status chip in a theme preview: failed' })`Fail`],
] as const;

/** One code token in its syntax colour. */
const tok = (kind: string, text: string) => (
  <span style={{ color: `var(--syntax-token-${kind})` }}>{text}</span>
);

export function ThemePreview(props: { theme: ThemeId; class?: string }) {
  return (
    <div
      data-theme={props.theme}
      class={`${themeInfo(props.theme).base === 'light' ? 'light ' : ''}pointer-events-none flex w-full select-none flex-col gap-1 overflow-hidden p-1.5 ${props.class ?? ''}`}
      style={{
        'background-color': 'var(--surface-page)',
        color: 'var(--text-primary)',
      }}
      aria-hidden="true"
      data-testid={`theme-preview-${props.theme}`}
    >
      <div
        class="flex flex-col gap-1 rounded p-1"
        style={{ 'background-color': 'var(--surface-card)' }}
      >
        <div class="flex items-center gap-1">
          <span
            class="btn btn-primary"
            style={{ height: '18px', padding: '0 6px', 'font-size': '11px' }}
          >
            {format(t({ ctx: 'verb' })`Run`)}
          </span>
          <span
            class="input flex flex-1 items-center"
            style={{
              height: '18px',
              padding: '0 5px',
              'font-size': '11px',
              color: 'var(--text-muted)',
            }}
          >
            {format(t`Search…`)}
          </span>
        </div>
        <div class="flex gap-1">
          {CHIPS.map(([tone, label]) => (
            <span class={`chip ${tone}`} style={{ height: '15px', padding: '0 4px' }}>
              {format(label)}
            </span>
          ))}
        </div>
      </div>
      <div
        class="font-mono whitespace-pre text-[11px] leading-[15px]"
        dir="ltr"
        style={{ color: 'var(--syntax-foreground)' }}
      >
        {tok('keyword', 'const ')}
        {/* Sample code: never translated. */}
        {format(verbatim('id = '))}
        {tok('function', 'load')}
        {tok('punctuation', '(')}
        {tok('string', "'ok'")}
        {tok('punctuation', ')')}
      </div>
      <div
        class="font-mono whitespace-pre rounded-sm text-[11px] leading-[15px]"
        dir="ltr"
        style={{ 'background-color': 'var(--diff-add-bg)' }}
      >
        <span style={{ color: 'var(--status-success-text)' }}>{'+ '}</span>
        {tok('keyword', 'return ')}
        {tok('constant', 'true')}
        {tok('punctuation', ';')}
      </div>
    </div>
  );
}

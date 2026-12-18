/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's token bridge (specs/Design-System/UI-Kit.md § The token
 * contract): one table from each kit token (`--ah-*`, the only names the
 * kit's CSS and an author's CSS read) to the WebUI token it takes its value
 * from in the active theme (webui/app/src/app.css, Themes.md THM-4).
 *
 * Every context gets the kit's tokens from this table:
 * - the WebUI's DOM and Storybook: the bridge rule of the scoped build,
 *   `.ah-kit { --ah-text: var(--text-primary); … }`, so a theme switch
 *   reaches the kit with no script;
 * - a question form's iframe: `ah.feedback.init` (and later
 *   `ah.feedback.theme`) carry the values resolved in the parent's theme;
 * - a page with no host: the document build's generated defaults, the Dark
 *   (Neon Cyan) and Light (Figma Clean) values of this table.
 *
 * The type scale, radii and gaps are kit constants declared in the kit's own
 * stylesheet (assets/ui-kit/ah-ui-kit.css), not bridged: they do not change
 * with the theme.
 */

/** The nine status states of Design-System.md → Status, one kit tone each. */
export const UI_KIT_TONE_STATES = [
  'active',
  'queued',
  'waiting',
  'warning',
  'error',
  'success',
  'paused',
  'skipped',
  'neutral',
] as const;

export type UiKitToneState = (typeof UI_KIT_TONE_STATES)[number];

/** `--ah-tone-<state>` (dot, bar) and `--ah-tone-<state>-text` (the word). */
function toneTokens(): Record<string, string> {
  const tokens: Record<string, string> = {};
  for (const state of UI_KIT_TONE_STATES) {
    tokens[`--ah-tone-${state}`] = `--status-${state}`;
    tokens[`--ah-tone-${state}-text`] = `--status-${state}-text`;
  }
  return tokens;
}

/**
 * Kit token → WebUI token. `--ah-page` is not here: its source depends on
 * the context the content sits in ({@link UI_KIT_PAGE_SURFACE}).
 */
export const UI_KIT_TOKENS: Readonly<Record<string, string>> = Object.freeze({
  // Surfaces.
  '--ah-card': '--surface-card',
  '--ah-elevated': '--surface-elevated',
  '--ah-inset': '--surface-inset',
  '--ah-input': '--surface-input',
  '--ah-hover': '--surface-hover',
  '--ah-popup': '--surface-popup',
  // Text.
  '--ah-text': '--text-primary',
  '--ah-text-secondary': '--text-secondary',
  '--ah-text-muted': '--text-muted',
  '--ah-heading': '--text-heading',
  '--ah-inverse': '--text-inverse',
  // Edges and focus (Design-System.md → Borders, Focus States).
  '--ah-border': '--border-interactive',
  '--ah-border-subtle': '--border-default',
  '--ah-border-quiet': '--border-subtle',
  '--ah-border-popup': '--border-popup',
  '--ah-shadow-popup': '--shadow-popup',
  '--ah-focus': '--border-active',
  '--ah-focus-width': '--focus-ring-width',
  // Brand and the main action.
  '--ah-brand': '--brand-primary',
  '--ah-brand-hover': '--brand-hover',
  '--ah-brand-light': '--brand-light',
  '--ah-action': '--action-primary',
  '--ah-action-hover': '--action-primary-hover',
  '--ah-action-text': '--action-primary-text',
  // Tones: one per status.
  ...toneTokens(),
  // Charts (the feedback kit's palette: the brand, then lanes).
  '--ah-chart-1': '--brand-primary',
  '--ah-chart-2': '--lane-8',
  '--ah-chart-3': '--lane-7',
  '--ah-chart-4': '--lane-4',
  '--ah-chart-5': '--lane-3',
  '--ah-chart-6': '--lane-6',
  '--ah-chart-grid': '--border-default',
  '--ah-chart-axis': '--text-muted',
  // Faces (Tailwind's @theme in app.css).
  '--ah-font': '--font-manrope',
  '--ah-font-mono': '--font-jetbrains-mono',
  // Motion (Design-System.md → Motion): zero while motion is off.
  '--ah-motion-fast': '--motion-duration-fast',
  '--ah-motion-base': '--motion-duration-base',
  '--ah-motion-slow': '--motion-duration-slow',
});

/** The surface `--ah-page` is, per context (UI-Kit.md § Surfaces and text). */
export const UI_KIT_PAGE_SURFACE = Object.freeze({
  /** A question form: the popup surface the WebUI frames it in. */
  feedback: '--surface-popup',
  /** An extension panel's box: the card surface of the Analytics tiles. */
  panel: '--surface-card',
  /** A full-page extension route. */
  route: '--surface-section',
});

export type UiKitPageContext = keyof typeof UI_KIT_PAGE_SURFACE;

/** The whole bridge for one context: {@link UI_KIT_TOKENS} plus `--ah-page`. */
export function uiKitTokensFor(context: UiKitPageContext): Readonly<Record<string, string>> {
  return { '--ah-page': UI_KIT_PAGE_SURFACE[context], ...UI_KIT_TOKENS };
}

/**
 * The bridge rule's declarations for a context: `--ah-x: var(--host);` per
 * row, the body of the `.ah-kit` rule of the scoped build.
 */
export function uiKitBridgeDeclarations(context: UiKitPageContext): string[] {
  return Object.entries(uiKitTokensFor(context)).map(([kit, host]) => `${kit}: var(${host});`);
}

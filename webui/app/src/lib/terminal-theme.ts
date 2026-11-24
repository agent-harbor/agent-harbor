/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal's colours come from the theme's `--terminal-*` tokens
 * (app.css; specs/Design-System/WebUI/center-views.md VIEW-4, VIEW-5,
 * VIEW-58), never from a hard-coded hex. xterm.js paints on a canvas-like
 * DOM of its own and takes its colours as options, so the panel reads the
 * tokens from the document and applies them again when the theme changes
 * (the `data-theme` attribute and the `.light` class on <html>).
 *
 * Both themes draw a dark terminal: the agents' TUIs and their recordings
 * choose their colours for a dark background, so a light ANSI palette would
 * make them unreadable. In dark it sits close to the centre column; in light
 * it is a deliberately framed dark panel inside the light shell.
 */

/** The xterm.js `ITheme` subset the WebUI sets. */
export interface TerminalThemeColors {
  background: string;
  foreground: string;
  cursor: string;
  cursorAccent: string;
  selectionBackground: string;
}

/** The fallback when there is no document (SSR, tests): the dark theme's values. */
const FALLBACK: TerminalThemeColors = {
  background: '#0b1222',
  foreground: '#e6e9f2',
  cursor: '#e6e9f2',
  cursorAccent: '#0b1222',
  selectionBackground: 'rgba(129, 144, 181, 0.45)',
};

/**
 * The terminal's colours as the current theme's tokens define them. With
 * `hideCursor` the cursor is drawn in the cell's own colours, so it is not
 * seen even while the terminal has focus: nobody types into a read-only or
 * ended terminal (VIEW-6).
 */
export function terminalThemeColors(options: { hideCursor?: boolean } = {}): TerminalThemeColors {
  if (typeof document === 'undefined' || typeof getComputedStyle === 'undefined') return FALLBACK;
  const style = getComputedStyle(document.documentElement);
  const read = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback;
  const background = read('--terminal-bg', FALLBACK.background);
  const foreground = read('--terminal-fg', FALLBACK.foreground);
  return {
    background,
    foreground,
    cursor: options.hideCursor ? background : foreground,
    cursorAccent: options.hideCursor ? foreground : background,
    selectionBackground: read('--terminal-selection', FALLBACK.selectionBackground),
  };
}

/**
 * Keep a terminal's theme in step with the page's: applies the colours now
 * and on every theme switch. Returns the teardown.
 */
export function followTerminalTheme(
  term: {
    options?: { theme?: Partial<TerminalThemeColors> };
  },
  hideCursor: () => boolean = () => false,
): () => void {
  const apply = () => {
    if (term.options) term.options.theme = terminalThemeColors({ hideCursor: hideCursor() });
  };
  apply();
  if (typeof MutationObserver === 'undefined' || typeof document === 'undefined') return () => {};
  const observer = new MutationObserver(apply);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['class', 'data-theme'],
  });
  return () => observer.disconnect();
}

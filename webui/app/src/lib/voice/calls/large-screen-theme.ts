/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The theme large-screen mode shows (specs/WebUI-PRD.md WCALL-AREQ9): the
 * user's own, unless its primary text is under 7:1 on the page surface
 * (WCAG 2.2, 1.4.6), the only text pair this mode draws. Such a theme is
 * shown, in this mode only, as its base theme (Neon Cyan or Figma Clean),
 * which the theme test proves is above it.
 *
 * The list is kept by `__tests__/theme-contrast.test.ts` ("large-screen
 * mode"): a theme under 7:1 that is not listed, or a listed one that is not
 * under it, fails that test. Every theme meets 7:1 on the page today, so the
 * list is empty; a theme added below it must be listed here.
 */

import { THEMES, type ThemeId } from '@agent-harbor/webui-shared/lib/themes';

/** Each theme shown as another in large-screen mode, and the one it is shown as. */
export const LARGE_SCREEN_THEME_SUBSTITUTES: Readonly<Partial<Record<ThemeId, ThemeId>>> = {};

/**
 * The theme large-screen mode shows instead of `theme`, or undefined when it
 * shows `theme` itself (an unknown or absent theme included).
 */
export function largeScreenTheme(
  theme: string | null | undefined,
  substitutes: Readonly<Partial<Record<string, ThemeId>>> = LARGE_SCREEN_THEME_SUBSTITUTES,
): ThemeId | undefined {
  if (!theme || !THEMES.some(known => known.id === theme)) return undefined;
  return substitutes[theme];
}

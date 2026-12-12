/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Where a blocked microphone's notice links (specs/WebUI-PRD.md WCALL-AREQ3:
 * "The toast reads 'The microphone is blocked', keeps Later and Text me
 * instead, and links to how to allow it in this browser"): the browser's own
 * help on a site's microphone permission, chosen from its user agent.
 */

/** Each browser's help page on allowing a site the microphone. */
export const MICROPHONE_HELP = {
  firefox: 'https://support.mozilla.org/kb/how-manage-your-camera-and-microphone-permissions',
  safari: 'https://support.apple.com/guide/safari/websites-ibrw7f78f7fe/mac',
  chrome: 'https://support.google.com/chrome/answer/2693767',
} as const;

/**
 * The help page for the browser that sent `userAgent`. Chromium browsers
 * (Chrome, Edge, …) also name Safari in theirs, so Safari is recognised only
 * without Chrome or Chromium; any browser not known here gets Chrome's page,
 * the most common engine's.
 */
export function microphoneHelpUrl(userAgent: string): string {
  if (/Firefox\//.test(userAgent)) return MICROPHONE_HELP.firefox;
  if (/Safari\//.test(userAgent) && !/Chrom(e|ium)\//.test(userAgent))
    return MICROPHONE_HELP.safari;
  return MICROPHONE_HELP.chrome;
}

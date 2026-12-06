/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Where a blocked microphone's notice links (specs/WebUI-PRD.md WCALL-AREQ3:
 * "links to how to allow it in this browser"): each browser's own help page,
 * chosen from its user agent. No mocks: user agent strings as browsers send
 * them.
 */

import { describe, expect, it } from 'vitest';

import { MICROPHONE_HELP, microphoneHelpUrl } from '../microphone-help';

const FIREFOX = 'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0';
const SAFARI =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15';
const CHROME =
  'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';
const EDGE =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0';

describe('microphoneHelpUrl (WCALL-AREQ3)', () => {
  it('links each browser to its own help on allowing the microphone', () => {
    expect(microphoneHelpUrl(FIREFOX)).toBe(MICROPHONE_HELP.firefox);
    expect(microphoneHelpUrl(SAFARI)).toBe(MICROPHONE_HELP.safari);
    expect(microphoneHelpUrl(CHROME)).toBe(MICROPHONE_HELP.chrome);
  });

  it("sends Chromium browsers that say Safari (Edge, Chrome) to Chrome's help, not Safari's", () => {
    expect(microphoneHelpUrl(EDGE)).toBe(MICROPHONE_HELP.chrome);
  });

  it("falls back to Chrome's help for a browser it does not know", () => {
    expect(microphoneHelpUrl('')).toBe(MICROPHONE_HELP.chrome);
  });
});

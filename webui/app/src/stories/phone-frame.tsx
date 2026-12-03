/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The phone stories' frame (specs/WebUI-PRD.md WUI-PHONE-AREQ1): the story
 * runs in a phone viewport (`iphone13` 390 × 844 or `pixel7` 412 × 915,
 * .storybook/preview.tsx) and shows the installed app's safe areas by setting
 * the shell's `--safe-area-inset-*` tokens, since Storybook cannot create a
 * real notch or home indicator.
 */

import type { JSX } from 'solid-js';

/** The insets an iPhone 13 has upright: the notch and the home indicator. */
export const IPHONE_INSETS = { top: 47, bottom: 34 } as const;
/** A Pixel 7's: the status bar and the gesture bar. */
export const PIXEL_INSETS = { top: 24, bottom: 16 } as const;

/** Story parameters for a phone: its viewport, and the inset decorator. */
export function phoneStory(phone: 'iphone13' | 'pixel7') {
  const insets = phone === 'iphone13' ? IPHONE_INSETS : PIXEL_INSETS;
  return {
    globals: { viewport: { value: phone, isRotated: false } },
    decorators: [
      (Story: () => JSX.Element) => (
        <div
          style={{
            '--safe-area-inset-top': `${insets.top}px`,
            '--safe-area-inset-bottom': `${insets.bottom}px`,
          }}
          data-testid="phone-frame"
        >
          <Story />
        </div>
      ),
    ],
  };
}

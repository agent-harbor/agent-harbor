/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Copy to the clipboard quietly: a refused clipboard (an unfocused Storybook
 * iframe, no permission) logs nothing (the renderer contract).
 */

import { createSignal } from 'solid-js';

/** `[copied, copy]`: `copied()` is true for 1.2 s after a successful copy. */
export function createCopy(): [() => boolean, (text: string) => void] {
  const [copied, setCopied] = createSignal(false);
  const copy = (text: string) => {
    try {
      void navigator.clipboard
        ?.writeText(text)
        .then(() => {
          setCopied(true);
          setTimeout(() => setCopied(false), 1200);
        })
        .catch(() => {});
    } catch {
      /* no clipboard */
    }
  };
  return [copied, copy];
}

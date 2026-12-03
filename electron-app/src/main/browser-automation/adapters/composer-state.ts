/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A one-line description of the composer area, for errors raised when a
 * prompt did not land: the URL path, open menus and dialogs, the composer's
 * text length, and the enabled state of send buttons. It names elements by
 * role and label only and never includes the prompt or page text.
 */

import type { Frame } from 'playwright';

export async function describeComposerState(frame: Frame): Promise<string> {
  return frame
    .evaluate(() => {
      const visible = (el: Element) => el.getClientRects().length > 0;
      const label = (el: Element) =>
        (el.getAttribute('aria-label') || el.getAttribute('data-testid') || el.tagName).slice(
          0,
          60,
        );
      const menus = Array.from(
        document.querySelectorAll('[role="menu"], [role="dialog"], [role="listbox"]'),
      )
        .filter(visible)
        .map(label);
      const editor = document.querySelector(
        '[contenteditable="true"], textarea',
      ) as HTMLElement | null;
      const editorText = editor
        ? editor.innerText || (editor as HTMLTextAreaElement).value || ''
        : '';
      const sends = Array.from(document.querySelectorAll('button'))
        .filter(b => visible(b) && /send|submit/i.test(b.getAttribute('aria-label') || b.type))
        .map(b => `${label(b)}${(b as HTMLButtonElement).disabled ? '(disabled)' : ''}`);
      return (
        `path=${location.pathname} open=[${menus.join(', ')}] ` +
        `composerChars=${editorText.trim().length} send=[${sends.join(', ')}]`
      );
    })
    .catch(error => `unavailable (${error instanceof Error ? error.message : String(error)})`);
}

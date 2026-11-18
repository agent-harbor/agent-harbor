/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The way out of the home sidebar's full-screen mode (specs/WebUI-PRD.md,
 * WHOME-AREQ3): "The button again, or `Escape`, returns to the page the
 * operator came from." The home page opens `/dashboard` with the page it came
 * from in the router state, so returning is the browser's Back; reached
 * directly, the way out is the home page. Escape is left to a focused field
 * and to an open dialog, which have their own use for it.
 */

import { useLocation, useNavigate } from '@solidjs/router';
import { onCleanup, onMount, type JSX } from 'solid-js';

import { HOME_PATH } from '../../pages/home/config';

/** The router state the home page navigates to the full-screen mode with. */
export interface FullScreenState {
  fullScreenFrom: string;
}

const isEditable = (el: EventTarget | null) =>
  el instanceof HTMLElement &&
  (el.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName));

export function FullScreenExit(): JSX.Element {
  const location = useLocation();
  const navigate = useNavigate();

  const exit = () => {
    const from = (location.state as Partial<FullScreenState> | undefined)?.fullScreenFrom;
    if (from) navigate(-1);
    else navigate(HOME_PATH);
  };

  onMount(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented || isEditable(e.target)) return;
      if (document.querySelector('[role="dialog"], [aria-modal="true"]')) return;
      exit();
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
  });

  return (
    <button
      type="button"
      class="fixed right-4 bottom-12 z-40 rounded-full border border-bdr bg-surface-overlay px-3 py-1.5 text-xs text-secondary shadow-lg hover:text-heading"
      title="Exit full screen (Esc)"
      data-testid="fullscreen-exit"
      onClick={() => exit()}
    >
      ⤡ Exit full screen
    </button>
  );
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import * as React from 'react';
import { installCommand } from '../../lib/constants';

/**
 * The install one-liner, with a copy button.
 *
 * Rendered on both the hero and the closing CTA, so the command itself lives in
 * `constants.ts` and is never spelled out twice. The command text is always in
 * the markup — the copy button is an affordance on top of it, not the only way
 * to get at it, so the section still works without JS or clipboard access.
 */
export default function InstallCommand({ className = '' }: { className?: string }) {
  const [copied, setCopied] = React.useState(false);
  const resetTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);

  // Clear a pending reset on unmount; otherwise the timeout fires against an
  // unmounted component when a visitor navigates away mid-flash.
  React.useEffect(
    () => () => {
      if (resetTimer.current) clearTimeout(resetTimer.current);
    },
    [],
  );

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(installCommand);
    } catch {
      // Clipboard is unavailable over plain HTTP and when permission is denied.
      // The command is selectable in the markup, so failing quietly is fine.
      return;
    }
    setCopied(true);
    if (resetTimer.current) clearTimeout(resetTimer.current);
    resetTimer.current = setTimeout(() => setCopied(false), 2000);
  };

  return (
    <div
      data-install-command
      className={`flex w-full max-w-xl items-center gap-3 border border-outline-variant/40 bg-surface-container-low px-4 py-3 text-left ${className}`}
      data-no-matrix-hover
    >
      <code className="flex-1 overflow-x-auto whitespace-nowrap font-mono text-sm text-on-surface">
        {installCommand}
      </code>
      <button
        type="button"
        onClick={copy}
        aria-label="Copy the install command"
        className="shrink-0 border border-outline-variant/60 px-3 py-1 font-label text-xs font-bold uppercase tracking-widest text-on-surface-variant transition-colors duration-200 hover:border-primary hover:text-primary cursor-pointer"
      >
        {copied ? 'Copied' : 'Copy'}
      </button>
    </div>
  );
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Switch -- the one on/off toggle of the WebUI (POP-29: a recognizable switch
 * of at least 32 x 18 px; WUI-HF-5: its boundary reads at >= 3:1 in both
 * themes). Off: an input-coloured track inside a `--border-interactive` edge
 * with a thumb in the same edge colour (one mid-tone recipe in both themes,
 * so the light off state is not a dark knob that reads as "on"); on: a brand
 * track with an inverse thumb. A
 * `button` with `role="switch"` and `aria-checked`, so Space and Enter toggle
 * it and the focus ring is the brand ring.
 */

import type { JSX } from 'solid-js';

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  /** The accessible name (the visible label beside it, usually). */
  label: string;
  disabled?: boolean;
  testId?: string;
}

export function Switch(props: SwitchProps): JSX.Element {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={props.checked}
      aria-label={props.label}
      disabled={props.disabled}
      data-testid={props.testId}
      onClick={() => props.onChange(!props.checked)}
      class="relative inline-flex h-5 w-9 flex-none cursor-pointer items-center rounded-full border transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand-primary disabled:cursor-not-allowed disabled:opacity-50"
      classList={{
        'border-brand-primary bg-brand-primary': props.checked,
        'border-bdr-interactive bg-surface-input': !props.checked,
      }}
    >
      <span
        aria-hidden="true"
        class="absolute top-1/2 h-3.5 w-3.5 -translate-y-1/2 rounded-full transition-[left] duration-fast"
        classList={{
          'left-[18px] bg-[var(--text-inverse)]': props.checked,
          'left-[2px] bg-[var(--border-interactive)]': !props.checked,
        }}
      />
    </button>
  );
}

export default Switch;

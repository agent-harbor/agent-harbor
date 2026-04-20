/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena Mode Picker
 *
 * Displays arena mode options at the top of the model picker dropdown.
 * When an arena mode is selected, it replaces specific model selections
 * with a single "Arena: <mode>" badge. Models are revealed after voting.
 */

import { For, Show, type JSX } from 'solid-js';
import type { ArenaMode } from '@agent-harbor/rest-client';
import {
  getArenaModeLabel,
  getArenaModeDescription,
  getArenaModeIcon,
} from '../../../viewmodel/arena-vm';

// =============================================================================
// Types
// =============================================================================

export interface ArenaPickerOption {
  mode: ArenaMode;
  label: string;
  description: string;
  icon: string;
}

export interface ArenaPickerProps {
  /** Currently selected arena mode, or null if not in arena mode */
  selectedMode: ArenaMode | null;
  /** Callback when an arena mode is selected or deselected */
  onModeChange: (mode: ArenaMode | null) => void;
  /** Test ID for automated testing */
  testId?: string;
}

// =============================================================================
// Constants
// =============================================================================

const ARENA_MODES: ArenaMode[] = ['high-effort', 'balanced', 'low-cost', 'random'];

/**
 * Maps semantic icon identifiers to display characters.
 */
const ICON_MAP: Record<string, string> = {
  trophy: '\u2728', // sparkles (trophy substitute)
  scale: '\u2696', // balance scale
  coin: '\uD83D\uDCB0', // money bag
  shuffle: '\uD83C\uDFB2', // die
};

// =============================================================================
// Component
// =============================================================================

export function ArenaModePicker(props: ArenaPickerProps) {
  const isSelected = (mode: ArenaMode) => props.selectedMode === mode;

  const handleClick = (mode: ArenaMode) => {
    if (isSelected(mode)) {
      props.onModeChange(null);
    } else {
      props.onModeChange(mode);
    }
  };

  return (
    <div data-testid={props.testId} class="border-b border-default pb-2 mb-2">
      <div class="px-3 py-1.5 text-xs font-semibold uppercase tracking-wider text-muted">
        Arena Modes
      </div>
      <For each={ARENA_MODES}>
        {mode => {
          const label = getArenaModeLabel(mode);
          const description = getArenaModeDescription(mode);
          const icon = getArenaModeIcon(mode);
          const displayIcon = ICON_MAP[icon] ?? '\u2694'; // crossed swords fallback

          return (
            <button
              onClick={() => handleClick(mode)}
              class={`flex w-full items-start gap-3 px-3 py-2 text-left transition-colors ${
                isSelected(mode)
                  ? 'bg-brand-subtle text-brand'
                  : 'hover:bg-surface-elevated text-primary'
              }`}
              role="option"
              aria-selected={isSelected(mode)}
            >
              <span class="mt-0.5 text-base" aria-hidden="true">
                {displayIcon}
              </span>
              <div class="flex-1 min-w-0">
                <div class="text-sm font-medium">{label}</div>
                <div class="text-xs text-secondary truncate">{description}</div>
              </div>
              <Show when={isSelected(mode)}>
                <span class="mt-0.5 text-xs text-brand" aria-label="Selected">
                  &#10003;
                </span>
              </Show>
            </button>
          );
        }}
      </For>
    </div>
  );
}

// =============================================================================
// Arena Mode Badge
// =============================================================================

export interface ArenaModeBadgeProps {
  mode: ArenaMode;
  onClear: () => void;
}

/**
 * Badge component displayed in the model selector when an arena mode is active.
 */
export function ArenaModeBadge(props: ArenaModeBadgeProps) {
  return (
    <span class="inline-flex items-center gap-1.5 rounded border border-brand bg-brand-subtle px-2 py-1 text-sm font-medium text-brand">
      <span aria-hidden="true">{'\u2694'}</span>
      Arena: {getArenaModeLabel(props.mode)}
      <button
        onClick={e => {
          e.stopPropagation();
          props.onClear();
        }}
        class="ml-1 text-xs hover:text-brand-hover"
        aria-label="Exit arena mode"
      >
        &times;
      </button>
    </span>
  );
}

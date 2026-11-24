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

import type { JSX } from 'solid-js';
import { For, Show } from 'solid-js';

import { Icon } from '../../common/Icon/index.js';
import type { ArenaMode } from '@agent-harbor/rest-client';
import {
  getArenaModeLabel,
  getArenaModeDescription,
  getArenaModeIcon,
} from '../../../viewmodel/arena-vm.js';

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

/** The modes' glyphs (lucide's Sparkles, Scale, Coins, Dices; Swords for arena itself), drawn in the text colour. */
const GLYPHS: Record<string, JSX.Element> = {
  trophy: (
    <path d="M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z" />
  ),
  scale: (
    <path d="m16 16 3-8 3 8c-.87.65-1.92 1-3 1s-2.13-.35-3-1ZM2 16l3-8 3 8c-.87.65-1.92 1-3 1s-2.13-.35-3-1ZM7 21h10M12 3v18M3 7h2c2 0 5-1 7-2 2 1 5 2 7 2h2" />
  ),
  coin: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M18.09 10.37A6 6 0 1 1 10.34 18M7 6h1v4m8.71 3.88.7.71-2.82 2.82" />
    </>
  ),
  shuffle: (
    <>
      <rect width="12" height="12" x="2" y="10" rx="2" ry="2" />
      <path d="m17.92 14 3.5-3.5a2.24 2.24 0 0 0 0-3l-5-4.92a2.24 2.24 0 0 0-3 0L10 6M6 18h.01M10 14h.01M15 6h.01M18 9h.01" />
    </>
  ),
  swords: (
    <path d="M14.5 17.5 3 6V3h3l11.5 11.5M13 19l6-6M16 16l4 4M19 21l2-2M14.5 6.5 18 3h3v3l-3.5 3.5M5 14l4 4M7 17l-3 3M3 19l2 2" />
  ),
};

/** A 16 px mode glyph. */
function ModeGlyph(props: { icon: string; class?: string }): JSX.Element {
  return (
    <svg
      class={`size-4 shrink-0 ${props.class ?? ''}`}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      {GLYPHS[props.icon] ?? GLYPHS['swords']}
    </svg>
  );
}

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
    <div data-testid={props.testId} class="popup-list" role="listbox" aria-label="Arena modes">
      <div class="popup-section-label">Arena modes</div>
      <For each={ARENA_MODES}>
        {mode => (
          <button
            type="button"
            onClick={() => handleClick(mode)}
            class="popup-item items-start"
            role="option"
            aria-selected={isSelected(mode)}
            aria-current={isSelected(mode) ? 'true' : undefined}
          >
            <ModeGlyph icon={getArenaModeIcon(mode)} class="mt-0.5 text-secondary" />
            <div class="min-w-0 flex-1">
              <div class="font-medium">{getArenaModeLabel(mode)}</div>
              <div class="popup-item-meta truncate">{getArenaModeDescription(mode)}</div>
            </div>
            <Show when={isSelected(mode)}>
              <svg
                class="mt-0.5 size-4 shrink-0 text-brand"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="2.25"
                stroke-linecap="round"
                stroke-linejoin="round"
                role="img"
                aria-label="Selected"
              >
                <path d="M20 6 9 17l-5-5" />
              </svg>
            </Show>
          </button>
        )}
      </For>
      <div class="popup-divider" />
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
    <span class="inline-flex h-7 items-center gap-1.5 rounded-md border border-brand bg-brand-subtle pl-2 pr-0.5 text-sm font-medium text-heading">
      <ModeGlyph icon="swords" class="text-brand" />
      Arena: {getArenaModeLabel(props.mode)}
      <Icon
        as="button"
        type="button"
        variant="close"
        wrapperSize="md"
        size="sm"
        onClick={(e: MouseEvent) => {
          e.stopPropagation();
          props.onClear();
        }}
        aria-label="Exit arena mode"
      />
    </span>
  );
}

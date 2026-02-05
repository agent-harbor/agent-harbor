/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * UserCard -- Card for user input ("YOU WROTE" / "YOU SAID").
 *
 * This component renders user input events with:
 * - Title: "YOU WROTE" for text, "YOU SAID" for audio
 * - Collaborative mode: "JOHN WROTE" with user name
 * - Optimistic state with spinner indicator
 * - Confirmation state when server acknowledges
 *
 * **M0.6 Implementation**: Specialized card for user input events.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - User accent: #f97316 (orange-500)
 * - Typography: Manrope for UI
 */

import { Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard';

// =============================================================================
// Types
// =============================================================================

/**
 * Type of user input.
 */
export type UserInputType = 'text' | 'audio';

/**
 * Props for the UserCard component.
 */
export interface UserCardProps {
  /** The content of the user input */
  content: string;
  /** Type of input (text or audio) */
  inputType: UserInputType;
  /** User name for collaborative mode */
  userName?: string;
  /** Whether the input has been confirmed by the server */
  isConfirmed?: boolean;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Generates the title based on input type and user name.
 *
 * @param inputType - The type of input (text or audio)
 * @param userName - Optional user name for collaborative mode
 * @returns Title string (e.g., "YOU WROTE", "JOHN SAID")
 */
function generateTitle(inputType: UserInputType, userName?: string): string {
  const verb = inputType === 'audio' ? 'SAID' : 'WROTE';
  const subject = userName ? userName.toUpperCase() : 'YOU';
  return `${subject} ${verb}`;
}

/**
 * Gets the icon for input type.
 *
 * @param inputType - The type of input
 * @returns Icon string
 */
function getInputIcon(inputType: UserInputType): JSX.Element {
  if (inputType === 'audio') {
    return (
      <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M19 11a7 7 0 01-7 7m0 0a7 7 0 01-7-7m7 7v4m0 0H8m4 0h4m-4-8a3 3 0 01-3-3V5a3 3 0 116 0v6a3 3 0 01-3 3z"
        />
      </svg>
    );
  }

  // Text input icon (chat bubble)
  return (
    <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
      <path
        stroke-linecap="round"
        stroke-linejoin="round"
        stroke-width="2"
        d="M8 12h.01M12 12h.01M16 12h.01M21 12c0 4.418-4.03 8-9 8a9.863 9.863 0 01-4.255-.949L3 20l1.395-3.72C3.512 15.042 3 13.574 3 12c0-4.418 4.03-8 9-8s9 3.582 9 8z"
      />
    </svg>
  );
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Spinner component for loading/unconfirmed state.
 */
function Spinner(): JSX.Element {
  return (
    <div
      class={`
        w-4 h-4
        border-2 border-orange-400/30
        border-t-orange-400
        rounded-full
        animate-spin
      `}
      role="status"
      aria-label="Sending..."
      data-testid="user-input-spinner"
    />
  );
}

/**
 * Confirmed checkmark indicator.
 */
function ConfirmedIndicator(): JSX.Element {
  return (
    <div
      class={`
        flex items-center gap-1
        text-xs text-green-400
      `}
      data-testid="user-input-confirmed"
    >
      <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M5 13l4 4L19 7"
        />
      </svg>
      <span>Sent</span>
    </div>
  );
}

/**
 * User avatar component.
 */
function UserAvatar(props: { userName?: string | undefined }): JSX.Element {
  const initial = () => {
    if (props.userName) {
      return props.userName.charAt(0).toUpperCase();
    }
    return '?';
  };

  return (
    <div
      class={`
        flex-shrink-0
        w-8 h-8 rounded-full
        flex items-center justify-center
        bg-orange-500/20 border border-orange-500/30
        text-orange-400 text-sm font-medium
      `}
      data-testid="user-avatar"
    >
      {initial()}
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * UserCard component for rendering user input events.
 *
 * Features:
 * - Title: "YOU WROTE" for text, "YOU SAID" for audio
 * - Collaborative mode: "JOHN WROTE" with user name
 * - Optimistic state with spinner indicator
 * - Confirmation state when server acknowledges
 * - Input type icon (keyboard vs microphone)
 */
export function UserCard(props: UserCardProps): JSX.Element {
  // Generate title
  const title = () => generateTitle(props.inputType, props.userName);

  // Handle copy
  const handleCopy = () => {
    void navigator.clipboard.writeText(props.content);
  };

  return (
    <ActivityCard
      type="user"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div data-testid="user-card-content">
        {/* Header with avatar and type indicator */}
        <div class="flex items-start gap-3 mb-3">
          {/* User avatar */}
          <UserAvatar userName={props.userName} />

          {/* Type indicator and status */}
          <div class="flex-1 min-w-0">
            {/* Input type with icon */}
            <div class="flex items-center gap-2">
              <span
                class="text-orange-400"
                aria-hidden="true"
                data-testid="input-type-icon"
              >
                {getInputIcon(props.inputType)}
              </span>
              <span
                class="text-sm text-orange-300"
                data-testid="input-type-label"
              >
                {props.inputType === 'audio' ? 'Voice message' : 'Text message'}
              </span>
            </div>

            {/* Collaborative mode indicator */}
            <Show when={props.userName}>
              <div
                class="text-xs text-gray-500 mt-0.5"
                data-testid="collaborative-indicator"
              >
                from {props.userName}
              </div>
            </Show>
          </div>

          {/* Status indicator */}
          <div class="flex-shrink-0" data-testid="status-indicator">
            <Show
              when={props.isConfirmed !== false}
              fallback={<Spinner />}
            >
              <ConfirmedIndicator />
            </Show>
          </div>
        </div>

        {/* Content */}
        <div
          class={`
            px-4 py-3 rounded-lg
            bg-orange-950/20 border border-orange-800/30
            ${!props.isConfirmed && props.isConfirmed !== undefined ? 'opacity-70' : ''}
          `}
          data-testid="user-content-box"
        >
          <p
            class="text-sm text-gray-200 whitespace-pre-wrap break-words"
            data-testid="user-content-text"
          >
            {props.content}
          </p>
        </div>

        {/* Audio indicator for voice messages */}
        <Show when={props.inputType === 'audio'}>
          <div
            class="mt-2 flex items-center gap-2 text-xs text-gray-500"
            data-testid="audio-indicator"
          >
            <span class="flex gap-0.5">
              <span class="w-0.5 h-3 bg-orange-400/50 rounded-full animate-pulse" />
              <span class="w-0.5 h-2 bg-orange-400/50 rounded-full animate-pulse delay-75" />
              <span class="w-0.5 h-4 bg-orange-400/50 rounded-full animate-pulse delay-150" />
              <span class="w-0.5 h-2 bg-orange-400/50 rounded-full animate-pulse delay-75" />
              <span class="w-0.5 h-3 bg-orange-400/50 rounded-full animate-pulse" />
            </span>
            <span>Transcribed from audio</span>
          </div>
        </Show>

        {/* Optimistic state notice */}
        <Show when={props.isConfirmed === false}>
          <div
            class="mt-2 text-xs text-gray-500 italic"
            data-testid="optimistic-notice"
          >
            Sending to agent...
          </div>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default UserCard;

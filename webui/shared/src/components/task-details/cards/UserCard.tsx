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
 * - Edit-to-branch button for creating new branches (M14)
 *
 * **M0.6 Implementation**: Specialized card for user input events.
 * **M14 Enhancement**: Edit-to-branch functionality.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - User accent: #f97316 (orange-500)
 * - Typography: Manrope for UI
 */

import { createSignal, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard.js';

const LONG_INPUT_LINE_THRESHOLD = 14;
const LONG_INPUT_CHAR_THRESHOLD = 1200;
const LONG_INPUT_PREVIEW_LINES = 8;
const LONG_INPUT_PREVIEW_CHARS = 900;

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
  /** The row's index in the feed: every other row gets a faint tint (ActivityCard). */
  index?: number | undefined;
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
  /** Callback when user clicks edit to branch (M14: Edit-to-branch) */
  onEditToBranch?: (content: string) => void;
  /** Whether edit-to-branch is enabled (default: true when callback provided) */
  editToBranchEnabled?: boolean;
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
 * Edit-to-branch button component (M14).
 * Allows users to edit a previous prompt and create a new branch.
 */
function EditToBranchButton(props: { onClick: () => void; disabled?: boolean }): JSX.Element {
  return (
    <button
      onClick={e => {
        e.stopPropagation();
        if (!props.disabled) {
          props.onClick();
        }
      }}
      disabled={props.disabled}
      class={`
        inline-flex items-center gap-1.5
        px-2 py-1 rounded
        text-xs font-medium
        transition-all duration-200
        ${
          props.disabled
            ? 'bg-surface-hover text-muted cursor-not-allowed'
            : `
            bg-cyan-500/10 text-cyan-400
            border border-cyan-500/30
            hover:bg-cyan-500/20 hover:border-cyan-400/50
            hover:shadow-lg hover:shadow-cyan-500/10
            focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
          `
        }
      `}
      title="Edit this message and create a new fork"
      aria-label="Edit and create a new fork from this message"
      data-testid="edit-to-branch-button"
    >
      {/* Edit icon */}
      <svg
        class="w-3.5 h-3.5"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M11 5H6a2 2 0 00-2 2v11a2 2 0 002 2h11a2 2 0 002-2v-5m-1.414-9.414a2 2 0 112.828 2.828L11.828 15H9v-2.828l8.586-8.586z"
        />
      </svg>
      <span>Edit & Fork</span>
    </button>
  );
}

function countLines(content: string): number {
  if (content.length === 0) return 0;
  return content.split(/\r\n|\r|\n/).length;
}

function formatContentSize(content: string): string {
  const bytes = new TextEncoder().encode(content).length;
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KB`;
}

function buildLongInputPreview(content: string): string {
  const lines = content.split(/\r\n|\r|\n/);
  const linePreview = lines.slice(0, LONG_INPUT_PREVIEW_LINES).join('\n');
  const preview =
    linePreview.length > LONG_INPUT_PREVIEW_CHARS
      ? linePreview.slice(0, LONG_INPUT_PREVIEW_CHARS).trimEnd()
      : linePreview.trimEnd();
  return `${preview}\n...`;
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
 * - Edit-to-branch button (M14)
 */
export function UserCard(props: UserCardProps): JSX.Element {
  // Track hover state for showing edit button
  const [isHovered, setIsHovered] = createSignal(false);
  const [isExpanded, setIsExpanded] = createSignal(false);

  // Handle copy
  const handleCopy = () => {
    void navigator.clipboard.writeText(props.content);
  };

  // Handle edit-to-branch
  const handleEditToBranch = () => {
    if (props.onEditToBranch) {
      props.onEditToBranch(props.content);
    }
  };

  // Determine if edit-to-branch is available
  const canEditToBranch = () =>
    props.onEditToBranch !== undefined &&
    props.editToBranchEnabled !== false &&
    props.isConfirmed !== false;
  const lineCount = () => countLines(props.content);
  const shouldCollapse = () =>
    lineCount() > LONG_INPUT_LINE_THRESHOLD || props.content.length > LONG_INPUT_CHAR_THRESHOLD;
  const displayedContent = () =>
    shouldCollapse() && !isExpanded() ? buildLongInputPreview(props.content) : props.content;
  const longInputSummary = () => `${lineCount()} lines / ${formatContentSize(props.content)}`;

  return (
    <div onMouseEnter={() => setIsHovered(true)} onMouseLeave={() => setIsHovered(false)}>
      <ActivityCard
        index={props.index}
        type="user"
        senderName={props.userName ?? 'You'}
        timestamp={props.timestamp}
        isDimmed={props.isDimmed ?? false}
        onCopy={handleCopy}
        onExpand={shouldCollapse() ? setIsExpanded : undefined}
        collapsedBodyClass={shouldCollapse() ? 'max-h-40 overflow-hidden' : undefined}
      >
        <div data-testid="user-card-content">
          <Show when={shouldCollapse()}>
            <div class="mb-2 inline-flex rounded bg-surface-hover px-2 py-0.5 text-[10px] font-medium text-muted">
              <span data-testid="user-content-long-summary">{longInputSummary()}</span>
            </div>
          </Show>

          {/* Content — simple and direct, no avatar or type indicator chrome */}
          <div
            class={`
              relative
              ${!props.isConfirmed && props.isConfirmed !== undefined ? 'opacity-70' : ''}
            `}
            data-testid="user-content-box"
          >
            <p
              class="text-sm text-primary whitespace-pre-wrap break-words"
              data-testid="user-content-text"
            >
              {displayedContent()}
            </p>
          </div>

          {/* Status + edit controls — inline below content */}
          <div class="flex items-center justify-between pt-1">
            <div class="flex-shrink-0" data-testid="status-indicator">
              <Show when={props.isConfirmed === false}>
                <Spinner />
              </Show>
            </div>

            {/* Edit-to-branch button - appears on hover (M14) */}
            <Show when={canEditToBranch()}>
              <div
                class={`
                  transition-all duration-200
                  ${isHovered() ? 'opacity-100' : 'opacity-0 pointer-events-none'}
                `}
                data-testid="edit-to-branch-container"
              >
                <EditToBranchButton
                  onClick={handleEditToBranch}
                  disabled={props.isConfirmed === false}
                />
              </div>
            </Show>
          </div>

          {/* Audio indicator for voice messages */}
          <Show when={props.inputType === 'audio'}>
            <div
              class="mt-2 flex items-center gap-2 text-xs text-muted"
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
            <div class="mt-2 text-xs text-muted italic" data-testid="optimistic-notice">
              Sending to agent...
            </div>
          </Show>
        </div>
      </ActivityCard>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default UserCard;

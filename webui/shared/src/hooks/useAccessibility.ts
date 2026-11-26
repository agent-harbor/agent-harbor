/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accessibility Hooks for WebUI
 *
 * This module provides SolidJS hooks for implementing accessibility features:
 * - useReducedMotion: Detects user preference for reduced motion
 * - useFocusManagement: Manages focus within a list of items (roving tabindex)
 * - useKeyboardNavigation: Handles keyboard navigation for components
 * - useScreenReaderAnnouncements: Announces live updates to screen readers
 *
 * **WCAG 2.1 AA Compliance**:
 * - 1.4.13 Content on Hover or Focus
 * - 2.1.1 Keyboard
 * - 2.1.2 No Keyboard Trap
 * - 2.4.3 Focus Order
 * - 2.4.7 Focus Visible
 * - 4.1.3 Status Messages
 *
 * **References**:
 * - https://www.w3.org/WAI/WCAG21/quickref/
 * - https://www.w3.org/WAI/ARIA/apg/patterns/feed/
 * - https://developer.mozilla.org/en-US/docs/Web/CSS/@media/prefers-reduced-motion
 */

import {
  createSignal,
  createEffect,
  onCleanup,
  untrack,
  type Accessor,
  type Setter,
} from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Result type for the useReducedMotion hook.
 */
export interface UseReducedMotionResult {
  /** Whether the user prefers reduced motion */
  prefersReducedMotion: Accessor<boolean>;
}

/**
 * Configuration for focus management.
 */
export interface FocusManagementConfig {
  /** Total number of focusable items in the list */
  itemCount: Accessor<number>;
  /** Whether to wrap focus at boundaries (default: true) */
  wrap?: boolean;
  /** Initial focused index (default: -1, meaning no focus) */
  initialIndex?: number;
  /** Callback when focused index changes */
  onFocusChange?: (index: number) => void;
  /** Whether the focus management is enabled (default: true) */
  enabled?: boolean;
}

/**
 * Result type for the useFocusManagement hook.
 */
export interface UseFocusManagementResult {
  /** Currently focused item index (-1 means no focus) */
  focusedIndex: Accessor<number>;
  /** Set the focused index directly */
  setFocusedIndex: Setter<number>;
  /** Move focus to the next item */
  focusNext: () => void;
  /** Move focus to the previous item */
  focusPrevious: () => void;
  /** Move focus to the first item */
  focusFirst: () => void;
  /** Move focus to the last item */
  focusLast: () => void;
  /** Clear focus (set to -1) */
  clearFocus: () => void;
  /** Check if a specific index is focused */
  isFocused: (index: number) => boolean;
}

/**
 * Keyboard navigation key mappings.
 */
export interface KeyboardNavigationConfig {
  /** Keys that trigger "next" action (default: ['ArrowDown', 'ArrowRight']) */
  nextKeys?: string[];
  /** Keys that trigger "previous" action (default: ['ArrowUp', 'ArrowLeft']) */
  previousKeys?: string[];
  /** Keys that trigger "first" action (default: ['Home']) */
  firstKeys?: string[];
  /** Keys that trigger "last" action (default: ['End']) */
  lastKeys?: string[];
  /** Keys that trigger "select/expand" action (default: ['Enter', ' ']) */
  selectKeys?: string[];
  /** Keys that trigger "cancel/blur" action (default: ['Escape']) */
  cancelKeys?: string[];
}

/**
 * Handlers for keyboard navigation actions.
 */
export interface KeyboardNavigationHandlers {
  /** Handler for "next" action */
  onNext?: () => void;
  /** Handler for "previous" action */
  onPrevious?: () => void;
  /** Handler for "first" action */
  onFirst?: () => void;
  /** Handler for "last" action */
  onLast?: () => void;
  /** Handler for "select" action */
  onSelect?: () => void;
  /** Handler for "cancel" action */
  onCancel?: () => void;
}

/**
 * Result type for keyboard navigation hook.
 */
export interface UseKeyboardNavigationResult {
  /** Handler to attach to onKeyDown */
  handleKeyDown: (e: KeyboardEvent) => void;
}

/**
 * Configuration for screen reader announcements.
 */
export interface ScreenReaderAnnouncementConfig {
  /** Politeness level for announcements */
  politeness?: 'polite' | 'assertive' | 'off';
  /** Delay before making the announcement (helps with debouncing) */
  debounceMs?: number;
}

/**
 * Result type for screen reader announcements hook.
 */
export interface UseScreenReaderAnnouncementsResult {
  /** Announce a message to screen readers */
  announce: (message: string, politeness?: 'polite' | 'assertive') => void;
  /** Clear the current announcement */
  clear: () => void;
  /** Current announcement text (for rendering the live region) */
  currentAnnouncement: Accessor<string>;
  /** Current politeness level */
  currentPoliteness: Accessor<'polite' | 'assertive' | 'off'>;
}

// =============================================================================
// useReducedMotion Hook
// =============================================================================

/**
 * Detects user preference for reduced motion.
 *
 * Uses the `prefers-reduced-motion` media query to detect whether the user
 * has requested minimal motion in system settings.
 *
 * **Usage**:
 * ```tsx
 * const { prefersReducedMotion } = useReducedMotion();
 *
 * <div class={prefersReducedMotion() ? 'no-animation' : 'with-animation'}>
 *   Content
 * </div>
 * ```
 *
 * **Accessibility**: Respects user preferences for reduced motion as per
 * WCAG 2.3.3 Animation from Interactions (AAA) guideline.
 *
 * @returns Object containing prefersReducedMotion accessor
 */
export function useReducedMotion(): UseReducedMotionResult {
  // Check if we're in a browser environment
  const isBrowser = typeof window !== 'undefined' && typeof window.matchMedia === 'function';

  // Initial value based on media query
  const getInitialValue = (): boolean => {
    if (!isBrowser) return false;
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  };

  const [prefersReducedMotion, setPrefersReducedMotion] = createSignal(getInitialValue());

  createEffect(() => {
    if (!isBrowser) return;

    const mediaQuery = window.matchMedia('(prefers-reduced-motion: reduce)');

    // Handler for media query changes
    const handleChange = (event: MediaQueryListEvent) => {
      setPrefersReducedMotion(event.matches);
    };

    // Modern browsers use addEventListener, older browsers use addListener
    if (mediaQuery.addEventListener) {
      mediaQuery.addEventListener('change', handleChange);
    } else if ('addListener' in mediaQuery) {
      // Fallback for older browsers (Safari < 14)
      (mediaQuery as MediaQueryList).addListener(handleChange);
    }

    // Update initial value (may have changed between SSR and hydration)
    setPrefersReducedMotion(mediaQuery.matches);

    onCleanup(() => {
      if (mediaQuery.removeEventListener) {
        mediaQuery.removeEventListener('change', handleChange);
      } else if ('removeListener' in mediaQuery) {
        (mediaQuery as MediaQueryList).removeListener(handleChange);
      }
    });
  });

  return { prefersReducedMotion };
}

// =============================================================================
// useFocusManagement Hook
// =============================================================================

/**
 * Manages focus within a list of items using roving tabindex pattern.
 *
 * Implements the WAI-ARIA roving tabindex pattern for managing focus
 * within a set of related items, like a toolbar or feed.
 *
 * **Usage**:
 * ```tsx
 * const { focusedIndex, focusNext, focusPrevious, isFocused } = useFocusManagement({
 *   itemCount: () => items.length,
 *   onFocusChange: (index) => scrollToItem(index),
 * });
 *
 * <For each={items}>
 *   {(item, index) => (
 *     <div
 *       tabIndex={isFocused(index()) ? 0 : -1}
 *       data-focused={isFocused(index())}
 *     >
 *       {item.content}
 *     </div>
 *   )}
 * </For>
 * ```
 *
 * **Accessibility**: Implements roving tabindex pattern as described in
 * https://www.w3.org/WAI/ARIA/apg/practices/keyboard-interface/#kbd_roving_tabindex
 *
 * @param config - Configuration for focus management
 * @returns Focus management methods and state
 */
export function useFocusManagement(config: FocusManagementConfig): UseFocusManagementResult {
  const { itemCount, wrap = true, initialIndex = -1, onFocusChange, enabled = true } = config;

  const [focusedIndex, setFocusedIndex] = createSignal(initialIndex);

  // Notify on focus change
  // Only a change of the index notifies: what the callback reads (the list's
  // items, the DOM) must not re-run it, or every list update would scroll back
  // to the focused item.
  createEffect(() => {
    const index = focusedIndex();
    if (enabled && onFocusChange) {
      untrack(() => onFocusChange(index));
    }
  });

  const focusNext = () => {
    if (!enabled) return;

    const count = itemCount();
    if (count === 0) return;

    setFocusedIndex(current => {
      if (current === -1) return 0; // Start from first if no focus
      const next = current + 1;
      if (next >= count) {
        return wrap ? 0 : current; // Wrap or stay at end
      }
      return next;
    });
  };

  const focusPrevious = () => {
    if (!enabled) return;

    const count = itemCount();
    if (count === 0) return;

    setFocusedIndex(current => {
      if (current === -1) return count - 1; // Start from last if no focus
      const prev = current - 1;
      if (prev < 0) {
        return wrap ? count - 1 : current; // Wrap or stay at start
      }
      return prev;
    });
  };

  const focusFirst = () => {
    if (!enabled) return;
    const count = itemCount();
    if (count === 0) return;
    setFocusedIndex(0);
  };

  const focusLast = () => {
    if (!enabled) return;
    const count = itemCount();
    if (count === 0) return;
    setFocusedIndex(count - 1);
  };

  const clearFocus = () => {
    setFocusedIndex(-1);
  };

  const isFocused = (index: number): boolean => {
    return focusedIndex() === index;
  };

  return {
    focusedIndex,
    setFocusedIndex,
    focusNext,
    focusPrevious,
    focusFirst,
    focusLast,
    clearFocus,
    isFocused,
  };
}

// =============================================================================
// useKeyboardNavigation Hook
// =============================================================================

/**
 * Default key mappings for keyboard navigation.
 */
const DEFAULT_KEY_CONFIG: Required<KeyboardNavigationConfig> = {
  nextKeys: ['ArrowDown', 'ArrowRight'],
  previousKeys: ['ArrowUp', 'ArrowLeft'],
  firstKeys: ['Home'],
  lastKeys: ['End'],
  selectKeys: ['Enter', ' '],
  cancelKeys: ['Escape'],
};

/**
 * Creates a keyboard event handler for navigation patterns.
 *
 * Handles common keyboard navigation patterns including arrow keys,
 * Home/End, Enter for selection, and Escape for cancellation.
 *
 * **Usage**:
 * ```tsx
 * const { handleKeyDown } = useKeyboardNavigation({
 *   onNext: () => focusManager.focusNext(),
 *   onPrevious: () => focusManager.focusPrevious(),
 *   onFirst: () => focusManager.focusFirst(),
 *   onLast: () => focusManager.focusLast(),
 *   onSelect: () => expandCurrentCard(),
 *   onCancel: () => blurTimeline(),
 * });
 *
 * <div onKeyDown={handleKeyDown} tabIndex={0}>
 *   ...content...
 * </div>
 * ```
 *
 * **Accessibility**: Implements keyboard navigation patterns as described in
 * https://www.w3.org/WAI/ARIA/apg/patterns/feed/
 *
 * @param handlers - Handlers for navigation actions
 * @param config - Optional key mapping configuration
 * @returns Object containing handleKeyDown function
 */
export function useKeyboardNavigation(
  handlers: KeyboardNavigationHandlers,
  config: KeyboardNavigationConfig = {},
): UseKeyboardNavigationResult {
  const keyConfig = { ...DEFAULT_KEY_CONFIG, ...config };

  const handleKeyDown = (e: KeyboardEvent) => {
    // A chord is a shortcut of the page or the browser (Cmd/Ctrl+K opens the
    // search), not a step through the list.
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const key = e.key;

    // Check for next action
    if (keyConfig.nextKeys.includes(key)) {
      e.preventDefault();
      handlers.onNext?.();
      return;
    }

    // Check for previous action
    if (keyConfig.previousKeys.includes(key)) {
      e.preventDefault();
      handlers.onPrevious?.();
      return;
    }

    // Check for first action
    if (keyConfig.firstKeys.includes(key)) {
      e.preventDefault();
      handlers.onFirst?.();
      return;
    }

    // Check for last action
    if (keyConfig.lastKeys.includes(key)) {
      e.preventDefault();
      handlers.onLast?.();
      return;
    }

    // Check for select action
    if (keyConfig.selectKeys.includes(key)) {
      e.preventDefault();
      handlers.onSelect?.();
      return;
    }

    // Check for cancel action
    if (keyConfig.cancelKeys.includes(key)) {
      e.preventDefault();
      handlers.onCancel?.();
      return;
    }
  };

  return { handleKeyDown };
}

// =============================================================================
// useScreenReaderAnnouncements Hook
// =============================================================================

/**
 * Manages screen reader announcements using ARIA live regions.
 *
 * Provides methods to announce dynamic content updates to screen readers
 * using the appropriate politeness level.
 *
 * **Usage**:
 * ```tsx
 * const { announce, currentAnnouncement, currentPoliteness } = useScreenReaderAnnouncements();
 *
 * // Announce new activity
 * announce('New thinking activity: Analyzing the code structure');
 *
 * // Render the live region (usually hidden but accessible)
 * <div
 *   aria-live={currentPoliteness()}
 *   aria-atomic="true"
 *   class="sr-only"
 * >
 *   {currentAnnouncement()}
 * </div>
 * ```
 *
 * **Accessibility**: Implements ARIA live regions for status messages as per
 * WCAG 4.1.3 Status Messages (AA).
 *
 * @param config - Optional configuration for announcements
 * @returns Announcement methods and current state
 */
export function useScreenReaderAnnouncements(
  config: ScreenReaderAnnouncementConfig = {},
): UseScreenReaderAnnouncementsResult {
  const { politeness: defaultPoliteness = 'polite', debounceMs = 100 } = config;

  const [currentAnnouncement, setCurrentAnnouncement] = createSignal('');
  const [currentPoliteness, setCurrentPoliteness] = createSignal<'polite' | 'assertive' | 'off'>(
    defaultPoliteness === 'off' ? 'polite' : defaultPoliteness,
  );

  let debounceTimeout: ReturnType<typeof setTimeout> | null = null;

  const announce = (message: string, politeness?: 'polite' | 'assertive') => {
    // Use provided politeness or default, but filter out 'off'
    const effectivePoliteness: 'polite' | 'assertive' =
      politeness ?? (defaultPoliteness === 'off' ? 'polite' : defaultPoliteness);
    // Clear any pending announcement
    if (debounceTimeout) {
      clearTimeout(debounceTimeout);
    }

    // Debounce to avoid too many rapid announcements
    debounceTimeout = setTimeout(() => {
      // Clear first to ensure screen reader picks up the new message
      // (some screen readers ignore updates if the content hasn't changed)
      setCurrentAnnouncement('');

      // Use requestAnimationFrame to ensure the clear has been processed
      requestAnimationFrame(() => {
        setCurrentPoliteness(effectivePoliteness);
        setCurrentAnnouncement(message);
      });
    }, debounceMs);
  };

  const clear = () => {
    if (debounceTimeout) {
      clearTimeout(debounceTimeout);
      debounceTimeout = null;
    }
    setCurrentAnnouncement('');
  };

  onCleanup(() => {
    if (debounceTimeout) {
      clearTimeout(debounceTimeout);
    }
  });

  return {
    announce,
    clear,
    currentAnnouncement,
    currentPoliteness,
  };
}

// =============================================================================
// Utility Functions
// =============================================================================

/**
 * Generates an accessible label for an activity card.
 *
 * Creates a human-readable description of an activity card for screen readers.
 *
 * @param cardType - The type of activity card
 * @param title - The card title
 * @param timestamp - The card timestamp
 * @param index - The card index in the timeline (1-based for accessibility)
 * @param total - Total number of cards
 * @returns Accessible label string
 */
export function generateCardAriaLabel(
  cardType: string,
  title: string,
  timestamp: string,
  index: number,
  total: number,
): string {
  const typeLabels: Record<string, string> = {
    thought: 'Agent thinking',
    message: 'Agent message',
    ran: 'Command execution',
    edited: 'File edited',
    read: 'File read',
    deleted: 'File deleted',
    plan: 'Plan',
    user: 'User message',
    completed: 'Task completed',
  };

  const typeLabel = typeLabels[cardType] ?? 'Activity';
  return `${typeLabel}: ${title}. ${timestamp}. Item ${index} of ${total}.`;
}

/**
 * Generates an announcement message for a new activity.
 *
 * Creates a concise message suitable for screen reader announcement
 * when a new activity appears in the timeline.
 *
 * @param cardType - The type of activity card
 * @param summary - Brief summary of the activity
 * @returns Announcement message
 */
export function generateNewActivityAnnouncement(cardType: string, summary: string): string {
  const typeLabels: Record<string, string> = {
    thought: 'Agent is thinking',
    ran: 'Running command',
    edited: 'File edited',
    read: 'File read',
    deleted: 'File deleted',
    plan: 'New plan',
    user: 'User message sent',
    completed: 'Task completed',
  };

  const typeLabel = typeLabels[cardType] ?? 'New activity';
  return `${typeLabel}: ${summary}`;
}

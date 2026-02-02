/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-MVVM-4: Footer Shortcuts ViewModel
 *
 * Pure presentation ViewModel for footer keyboard shortcuts that dynamically
 * update based on the current UI context. Provides context-sensitive shortcuts
 * for task navigation, draft editing, session selection, and modal dialogs.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (context detection, shortcut generation, platform detection) is
 * synchronous state management. Platform detection is injectable for testability.
 *
 * **Design Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes). Display text formatting is a rare exception where
 * the View layer delegates to the ViewModel for consistency across components.
 *
 * **Usage**:
 * ```typescript
 * const shortcuts = new FooterShortcutsVM({
 *   onShortcutsChange: (shortcuts) => updateFooterDisplay(shortcuts),
 *   platformOverride: 'mac', // optional, for testing
 * });
 *
 * shortcuts.setContext('draft-textarea');
 * shortcuts.setSelectedAgentCount(3);
 * const currentShortcuts = shortcuts.getShortcutsForContext();
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Footer context representing the current UI focus state.
 *
 * Semantic enum for context - determines which shortcuts to display.
 *
 * - task-feed: User is navigating the task feed list
 * - draft-textarea: User is editing a draft prompt
 * - session-card: User has a session card selected
 * - modal: A modal/dialog is open
 * - default: No specific context (fallback)
 */
export type FooterContext =
  | 'task-feed'
  | 'draft-textarea'
  | 'session-card'
  | 'modal'
  | 'default';

/**
 * Platform modifier key type.
 *
 * - Ctrl: Windows/Linux modifier
 * - Cmd: macOS modifier (⌘)
 */
export type PlatformModifier = 'Ctrl' | 'Cmd';

/**
 * Represents a keyboard shortcut for display.
 */
export interface Shortcut {
  /** Key combination (e.g., 'Ctrl+N', 'Enter', '↑↓') */
  keys: string;
  /** Action description (e.g., 'New Task', 'Launch Agent(s)') */
  action: string;
}

/**
 * Footer shortcuts for left and right sections.
 *
 * Left section contains context-sensitive shortcuts.
 * Right section contains global action (New Task).
 */
export interface FooterShortcuts {
  /** Context-sensitive shortcuts formatted as string */
  left: string;
  /** Global action (typically 'New Task') */
  right: string;
}

/**
 * Configuration for the footer shortcuts ViewModel.
 */
export interface FooterShortcutsConfig {
  /** Callback when shortcuts change */
  onShortcutsChange?: (shortcuts: FooterShortcuts) => void;
  /**
   * Platform override for testing.
   * If not specified, auto-detects from navigator.platform.
   */
  platformOverride?: 'mac' | 'windows' | 'linux';
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Detects the platform from the navigator object.
 *
 * @param navigatorPlatform - The navigator.platform string (optional for SSR)
 * @returns 'mac' | 'windows' | 'linux'
 */
export function detectPlatform(
  navigatorPlatform?: string,
): 'mac' | 'windows' | 'linux' {
  if (!navigatorPlatform) {
    // Default to 'linux' for SSR or when navigator is unavailable
    return 'linux';
  }

  const platform = navigatorPlatform.toLowerCase();

  if (platform.includes('mac') || platform.includes('darwin')) {
    return 'mac';
  }

  if (platform.includes('win')) {
    return 'windows';
  }

  return 'linux';
}

/**
 * Gets the platform modifier key based on the platform.
 *
 * @param platform - The detected platform
 * @returns 'Cmd' for Mac, 'Ctrl' for Windows/Linux
 */
export function getPlatformModifier(
  platform: 'mac' | 'windows' | 'linux',
): PlatformModifier {
  return platform === 'mac' ? 'Cmd' : 'Ctrl';
}

/**
 * Formats the agent text based on count (singular vs plural).
 *
 * @param count - Number of agents
 * @returns 'Agent' for count === 1, 'Agent(s)' otherwise
 */
export function formatAgentText(count: number): string {
  return count === 1 ? 'Agent' : 'Agent(s)';
}

/**
 * Formats an array of shortcuts into a display string with bullet separators.
 *
 * @param shortcuts - Array of shortcut objects
 * @returns Formatted string like "Enter Action1 • Tab Action2"
 */
export function formatShortcutsString(shortcuts: Shortcut[]): string {
  return shortcuts.map(s => `${s.keys} ${s.action}`).join(' • ');
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Footer Shortcuts.
 *
 * Manages state for context-sensitive keyboard shortcuts:
 * - Context tracking (task-feed, draft-textarea, session-card, modal, default)
 * - Platform-aware modifier keys (Ctrl vs Cmd)
 * - Agent count for singular/plural display
 * - Dynamic shortcut generation based on context
 *
 * This ViewModel exposes semantic state (enums) and computed shortcut strings.
 * The View layer handles rendering these values.
 */
export class FooterShortcutsVM {
  private config: FooterShortcutsConfig;
  private _context: FooterContext = 'default';
  private _selectedAgentCount: number = 1;
  private readonly _platform: 'mac' | 'windows' | 'linux';
  private readonly _platformModifier: PlatformModifier;

  /**
   * Creates a new FooterShortcutsVM instance.
   *
   * @param config - Configuration with callbacks and platform override
   */
  constructor(config: FooterShortcutsConfig = {}) {
    this.config = config;

    // Detect platform from override or navigator
    if (config.platformOverride) {
      this._platform = config.platformOverride;
    } else {
      // Use typeof check for SSR compatibility
      const navigatorPlatform =
        typeof navigator !== 'undefined' ? navigator.platform : undefined;
      this._platform = detectPlatform(navigatorPlatform);
    }

    this._platformModifier = getPlatformModifier(this._platform);
  }

  // ---------------------------------------------------------------------------
  // Context Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current footer context.
   */
  get context(): FooterContext {
    return this._context;
  }

  /**
   * Sets the current footer context.
   *
   * Triggers shortcut recalculation and callback notification.
   *
   * @param context - The new context
   */
  setContext(context: FooterContext): void {
    if (this._context !== context) {
      this._context = context;
      this.notifyChange();
    }
  }

  // ---------------------------------------------------------------------------
  // Agent Count Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the selected agent count.
   */
  get selectedAgentCount(): number {
    return this._selectedAgentCount;
  }

  /**
   * Sets the selected agent count for singular/plural display.
   *
   * @param count - Number of agents selected
   */
  setSelectedAgentCount(count: number): void {
    const normalizedCount = Math.max(1, count); // Minimum 1
    if (this._selectedAgentCount !== normalizedCount) {
      this._selectedAgentCount = normalizedCount;
      // Only notify if in draft-textarea context where agent count matters
      if (this._context === 'draft-textarea') {
        this.notifyChange();
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Platform Detection
  // ---------------------------------------------------------------------------

  /**
   * Gets the detected platform.
   */
  get platform(): 'mac' | 'windows' | 'linux' {
    return this._platform;
  }

  /**
   * Gets the platform modifier key.
   *
   * Returns 'Cmd' for Mac, 'Ctrl' for Windows/Linux.
   */
  get platformModifier(): PlatformModifier {
    return this._platformModifier;
  }

  /**
   * Gets the formatted "New Task" shortcut string.
   *
   * @returns 'Ctrl+N' for Windows/Linux, 'Cmd+N' for Mac
   */
  get newTaskShortcut(): string {
    return `${this._platformModifier}+N`;
  }

  // ---------------------------------------------------------------------------
  // Shortcut Generation
  // ---------------------------------------------------------------------------

  /**
   * Gets shortcuts for the current context.
   *
   * @returns Array of shortcuts appropriate for the current context
   */
  getShortcutsForContext(): Shortcut[] {
    return this.getShortcutsForContextType(this._context);
  }

  /**
   * Gets shortcuts for a specific context type.
   *
   * @param context - The context to get shortcuts for
   * @returns Array of shortcuts for that context
   */
  getShortcutsForContextType(context: FooterContext): Shortcut[] {
    switch (context) {
      case 'task-feed':
        return [
          { keys: '↑↓', action: 'Navigate' },
          { keys: 'Enter', action: 'Select Task' },
        ];

      case 'draft-textarea':
        return [
          { keys: 'Enter', action: `Launch ${formatAgentText(this._selectedAgentCount)}` },
          { keys: 'Shift+Enter', action: 'New Line' },
          { keys: 'Tab', action: 'Next Field' },
        ];

      case 'session-card':
        return [
          { keys: '↑↓', action: 'Navigate' },
          { keys: 'Enter', action: 'Review Session Details' },
        ];

      case 'modal':
        return [
          { keys: 'Esc', action: 'Cancel' },
          { keys: 'Tab', action: 'Next' },
          { keys: 'Shift+Tab', action: 'Previous' },
        ];

      case 'default':
      default:
        return [
          { keys: '↑↓', action: 'Navigate' },
          { keys: 'Enter', action: 'Select Task' },
        ];
    }
  }

  /**
   * Gets the formatted footer shortcuts for display.
   *
   * This is the main output used by the View layer.
   *
   * @returns Object with left and right shortcut strings
   */
  getFooterShortcuts(): FooterShortcuts {
    const shortcuts = this.getShortcutsForContext();
    return {
      left: formatShortcutsString(shortcuts),
      right: 'New Task',
    };
  }

  // ---------------------------------------------------------------------------
  // Computed Display Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets the left section shortcut string for the current context.
   */
  get leftShortcuts(): string {
    return formatShortcutsString(this.getShortcutsForContext());
  }

  /**
   * Gets the right section action text.
   *
   * Currently always 'New Task'.
   */
  get rightAction(): string {
    return 'New Task';
  }

  /**
   * Checks if the current context shows navigation shortcuts.
   */
  get hasNavigationShortcuts(): boolean {
    return ['task-feed', 'session-card', 'default'].includes(this._context);
  }

  /**
   * Checks if the current context shows submit/action shortcuts.
   */
  get hasSubmitShortcuts(): boolean {
    return this._context === 'draft-textarea';
  }

  /**
   * Checks if the current context is a modal.
   */
  get isModalContext(): boolean {
    return this._context === 'modal';
  }

  // ---------------------------------------------------------------------------
  // Private Helpers
  // ---------------------------------------------------------------------------

  /**
   * Notifies the callback of shortcut changes.
   */
  private notifyChange(): void {
    this.config.onShortcutsChange?.(this.getFooterShortcuts());
  }
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentActivity ViewModel
 *
 * Pure presentation ViewModel for the AgentActivity component. Encapsulates
 * all display logic: activity row computation from session events, row type
 * icon/color mapping, content formatting, overflow detection, and timestamp
 * display.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from agent events. Can be tested entirely without a browser or DOM.
 *
 * **Usage**:
 * ```typescript
 * const vm = new AgentActivityVM({
 *   events: [
 *     { timestamp: '10:23:15', type: 'thinking', content: 'Analyzing code' },
 *     { timestamp: '10:23:45', type: 'tool', content: 'Running tests', lastLine: 'All passed' },
 *   ],
 * });
 *
 * vm.title;          // 'Agent Activity'
 * vm.rows;           // [{ type: 'thinking', icon: '\u{1F4AD}', ... }, { type: 'tool', icon: '\u{1F527}', ... }]
 * vm.hasEvents;      // true
 * vm.eventCount;     // 2
 * ```
 */

// =============================================================================
// Agent event type definitions
// =============================================================================

/**
 * Represents a single agent activity event.
 *
 * Events are produced by the agent during session execution and represent
 * discrete activities: thinking, tool execution, or file editing.
 */
export interface AgentEvent {
  /** Display timestamp (e.g. '10:23:15') */
  timestamp: string;
  /** Discriminated event type */
  type: 'thinking' | 'tool' | 'file_edit';
  /** Human-readable description of the event */
  content: string;
  /**
   * Last line of tool output (only for 'tool' events).
   * Displayed as a monospace sub-line when present.
   */
  lastLine?: string;
}

// =============================================================================
// Row display configuration
// =============================================================================

/** Icon character for each event type. */
const EVENT_ICONS: Record<AgentEvent['type'], string> = {
  thinking: '\u{1F4AD}', // 💭
  tool: '\u{1F527}', // 🔧
  file_edit: '\u{1F4DD}', // 📝
};

/**
 * Returns the emoji icon for a given event type.
 *
 * @param type - The event type
 * @returns Emoji character for the event type
 */
export const getEventIcon = (type: AgentEvent['type']): string => {
  return EVENT_ICONS[type] ?? '';
};

// =============================================================================
// Activity row model
// =============================================================================

/**
 * A fully computed activity row ready for rendering.
 *
 * The View component renders an array of these rows without any
 * further computation.
 */
export interface ActivityRow {
  /** Event type discriminator */
  type: AgentEvent['type'];
  /** Emoji icon for the event type (e.g. '\u{1F4AD}' for thinking) */
  icon: string;
  /** Display timestamp (e.g. '10:23:15') */
  timestamp: string;
  /** Main content text */
  content: string;
  /**
   * Last line of tool output, or undefined.
   * When present, rendered as monospace sub-text below the content.
   */
  lastLine: string | undefined;
}

// =============================================================================
// Maximum visible rows
// =============================================================================

/**
 * Default maximum number of visible rows before overflow is indicated.
 *
 * When the event count exceeds this limit, overflow information is
 * exposed via the ViewModel so the View can display a count.
 */
const DEFAULT_MAX_VISIBLE_ROWS = 50;

// =============================================================================
// Pure helper functions
// =============================================================================

/**
 * Converts a raw AgentEvent into a fully computed ActivityRow.
 *
 * @param event - The raw event data
 * @returns A row object ready for rendering
 */
export const eventToRow = (event: AgentEvent): ActivityRow => ({
  type: event.type,
  icon: getEventIcon(event.type),
  timestamp: event.timestamp,
  content: event.content,
  lastLine: event.type === 'tool' ? event.lastLine : undefined,
});

/**
 * Converts an array of raw events into computed activity rows.
 *
 * @param events - Array of raw agent events
 * @returns Array of activity rows ready for rendering
 */
export const eventsToRows = (events: readonly AgentEvent[]): ActivityRow[] =>
  events.map(eventToRow);

/**
 * Returns a truncated slice of rows and an overflow count.
 *
 * When the total number of rows exceeds `maxVisible`, only the last
 * `maxVisible` rows are returned (most recent activity is at the bottom).
 *
 * @param rows - All activity rows
 * @param maxVisible - Maximum number of rows to show
 * @returns Object with visible rows and overflow count
 */
export const computeVisibleRows = (
  rows: readonly ActivityRow[],
  maxVisible: number = DEFAULT_MAX_VISIBLE_ROWS,
): { visibleRows: ActivityRow[]; overflowCount: number } => {
  if (rows.length <= maxVisible) {
    return { visibleRows: [...rows], overflowCount: 0 };
  }
  const overflowCount = rows.length - maxVisible;
  const visibleRows = rows.slice(overflowCount);
  return { visibleRows, overflowCount };
};

// =============================================================================
// ViewModel Props Interface (output to View)
// =============================================================================

/**
 * Props interface for the AgentActivityView component.
 *
 * This is the contract between the ViewModel and the View. Every value the
 * View needs to render is explicitly listed here -- no raw event arrays, no
 * context reads, no side effects. The View is a pure function of these props.
 */
export interface AgentActivityViewProps {
  /** Section title (e.g. 'Agent Activity') */
  title: string;

  /** Whether there are any events to display */
  hasEvents: boolean;

  /** Total number of events (before overflow truncation) */
  eventCount: number;

  /** Activity rows to render (possibly truncated for overflow) */
  rows: ActivityRow[];

  /** Whether some rows are hidden due to overflow */
  hasOverflow: boolean;

  /** Number of hidden rows (0 if no overflow) */
  overflowCount: number;
}

// =============================================================================
// ViewModel Configuration (input)
// =============================================================================

/**
 * Configuration for constructing an AgentActivityVM.
 *
 * These are the external inputs from the Connected wrapper: event data
 * from mock data or live SSE subscriptions.
 */
export interface AgentActivityVMConfig {
  /** Array of agent activity events to display */
  events: readonly AgentEvent[];

  /**
   * Maximum number of rows to display before showing overflow.
   * Defaults to 50 if not specified.
   */
  maxVisibleRows?: number;
}

// =============================================================================
// Scroll Position Type
// =============================================================================

/**
 * Semantic scroll position state for time-travel navigation.
 *
 * - 'top': Viewing the oldest event (first in timeline)
 * - 'middle': Viewing events in the middle of the timeline
 * - 'bottom': Viewing the newest event (default, auto-scroll active)
 * - 'custom': Viewing a specific event with auto-scroll paused
 */
export type ScrollPosition = 'top' | 'middle' | 'bottom' | 'custom';

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the AgentActivity component.
 *
 * Encapsulates all display logic for agent activity: event-to-row mapping,
 * icon assignment, overflow computation, and event counting. Produces an
 * `AgentActivityViewProps` that the View can render without any business
 * logic.
 *
 * Also provides time-travel and branching capabilities for navigating
 * through the agent's execution history and potentially creating branch
 * points for alternative execution paths.
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class AgentActivityVM {
  private config: AgentActivityVMConfig;

  // -------------------------------------------------------------------------
  // Time-travel and branching state
  // -------------------------------------------------------------------------

  /**
   * Whether auto-scroll is paused.
   *
   * When paused, the view will not automatically scroll to show new events,
   * allowing the user to browse historical events (time-travel mode).
   */
  private _isAutoScrollPaused: boolean = false;

  /**
   * Currently selected event index for potential branching.
   *
   * When non-null, indicates the user has selected a specific event as a
   * potential branch point. This is separate from navigation - selection
   * is an explicit action for branching.
   */
  private _selectedEventIndex: number | null = null;

  /**
   * Current navigation target event index.
   *
   * Tracks which event the user has navigated to for time-travel viewing.
   * Used to compute scroll position state.
   */
  private _navigatedEventIndex: number | null = null;

  /**
   * Creates a new AgentActivityVM.
   *
   * @param config - External state needed to compute view props
   */
  constructor(config: AgentActivityVMConfig) {
    this.config = config;
  }

  /**
   * Updates the VM configuration (e.g. when reactive state changes).
   *
   * @param updates - Partial configuration updates
   */
  update(updates: Partial<AgentActivityVMConfig>): void {
    this.config = { ...this.config, ...updates };
  }

  // -- Derived getters --

  /** Section heading text. */
  get title(): string {
    return 'Agent Activity';
  }

  /** Whether there are any events to display. */
  get hasEvents(): boolean {
    return this.config.events.length > 0;
  }

  /** Total number of events (before overflow truncation). */
  get eventCount(): number {
    return this.config.events.length;
  }

  /** All activity rows computed from events (before overflow truncation). */
  get allRows(): ActivityRow[] {
    return eventsToRows(this.config.events);
  }

  /** Maximum visible row count from config or default. */
  private get maxVisibleRows(): number {
    return this.config.maxVisibleRows ?? DEFAULT_MAX_VISIBLE_ROWS;
  }

  /** Computed visible rows and overflow information. */
  private get overflowResult(): { visibleRows: ActivityRow[]; overflowCount: number } {
    return computeVisibleRows(this.allRows, this.maxVisibleRows);
  }

  /** Activity rows to render (possibly truncated for overflow). */
  get rows(): ActivityRow[] {
    return this.overflowResult.visibleRows;
  }

  /** Whether some rows are hidden due to overflow. */
  get hasOverflow(): boolean {
    return this.overflowResult.overflowCount > 0;
  }

  /** Number of hidden rows (0 if no overflow). */
  get overflowCount(): number {
    return this.overflowResult.overflowCount;
  }

  // -- Convenience: produce the full props object --

  /**
   * Produces the complete AgentActivityViewProps for the View component.
   *
   * This is a convenience method that assembles all getters into a single
   * plain object. Useful for passing to the View in the Connected wrapper.
   */
  get viewProps(): AgentActivityViewProps {
    return {
      title: this.title,
      hasEvents: this.hasEvents,
      eventCount: this.eventCount,
      rows: this.rows,
      hasOverflow: this.hasOverflow,
      overflowCount: this.overflowCount,
    };
  }

  // -------------------------------------------------------------------------
  // Time-travel and branching getters
  // -------------------------------------------------------------------------

  /**
   * Whether auto-scroll is currently paused.
   *
   * When true, the view is in time-travel mode and will not automatically
   * scroll to show new events.
   */
  get isAutoScrollPaused(): boolean {
    return this._isAutoScrollPaused;
  }

  /**
   * Currently selected event index for potential branching.
   *
   * Returns null when no event is selected.
   */
  get selectedEventIndex(): number | null {
    return this._selectedEventIndex;
  }

  /**
   * Computed branch point based on current selection.
   *
   * Returns the selected event index when a valid selection exists,
   * or null when no selection or the selection is invalid.
   */
  get branchPoint(): number | null {
    if (this._selectedEventIndex === null) {
      return null;
    }
    // Validate that the selection is within bounds
    if (this._selectedEventIndex < 0 || this._selectedEventIndex >= this.eventCount) {
      return null;
    }
    return this._selectedEventIndex;
  }

  /**
   * Whether branching is possible from the current selection.
   *
   * Returns true only when:
   * - There are events in the timeline
   * - A valid event is selected
   */
  get canBranch(): boolean {
    if (!this.hasEvents) {
      return false;
    }
    return this.branchPoint !== null;
  }

  /**
   * Semantic scroll position state for the current view.
   *
   * - 'bottom': Default state, auto-scroll active, showing newest events
   * - 'top': Navigated to the first event (oldest)
   * - 'middle': Navigated to an event in the middle of the timeline
   * - 'custom': Auto-scroll paused at an arbitrary position
   */
  get scrollPosition(): ScrollPosition {
    // Default state: not paused, viewing bottom (newest)
    if (!this._isAutoScrollPaused) {
      return 'bottom';
    }

    // When paused, check if we have a navigation target
    if (this._navigatedEventIndex !== null && this.hasEvents) {
      if (this._navigatedEventIndex === 0) {
        return 'top';
      }
      if (this._navigatedEventIndex === this.eventCount - 1) {
        return 'bottom';
      }
      return 'middle';
    }

    // Paused but no specific navigation target
    return 'custom';
  }

  // -------------------------------------------------------------------------
  // Time-travel and branching methods
  // -------------------------------------------------------------------------

  /**
   * Pauses auto-scroll for time-travel navigation.
   *
   * Call this when the user starts browsing historical events.
   * Auto-scroll will remain paused until resumeAutoScroll() is called.
   */
  pauseAutoScroll(): void {
    this._isAutoScrollPaused = true;
  }

  /**
   * Resumes auto-scroll and clears any event selection.
   *
   * Call this when the user wants to return to following live activity.
   * This also clears any event selection to reset the branching state.
   */
  resumeAutoScroll(): void {
    this._isAutoScrollPaused = false;
    this._selectedEventIndex = null;
    this._navigatedEventIndex = null;
  }

  /**
   * Selects an event for potential branching.
   *
   * This also pauses auto-scroll to keep the selection visible.
   * If the index is out of range, the operation is ignored.
   *
   * @param index - The event index to select (0-based)
   */
  selectEventForBranch(index: number): void {
    // Ignore out-of-range indices
    if (index < 0 || index >= this.eventCount) {
      return;
    }
    this._selectedEventIndex = index;
    this._isAutoScrollPaused = true;
  }

  /**
   * Clears the current event selection.
   *
   * Does not affect auto-scroll state - the user may still be browsing
   * but no longer has an event selected for branching.
   */
  clearSelection(): void {
    this._selectedEventIndex = null;
  }

  /**
   * Navigates to a specific event in the timeline.
   *
   * This is for time-travel viewing - jumping to a specific point in
   * history. This also pauses auto-scroll to keep the target visible.
   * If the index is out of range, the operation is ignored.
   *
   * @param index - The event index to navigate to (0-based)
   */
  navigateToEvent(index: number): void {
    // Ignore out-of-range indices
    if (index < 0 || index >= this.eventCount) {
      return;
    }
    this._navigatedEventIndex = index;
    this._isAutoScrollPaused = true;
  }

  /**
   * Gets the indices of events that can serve as branch points.
   *
   * Currently, all non-thinking events can be branch points. Thinking
   * events represent internal state that shouldn't be branched from.
   *
   * @returns Array of event indices that are valid branch points
   */
  getBranchableEvents(): number[] {
    const branchable: number[] = [];
    const events = this.config.events;
    for (let i = 0; i < events.length; i++) {
      // All non-thinking events can be branched from
      if (events[i]!.type !== 'thinking') {
        branchable.push(i);
      }
    }
    return branchable;
  }
}

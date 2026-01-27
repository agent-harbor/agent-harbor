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
  thinking: '\u{1F4AD}',   // 💭
  tool: '\u{1F527}',       // 🔧
  file_edit: '\u{1F4DD}',  // 📝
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
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class AgentActivityVM {
  private config: AgentActivityVMConfig;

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
}

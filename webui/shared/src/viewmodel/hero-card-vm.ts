/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-6: Hero Card ViewModel
 *
 * Specialized ViewModel for the currently active action with docking behavior
 * and elapsed time tracking. The hero card displays the currently executing
 * action in the activity timeline.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. The View layer handles actual
 * rendering, animations, and visual effects.
 *
 * **Key Behaviors** (from spec Section 2.3):
 * - Hero card displays the currently executing action
 * - Position: Chronologically in timeline; docks to bottom when scrolled out of view
 * - Style: Bold border, accent color, prominent (View layer handles this)
 * - Time display: Elapsed duration while active (e.g., "00:45"), freezes to end time on completion
 * - Stop button: Visible for running commands
 *
 * **Time Formatting**:
 * - While active: "MM:SS" format showing elapsed time (e.g., "01:23")
 * - On completion: Freeze to final elapsed time
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const heroCard = new HeroCardVM({
 *   onStop: (cardId) => handleStopAction(cardId),
 *   onComplete: (cardId, finalTimeMs) => handleComplete(cardId, finalTimeMs),
 * });
 *
 * heroCard.setCard('card-1', 'ran', Date.now());
 * heroCard.tick(Date.now());
 * heroCard.dock();
 * heroCard.stop();
 * heroCard.complete();
 * ```
 */

import type { ActivityCardType } from './activity-card-vm.js';
export type { ActivityCardType };

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * State of the hero card.
 *
 * - idle: No active card
 * - active: Card is actively running
 * - completed: Card has finished (time frozen)
 */
export type HeroCardState = 'idle' | 'active' | 'completed';

/**
 * Configuration for the HeroCardVM.
 */
export interface HeroCardConfig {
  /** Callback when stop is requested */
  onStop?: (cardId: string) => void;
  /** Callback when card completes */
  onComplete?: (cardId: string, finalTimeMs: number) => void;
  /** Callback when docking state changes */
  onDockChange?: (isDocked: boolean) => void;
  /** Callback when a card is set or cleared */
  onCardChange?: (cardId: string | null, cardType: ActivityCardType | null) => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Formats milliseconds as MM:SS string.
 *
 * @param elapsedMs - Elapsed time in milliseconds
 * @returns Formatted time string (e.g., "01:23", "00:05", "59:59")
 */
export function formatElapsedTime(elapsedMs: number): string {
  // Handle negative values - treat as 0
  if (elapsedMs < 0) {
    elapsedMs = 0;
  }

  // Convert to seconds
  const totalSeconds = Math.floor(elapsedMs / 1000);

  // Extract minutes and seconds
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;

  // Format with leading zeros
  const minutesStr = String(minutes).padStart(2, '0');
  const secondsStr = String(seconds).padStart(2, '0');

  return `${minutesStr}:${secondsStr}`;
}

/**
 * Determines if a card type supports the stop action.
 *
 * Only 'ran' type cards (commands) can be stopped.
 *
 * @param cardType - Type of the card
 * @returns True if the card type supports stopping
 */
export function canStopCardType(cardType: ActivityCardType | null): boolean {
  return cardType === 'ran';
}

/**
 * Calculates elapsed time from a start timestamp to now.
 *
 * @param startTimestamp - Start time in milliseconds since epoch
 * @param now - Current time in milliseconds since epoch
 * @returns Elapsed time in milliseconds
 */
export function calculateElapsedMs(startTimestamp: number, now: number): number {
  return Math.max(0, now - startTimestamp);
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Hero Card (currently active action).
 *
 * Manages state for the hero card:
 * - Current card identity (ID, type)
 * - Docking state (whether card is docked to bottom of view)
 * - Elapsed time tracking (tick updates)
 * - Display time formatting (MM:SS)
 * - Stop button visibility
 * - Completion handling (freezes time)
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (colors, styling).
 */
export class HeroCardVM {
  private config: HeroCardConfig;

  private _cardId: string | null = null;
  private _cardType: ActivityCardType | null = null;
  private _startTimestamp: number | null = null;
  private _state: HeroCardState = 'idle';
  private _isDocked: boolean = false;
  private _elapsedMs: number = 0;
  private _frozenTimeMs: number | null = null;

  /**
   * Creates a new HeroCardVM instance.
   *
   * @param config - Configuration with callbacks
   */
  constructor(config: HeroCardConfig = {}) {
    this.config = config;
  }

  // ---------------------------------------------------------------------------
  // Card Identity
  // ---------------------------------------------------------------------------

  /**
   * Gets the ID of the current hero card.
   *
   * Returns null if no card is set.
   */
  get cardId(): string | null {
    return this._cardId;
  }

  /**
   * Gets the type of the current hero card.
   *
   * Returns null if no card is set.
   */
  get cardType(): ActivityCardType | null {
    return this._cardType;
  }

  /**
   * Gets the current state of the hero card.
   */
  get state(): HeroCardState {
    return this._state;
  }

  /**
   * Whether there is currently an active card.
   */
  get hasCard(): boolean {
    return this._cardId !== null;
  }

  /**
   * Whether the hero card is currently active (running).
   */
  get isActive(): boolean {
    return this._state === 'active';
  }

  /**
   * Whether the hero card is completed (time frozen).
   */
  get isCompleted(): boolean {
    return this._state === 'completed';
  }

  /**
   * Whether the hero card is idle (no card set).
   */
  get isIdle(): boolean {
    return this._state === 'idle';
  }

  // ---------------------------------------------------------------------------
  // Docking State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the hero card is docked.
   *
   * The hero card docks to the bottom of the view when
   * it scrolls out of the visible area.
   */
  get isDocked(): boolean {
    return this._isDocked;
  }

  /**
   * Docks the hero card to the bottom of the view.
   *
   * Called by the View layer when the hero card scrolls out of view.
   */
  dock(): void {
    if (this._isDocked) {
      return; // Already docked
    }

    this._isDocked = true;

    if (this.config.onDockChange) {
      this.config.onDockChange(true);
    }
  }

  /**
   * Undocks the hero card (returns to inline position).
   *
   * Called by the View layer when the hero card scrolls back into view.
   */
  undock(): void {
    if (!this._isDocked) {
      return; // Already undocked
    }

    this._isDocked = false;

    if (this.config.onDockChange) {
      this.config.onDockChange(false);
    }
  }

  /**
   * Sets the docked state directly.
   *
   * @param docked - Whether the card should be docked
   */
  setDocked(docked: boolean): void {
    if (docked) {
      this.dock();
    } else {
      this.undock();
    }
  }

  // ---------------------------------------------------------------------------
  // Elapsed Time
  // ---------------------------------------------------------------------------

  /**
   * Gets the elapsed time in milliseconds.
   *
   * When completed, returns the frozen final time.
   * When active, returns the current elapsed time.
   * When idle, returns 0.
   */
  get elapsedMs(): number {
    if (this._frozenTimeMs !== null) {
      return this._frozenTimeMs;
    }
    return this._elapsedMs;
  }

  /**
   * Gets the formatted display time.
   *
   * Returns "MM:SS" format (e.g., "01:23", "00:05").
   * Returns "00:00" when idle.
   */
  get displayTime(): string {
    return formatElapsedTime(this.elapsedMs);
  }

  /**
   * Gets the start timestamp of the current action.
   *
   * Returns null if no card is set.
   */
  get startTimestamp(): number | null {
    return this._startTimestamp;
  }

  /**
   * Updates the elapsed time based on the current time.
   *
   * Called by the View layer (typically via setInterval) while active.
   * Has no effect if the card is completed (time is frozen).
   *
   * @param now - Current time in milliseconds since epoch (defaults to Date.now())
   */
  tick(now: number = Date.now()): void {
    // No effect if not active
    if (this._state !== 'active') {
      return;
    }

    // No effect if no start timestamp
    if (this._startTimestamp === null) {
      return;
    }

    this._elapsedMs = calculateElapsedMs(this._startTimestamp, now);
  }

  /**
   * Manually sets the elapsed time.
   *
   * Has no effect if completed (time is frozen).
   *
   * @param elapsedMs - Elapsed time in milliseconds
   */
  setElapsedMs(elapsedMs: number): void {
    // No effect if completed (time is frozen)
    if (this._state === 'completed') {
      return;
    }

    this._elapsedMs = Math.max(0, elapsedMs);
  }

  // ---------------------------------------------------------------------------
  // Stop Action
  // ---------------------------------------------------------------------------

  /**
   * Whether the stop button should be visible.
   *
   * Stop is only available for 'ran' type cards that are active.
   */
  get canStop(): boolean {
    return this._state === 'active' && canStopCardType(this._cardType);
  }

  /**
   * Requests stopping the current action.
   *
   * Only has effect if the card can be stopped (active 'ran' card).
   * Triggers the onStop callback if configured.
   *
   * Note: This only requests the stop; the actual completion
   * should be signaled by calling complete() after the stop is processed.
   */
  stop(): void {
    if (!this.canStop) {
      return;
    }

    if (this._cardId && this.config.onStop) {
      this.config.onStop(this._cardId);
    }
  }

  // ---------------------------------------------------------------------------
  // Card Management
  // ---------------------------------------------------------------------------

  /**
   * Sets a new hero card.
   *
   * Clears any previous card and starts tracking a new one.
   * The card starts in 'active' state with elapsed time at 0.
   *
   * @param cardId - ID of the card
   * @param cardType - Type of the card
   * @param startTimestamp - When the action started (milliseconds since epoch, defaults to Date.now())
   */
  setCard(cardId: string, cardType: ActivityCardType, startTimestamp: number = Date.now()): void {
    // Clear any previous card state
    this._cardId = cardId;
    this._cardType = cardType;
    this._startTimestamp = startTimestamp;
    this._state = 'active';
    this._elapsedMs = 0;
    this._frozenTimeMs = null;
    // Note: We don't automatically undock here; the View layer controls docking
    // based on scroll position

    if (this.config.onCardChange) {
      this.config.onCardChange(cardId, cardType);
    }
  }

  /**
   * Clears the current hero card.
   *
   * Resets all state to idle.
   */
  clearCard(): void {
    const hadCard = this._cardId !== null;

    this._cardId = null;
    this._cardType = null;
    this._startTimestamp = null;
    this._state = 'idle';
    this._elapsedMs = 0;
    this._frozenTimeMs = null;
    this._isDocked = false;

    if (hadCard && this.config.onCardChange) {
      this.config.onCardChange(null, null);
    }

    if (this.config.onDockChange && this._isDocked) {
      this.config.onDockChange(false);
    }
  }

  /**
   * Marks the current card as completed.
   *
   * Freezes the elapsed time to the current value.
   * The hero card can transition from 'active' to 'completed', then typically
   * the card becomes a regular timeline card and clearCard() is called.
   *
   * @param finalTimeMs - Optional explicit final time in milliseconds (defaults to current elapsed)
   */
  complete(finalTimeMs?: number): void {
    // Only complete if active
    if (this._state !== 'active') {
      return;
    }

    // Freeze the time
    this._frozenTimeMs = finalTimeMs ?? this._elapsedMs;
    this._state = 'completed';

    if (this._cardId && this.config.onComplete) {
      this.config.onComplete(this._cardId, this._frozenTimeMs);
    }
  }

  /**
   * Completes and immediately clears the card.
   *
   * Convenience method for transitioning a hero card to a regular card.
   *
   * @param finalTimeMs - Optional explicit final time in milliseconds
   */
  completeAndClear(finalTimeMs?: number): void {
    this.complete(finalTimeMs);
    this.clearCard();
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    if (this._state === 'idle') {
      return 'idle';
    }

    const parts: string[] = [];
    parts.push(`${this._cardType}(${this._cardId})`);
    parts.push(this._state);
    parts.push(this.displayTime);

    if (this._isDocked) {
      parts.push('docked');
    }

    return parts.join(' | ');
  }

  /**
   * Gets the elapsed time in whole seconds.
   */
  get elapsedSeconds(): number {
    return Math.floor(this.elapsedMs / 1000);
  }

  /**
   * Gets the elapsed time in whole minutes.
   */
  get elapsedMinutes(): number {
    return Math.floor(this.elapsedMs / 60000);
  }

  /**
   * Whether the elapsed time has exceeded a given threshold.
   *
   * @param thresholdMs - Threshold in milliseconds
   * @returns True if elapsed time exceeds threshold
   */
  hasExceeded(thresholdMs: number): boolean {
    return this.elapsedMs > thresholdMs;
  }

  /**
   * Whether this is a command card (ran type).
   */
  get isCommand(): boolean {
    return this._cardType === 'ran';
  }

  /**
   * Whether this is a thought card.
   */
  get isThought(): boolean {
    return this._cardType === 'thought';
  }

  /**
   * Whether this is an edit card.
   */
  get isEdit(): boolean {
    return this._cardType === 'edited';
  }

  /**
   * Whether this is a read card.
   */
  get isRead(): boolean {
    return this._cardType === 'read';
  }

  /**
   * Whether this is a delete card.
   */
  get isDelete(): boolean {
    return this._cardType === 'deleted';
  }
}

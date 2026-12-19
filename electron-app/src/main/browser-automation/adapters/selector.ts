/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Selector utility for DOM element targeting with fallback support.
 * Provides a fluent API for creating selectors with multiple fallback options
 * for reliable element targeting across different service versions.
 *
 * Best practices for selectors:
 * 1. Prefer data-testid attributes when available
 * 2. Use aria-label for accessibility-related elements
 * 3. Use CSS selectors as fallbacks
 * 4. Avoid xpath when possible (less stable)
 *
 * @see docs/ChatServiceAdapter.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import type { Frame, ElementHandle } from 'playwright';
import { ChatError } from './errors.js';
import type { AutomationBrowserRuntime, BrowserMajorRange } from './runtime.js';

/**
 * Selector with fallback options for reliable element targeting.
 * Prefers data-testid and aria-label attributes for stability.
 */
export interface Selector {
  /** Primary selector (prefer data-testid or aria-label) */
  primary: string;
  /** Fallback selectors in priority order */
  fallbacks: string[];
  /** Human-readable description for debugging */
  description: string;
  /** Dated runtime observations behind this selector chain */
  observations?: SelectorObservation[];
}

/**
 * Runtime observation metadata for a selector chain.
 * Keeps the "when did we observe this UI?" log close to the fallback selectors.
 */
export interface SelectorObservation {
  /** UTC ISO date when the selector chain was observed to work */
  observedAt: string;
  /** Optional Chromium major range that observation covered */
  browserMajorRange?: BrowserMajorRange;
  /** Optional short note describing the UI/browser variant */
  notes?: string;
}

/**
 * Default timeout for waitOn operations in milliseconds.
 */
const DEFAULT_WAIT_TIMEOUT = 10000;

/**
 * Polling interval for waitOn operations in milliseconds.
 */
const WAIT_POLL_INTERVAL = 100;

/**
 * Options for waiting on an element.
 */
export interface WaitOptions {
  /** Timeout in milliseconds (default: 10000) */
  timeout?: number;
  /** Optional runtime metadata for richer diagnostics */
  runtime?: AutomationBrowserRuntime;
}

/**
 * Builder class for creating selectors with a fluent API.
 * Implements the Selector interface and provides methods for
 * finding and waiting for elements.
 *
 * @example
 * ```typescript
 * // Create a selector with fallbacks
 * const inputSelector = selector('[data-testid="prompt-input"]')
 *   .withFallback('[aria-label="Message input"]')
 *   .withFallback('textarea.chat-input')
 *   .withDescription('Chat prompt input field');
 *
 * // Find the element
 * const input = await inputSelector.findOn(frame);
 * if (input) {
 *   await input.fill('Hello, world!');
 * }
 *
 * // Or wait for it with timeout
 * const input = await inputSelector.waitOn(frame, { timeout: 5000 });
 * ```
 */
export class SelectorBuilder implements Selector {
  /** Primary selector (prefer data-testid or aria-label) */
  primary: string;

  /** Fallback selectors in priority order */
  fallbacks: string[] = [];

  /** Human-readable description for debugging */
  description: string = '';

  /** Dated observation log for runtime-aware selector maintenance */
  observations: SelectorObservation[] = [];

  /**
   * Create a new SelectorBuilder.
   *
   * @param primary - The primary selector to use
   */
  constructor(primary: string) {
    this.primary = primary;
  }

  /**
   * Add a fallback selector to try if the primary selector fails.
   * Fallbacks are tried in the order they are added.
   *
   * @param fallback - A CSS selector to use as fallback
   * @returns This builder for chaining
   */
  withFallback(fallback: string): this {
    this.fallbacks.push(fallback);
    return this;
  }

  /**
   * Set a human-readable description for debugging.
   * This description is used in error messages.
   *
   * @param desc - Description of what this selector targets
   * @returns This builder for chaining
   */
  withDescription(desc: string): this {
    this.description = desc;
    return this;
  }

  /**
   * Attach an observation record to this selector chain.
   *
   * @param observation - Dated selector/runtime note
   * @returns This builder for chaining
   */
  withObservation(observation: SelectorObservation): this {
    this.observations.push({
      observedAt: observation.observedAt,
      browserMajorRange: observation.browserMajorRange
        ? { ...observation.browserMajorRange }
        : undefined,
      notes: observation.notes,
    });
    return this;
  }

  /**
   * Get all selectors to try in order (primary + fallbacks).
   *
   * @returns Array of all selectors in priority order
   */
  all(): string[] {
    return [this.primary, ...this.fallbacks];
  }

  /**
   * Try to find an element using selectors in order.
   * Returns the first matching element, or null if none found.
   *
   * This method does NOT wait for elements to appear.
   * Use waitOn() if you need to wait for an element.
   *
   * @param frame - The Playwright Frame to search in
   * @returns The first matching ElementHandle, or null if not found
   */
  async findOn(frame: Frame): Promise<ElementHandle | null> {
    for (const sel of this.all()) {
      try {
        const element = await frame.$(sel);
        if (element) {
          return element;
        }
      } catch {
        // Selector might be invalid, try next one
        continue;
      }
    }
    return null;
  }

  /**
   * Wait for an element to appear using selectors with fallback.
   * Polls for the element until found or timeout is reached.
   *
   * @param frame - The Playwright Frame to search in
   * @param options - Wait options including timeout
   * @returns The found ElementHandle
   * @throws ChatError with code 'ElementNotFound' if timeout is reached
   */
  async waitOn(frame: Frame, options?: WaitOptions): Promise<ElementHandle> {
    const timeout = options?.timeout ?? DEFAULT_WAIT_TIMEOUT;
    const startTime = Date.now();

    while (Date.now() - startTime < timeout) {
      const element = await this.findOn(frame);
      if (element) {
        return element;
      }
      await new Promise(resolve => setTimeout(resolve, WAIT_POLL_INTERVAL));
    }

    // Build a descriptive error message
    const selectorList = this.all().join(', ');
    const desc = this.description || this.primary;
    throw ChatError.elementNotFound(selectorList, desc, {
      runtime: options?.runtime,
      observations: this.observations,
    });
  }

  /**
   * Find all elements matching the selectors.
   * Tries each selector and returns all matches from the first selector
   * that has any matches.
   *
   * @param frame - The Playwright Frame to search in
   * @returns Array of matching ElementHandles (may be empty)
   */
  async findAllOn(frame: Frame): Promise<ElementHandle[]> {
    for (const sel of this.all()) {
      try {
        const elements = await frame.$$(sel);
        if (elements.length > 0) {
          return elements;
        }
      } catch {
        // Selector might be invalid, try next one
        continue;
      }
    }
    return [];
  }

  /**
   * Check if an element matching the selector exists.
   *
   * @param frame - The Playwright Frame to search in
   * @returns True if at least one matching element exists
   */
  async existsOn(frame: Frame): Promise<boolean> {
    const element = await this.findOn(frame);
    return element !== null;
  }

  /**
   * Create a string representation of this selector.
   * Useful for debugging and error messages.
   *
   * @returns String representation
   */
  toString(): string {
    const desc = this.description ? ` (${this.description})` : '';
    const fallbacks = this.fallbacks.length > 0 ? ` [+${this.fallbacks.length} fallbacks]` : '';
    const observations = this.observations.length > 0 ? ` [obs:${this.observations.length}]` : '';
    return `Selector: ${this.primary}${fallbacks}${observations}${desc}`;
  }

  /**
   * Convert to a plain Selector interface object.
   * Useful for serialization.
   *
   * @returns A plain Selector object
   */
  toSelector(): Selector {
    return {
      primary: this.primary,
      fallbacks: [...this.fallbacks],
      description: this.description,
      observations: this.observations.map(observation => ({
        observedAt: observation.observedAt,
        browserMajorRange: observation.browserMajorRange
          ? { ...observation.browserMajorRange }
          : undefined,
        notes: observation.notes,
      })),
    };
  }
}

/**
 * Create a new selector with the given primary selector.
 * This is a convenience function for creating SelectorBuilder instances.
 *
 * @param primary - The primary CSS selector
 * @returns A new SelectorBuilder instance
 *
 * @example
 * ```typescript
 * const btn = selector('[data-testid="send-button"]')
 *   .withFallback('button[aria-label="Send"]')
 *   .withDescription('Send message button');
 * ```
 */
export function selector(primary: string): SelectorBuilder {
  return new SelectorBuilder(primary);
}

/**
 * Create a selector from a data-testid attribute.
 * Convenience function for the common pattern of selecting by testid.
 *
 * @param testId - The data-testid value
 * @returns A new SelectorBuilder instance
 *
 * @example
 * ```typescript
 * const input = testId('prompt-input').withDescription('Prompt input field');
 * ```
 */
export function testId(testId: string): SelectorBuilder {
  return new SelectorBuilder(`[data-testid="${testId}"]`);
}

/**
 * Create a selector from an aria-label attribute.
 * Convenience function for selecting by accessibility label.
 *
 * @param label - The aria-label value
 * @returns A new SelectorBuilder instance
 *
 * @example
 * ```typescript
 * const closeBtn = ariaLabel('Close dialog').withDescription('Close button');
 * ```
 */
export function ariaLabel(label: string): SelectorBuilder {
  return new SelectorBuilder(`[aria-label="${label}"]`);
}

/**
 * Create a selector from a role and optional name.
 * Uses ARIA role for semantic selection.
 *
 * @param role - The ARIA role
 * @param name - Optional accessible name
 * @returns A new SelectorBuilder instance
 *
 * @example
 * ```typescript
 * const sendBtn = role('button', 'Send').withDescription('Send button');
 * ```
 */
export function role(role: string, name?: string): SelectorBuilder {
  const sel = name ? `[role="${role}"][aria-label="${name}"]` : `[role="${role}"]`;
  return new SelectorBuilder(sel);
}

/**
 * Create a SelectorBuilder from a plain Selector object.
 * Useful for deserializing selectors.
 *
 * @param sel - A plain Selector object
 * @returns A new SelectorBuilder instance
 */
export function fromSelector(sel: Selector): SelectorBuilder {
  const builder = new SelectorBuilder(sel.primary);
  for (const fallback of sel.fallbacks) {
    builder.withFallback(fallback);
  }
  builder.withDescription(sel.description);
  return builder;
}

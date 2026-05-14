/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Executor Summary ViewModel
 *
 * Pure presentation ViewModel for the ExecutorSummary component. Encapsulates
 * all state logic: count formatting, per-OS badge data, and availability status.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from executor summary data. Can be tested entirely without a browser or DOM.
 */

import type { ExecutorSummaryResponse, OsExecutorCount } from '../api.js';

// =============================================================================
// Types
// =============================================================================

/** Availability status enum for the executor fleet. */
export type AvailabilityStatus = 'all_available' | 'partial' | 'none_available' | 'empty';

/** Per-OS badge data for rendering. */
export interface OsBadgeData {
  /** OS name (e.g. "linux", "macos", "windows") */
  os: string;
  /** Display label (e.g. "Linux", "macOS", "Windows") */
  label: string;
  /** Total executors for this OS */
  total: number;
  /** Available executors for this OS */
  available: number;
  /** Formatted count string (e.g. "2/3") */
  countText: string;
  /** Tailwind color class for the badge */
  color: string;
}

// =============================================================================
// Pure helper functions
// =============================================================================

/** OS display name mapping. */
const OS_LABELS: Record<string, string> = {
  linux: 'Linux',
  macos: 'macOS',
  windows: 'Windows',
};

/**
 * Formats executor counts into a compact display string.
 *
 * @param available - Number of available executors
 * @param total - Total number of executors
 * @returns Formatted string (e.g. "3/4 executors")
 */
export const formatExecutorCount = (available: number, total: number): string => {
  if (total === 0) return 'No executors';
  const label = total === 1 ? 'executor' : 'executors';
  return `${available}/${total} ${label}`;
};

/**
 * Returns a Tailwind color class for an OS badge based on availability.
 *
 * @param available - Number of available executors for this OS
 * @param total - Total number of executors for this OS
 * @returns Tailwind color class string
 */
export const getOsBadgeColor = (available: number, total: number): string => {
  if (total === 0) return 'text-gray-500';
  if (available === total) return 'text-cyan-400';
  if (available > 0) return 'text-yellow-400';
  return 'text-red-400';
};

/**
 * Determines the overall availability status of the executor fleet.
 *
 * @param available - Number of available executors
 * @param total - Total number of executors
 * @returns AvailabilityStatus enum value
 */
export const getAvailabilityStatus = (available: number, total: number): AvailabilityStatus => {
  if (total === 0) return 'empty';
  if (available === total) return 'all_available';
  if (available > 0) return 'partial';
  return 'none_available';
};

/**
 * Returns a human-readable display label for an OS key.
 *
 * @param os - OS key (e.g. "linux", "macos", "windows")
 * @returns Display label (e.g. "Linux", "macOS", "Windows")
 */
export const getOsLabel = (os: string): string => {
  return OS_LABELS[os] ?? os.charAt(0).toUpperCase() + os.slice(1);
};

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the ExecutorSummary component.
 *
 * Encapsulates all display logic for the executor summary badge in the navbar:
 * count formatting, per-OS badge data, and availability status determination.
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class ExecutorSummaryVM {
  private data: ExecutorSummaryResponse | null;

  /**
   * Creates a new ExecutorSummaryVM.
   *
   * @param data - Executor summary data from the API, or null for loading/error states
   */
  constructor(data: ExecutorSummaryResponse | null = null) {
    this.data = data;
  }

  /**
   * Updates the VM with new data.
   *
   * @param data - New executor summary data
   */
  update(data: ExecutorSummaryResponse | null): void {
    this.data = data;
  }

  /** Whether data has been loaded. */
  get hasData(): boolean {
    return this.data !== null;
  }

  /** Total number of registered executors. */
  get total(): number {
    return this.data?.total ?? 0;
  }

  /** Number of available executors. */
  get available(): number {
    return this.data?.available ?? 0;
  }

  /** Formatted count string for the navbar badge (e.g. "3/4 executors"). */
  get countText(): string {
    return formatExecutorCount(this.available, this.total);
  }

  /** Overall availability status of the fleet. */
  get availabilityStatus(): AvailabilityStatus {
    return getAvailabilityStatus(this.available, this.total);
  }

  /** Whether the fleet is empty (no executors registered). */
  get isEmpty(): boolean {
    return this.availabilityStatus === 'empty';
  }

  /** Whether all executors are available. */
  get isAllAvailable(): boolean {
    return this.availabilityStatus === 'all_available';
  }

  /** Whether no executors are available. */
  get isNoneAvailable(): boolean {
    return this.availabilityStatus === 'none_available';
  }

  /** Tailwind color class for the overall status indicator. */
  get statusColor(): string {
    switch (this.availabilityStatus) {
      case 'all_available':
        return 'text-cyan-400';
      case 'partial':
        return 'text-yellow-400';
      case 'none_available':
        return 'text-red-400';
      case 'empty':
        return 'text-gray-500';
    }
  }

  /** Per-OS badge data array, sorted by OS name. */
  get osBadges(): OsBadgeData[] {
    if (!this.data) return [];
    return Object.entries(this.data.byOs)
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([os, counts]: [string, OsExecutorCount]) => ({
        os,
        label: getOsLabel(os),
        total: counts.total,
        available: counts.available,
        countText: `${counts.available}/${counts.total}`,
        color: getOsBadgeColor(counts.available, counts.total),
      }));
  }
}

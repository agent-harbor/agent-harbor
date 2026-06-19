/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared utilities for provider usage-limit adapters.
 */

import { ChatError } from './errors.js';
import type { UsageModelBreakdown, UsageRecord } from './types.js';

export type UsageDriftSurface = 'dom' | 'api';

export interface UsageWindowInput {
  provider: string;
  messagesUsed: number;
  messagesLimit: number | null;
  windowSeconds: number;
  windowResetAt?: string | null;
  modelBreakdown?: UsageModelBreakdown[];
  tier?: string;
  metadata?: Record<string, unknown>;
}

export function usageDrift(
  provider: string,
  surface: UsageDriftSurface,
  message: string,
  details?: Record<string, unknown>,
): ChatError {
  return ChatError.usageDomDrift(provider, message, { surface, ...details });
}

export function buildUsageRecord(input: UsageWindowInput): UsageRecord {
  assertFiniteNonNegative(input.provider, 'messages_used', input.messagesUsed);
  assertFinitePositive(input.provider, 'window_seconds', input.windowSeconds);
  if (input.messagesLimit !== null) {
    assertFiniteNonNegative(input.provider, 'messages_limit', input.messagesLimit);
  }

  return {
    messages_used: Math.trunc(input.messagesUsed),
    messages_limit: input.messagesLimit === null ? null : Math.trunc(input.messagesLimit),
    window_seconds: Math.trunc(input.windowSeconds),
    window_reset_at: normalizeIsoTimestamp(input.windowResetAt),
    model_breakdown: input.modelBreakdown ?? [],
    provider: input.provider,
    tier: input.tier,
    observed_at: new Date().toISOString(),
    metadata: input.metadata,
  };
}

export function parseNumber(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value)) {
    return value;
  }
  if (typeof value !== 'string') {
    return null;
  }
  const compact = value.replace(/,/g, '').trim();
  const match = /-?\d+(?:\.\d+)?/.exec(compact);
  if (!match) {
    return null;
  }
  const parsed = Number(match[0]);
  return Number.isFinite(parsed) ? parsed : null;
}

export function parseUsagePair(text: string): { used: number; limit: number } | null {
  const match = /(\d[\d,]*)\s*(?:of|\/)\s*(\d[\d,]*)/i.exec(text);
  if (!match) {
    return null;
  }
  const used = parseNumber(match[1]);
  const limit = parseNumber(match[2]);
  if (used === null || limit === null) {
    return null;
  }
  return { used, limit };
}

export function parseWindowSeconds(text: string): number | null {
  const normalized = text.toLowerCase();
  const explicit = /(\d+(?:\.\d+)?)\s*(second|minute|hour|day|week)s?/.exec(normalized);
  if (explicit) {
    const amount = Number(explicit[1]);
    const unit = explicit[2];
    const multiplier =
      unit === 'second'
        ? 1
        : unit === 'minute'
          ? 60
          : unit === 'hour'
            ? 60 * 60
            : unit === 'day'
              ? 24 * 60 * 60
              : 7 * 24 * 60 * 60;
    return Math.trunc(amount * multiplier);
  }
  if (normalized.includes('weekly')) {
    return 7 * 24 * 60 * 60;
  }
  if (normalized.includes('daily')) {
    return 24 * 60 * 60;
  }
  return null;
}

export function normalizeIsoTimestamp(value: unknown): string | null {
  if (typeof value !== 'string' || value.trim() === '') {
    return null;
  }
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

export function readPath(root: unknown, path: string[]): unknown {
  let current = root;
  for (const segment of path) {
    if (!isRecord(current)) {
      return undefined;
    }
    current = current[segment];
  }
  return current;
}

export function findFirstNumber(root: unknown, paths: string[][]): number | null {
  for (const path of paths) {
    const value = parseNumber(readPath(root, path));
    if (value !== null) {
      return value;
    }
  }
  return null;
}

export function findFirstString(root: unknown, paths: string[][]): string | null {
  for (const path of paths) {
    const value = readPath(root, path);
    if (typeof value === 'string' && value.trim() !== '') {
      return value;
    }
  }
  return null;
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function assertFiniteNonNegative(provider: string, field: string, value: number): void {
  if (!Number.isFinite(value) || value < 0) {
    throw usageDrift(provider, 'api', `invalid ${field} in usage record`, { field, value });
  }
}

function assertFinitePositive(provider: string, field: string, value: number): void {
  if (!Number.isFinite(value) || value <= 0) {
    throw usageDrift(provider, 'api', `invalid ${field} in usage record`, { field, value });
  }
}

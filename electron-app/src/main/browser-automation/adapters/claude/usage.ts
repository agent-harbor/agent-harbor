/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Claude usage-limit collector.
 *
 * Claude documents the authenticated Settings > Usage page as the place where
 * paid users can view five-hour session and weekly progress bars:
 * https://support.anthropic.com/en/articles/9797557-usage-limit-best-practices
 */

import type { Frame } from 'playwright';
import type { UsageModelBreakdown, UsageRecord } from '../types.js';
import {
  buildUsageRecord,
  parseNumber,
  parseUsagePair,
  parseWindowSeconds,
  usageDrift,
} from '../usage.js';
import { claudeAuthSelectors } from './selectors.js';

interface ClaudeUsageMeter {
  model: string;
  used: number | null;
  limit: number | null;
  windowSeconds: number | null;
  resetAt: string | null;
  tier: string | null;
  text: string;
}

export async function getClaudeUsageInfo(frame: Frame): Promise<UsageRecord> {
  const page = frame.page();
  if (!page) {
    throw usageDrift('claude', 'dom', 'Claude usage collection requires a page-backed frame');
  }

  await page.goto(resolveClaudeUsageUrl(frame.url()), {
    waitUntil: 'domcontentloaded',
    timeout: 30000,
  });

  const meters = await frame.evaluate(() => {
    const normalizedText = (element: Element): string =>
      (element.textContent ?? '').replace(/\s+/g, ' ').trim();
    const attr = (element: Element, name: string): string | null => element.getAttribute(name);
    const usageRoot =
      document.querySelector('[data-testid="usage-page"], [data-testid="usage-settings"]') ??
      document.querySelector('main') ??
      document.body;
    if (!usageRoot) {
      return [];
    }

    const candidates = Array.from(
      usageRoot.querySelectorAll(
        [
          '[data-testid="usage-meter"]',
          '[data-usage-window]',
          '[data-messages-used]',
          '[role="progressbar"]',
          'progress',
        ].join(', '),
      ),
    );

    return candidates.map(element => ({
      model: attr(element, 'data-model') ?? attr(element, 'aria-label') ?? 'default',
      used:
        attr(element, 'data-messages-used') ??
        attr(element, 'aria-valuenow') ??
        (element instanceof HTMLProgressElement ? String(element.value) : null),
      limit:
        attr(element, 'data-messages-limit') ??
        attr(element, 'aria-valuemax') ??
        (element instanceof HTMLProgressElement ? String(element.max) : null),
      windowSeconds: attr(element, 'data-window-seconds') ?? attr(element, 'data-usage-window'),
      resetAt:
        attr(element, 'data-window-reset-at') ??
        element.querySelector('time[datetime]')?.getAttribute('datetime') ??
        null,
      tier: attr(element, 'data-tier') ?? usageRoot.getAttribute('data-tier'),
      text: normalizedText(element),
    }));
  });

  return parseClaudeUsageMeters(meters);
}

export function parseClaudeUsageMeters(rawMeters: unknown[]): UsageRecord {
  const meters = rawMeters.map(toClaudeUsageMeter).filter((meter): meter is ClaudeUsageMeter => {
    return meter !== null;
  });

  if (meters.length === 0) {
    throw usageDrift('claude', 'dom', 'Claude usage page did not expose usage meters');
  }

  const breakdown: UsageModelBreakdown[] = [];
  let totalUsed = 0;
  let totalLimit = 0;
  let allLimitsKnown = true;
  let windowSeconds: number | null = null;
  let resetAt: string | null = null;
  let tier: string | undefined;

  for (const meter of meters) {
    const pair = parseUsagePair(meter.text);
    const used = meter.used ?? pair?.used ?? null;
    const limit = meter.limit ?? pair?.limit ?? null;
    const seconds = meter.windowSeconds ?? parseWindowSeconds(meter.text);

    if (used === null || seconds === null) {
      throw usageDrift('claude', 'dom', 'Claude usage meter is missing used/window data', {
        meter: meter.text,
      });
    }

    totalUsed += used;
    if (limit === null) {
      allLimitsKnown = false;
    } else {
      totalLimit += limit;
    }
    windowSeconds = windowSeconds === null ? seconds : Math.max(windowSeconds, seconds);
    resetAt = resetAt ?? meter.resetAt;
    tier = tier ?? meter.tier ?? undefined;
    breakdown.push({
      model: meter.model,
      messages_used: used,
      messages_limit: limit,
      window_seconds: seconds,
      window_reset_at: meter.resetAt,
    });
  }

  return buildUsageRecord({
    provider: 'claude',
    messagesUsed: totalUsed,
    messagesLimit: allLimitsKnown ? totalLimit : null,
    windowSeconds: windowSeconds ?? 0,
    windowResetAt: resetAt,
    modelBreakdown: breakdown,
    tier,
    metadata: {
      source_url: claudeAuthSelectors.usageUrl,
      source_kind: 'settings_usage_dom',
    },
  });
}

function resolveClaudeUsageUrl(currentUrl: string): string {
  const current = currentUrl === 'about:blank' ? claudeAuthSelectors.usageUrl : currentUrl;
  const url = new URL(current);
  if (url.hostname === 'claude.ai' || url.hostname.endsWith('.claude.ai')) {
    return claudeAuthSelectors.usageUrl;
  }
  const prefix = url.pathname.startsWith('/claude') ? '/claude' : '';
  return new URL(`${prefix}/settings/usage`, url.origin).toString();
}

function toClaudeUsageMeter(value: unknown): ClaudeUsageMeter | null {
  if (typeof value !== 'object' || value === null) {
    return null;
  }
  const record = value as Record<string, unknown>;
  const text = typeof record.text === 'string' ? record.text : '';
  return {
    model:
      typeof record.model === 'string' && record.model.trim() !== '' ? record.model : 'default',
    used: parseNumber(record.used),
    limit: parseNumber(record.limit),
    windowSeconds: parseNumber(record.windowSeconds),
    resetAt: typeof record.resetAt === 'string' ? record.resetAt : null,
    tier: typeof record.tier === 'string' ? record.tier : null,
    text,
  };
}

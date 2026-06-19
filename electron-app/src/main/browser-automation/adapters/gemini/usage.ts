/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Gemini usage-limit collector.
 *
 * Google documents that Gemini usage windows and limits vary by plan/product
 * and can refresh on different schedules, so the collector only trusts fields
 * exposed by the authenticated quota response:
 * https://support.google.com/gemini/answer/16275805
 */

import type { Frame } from 'playwright';
import type { UsageModelBreakdown, UsageRecord } from '../types.js';
import {
  buildUsageRecord,
  findFirstNumber,
  findFirstString,
  isRecord,
  parseNumber,
  usageDrift,
} from '../usage.js';

const GEMINI_QUOTA_PATH = '/v1internal:retrieveUserQuota';

interface GeminiQuotaPayload {
  body: string;
  status: number;
}

export async function getGeminiUsageInfo(frame: Frame): Promise<UsageRecord> {
  const payload = await frame.evaluate(async quotaPath => {
    const response = await fetch(new URL(quotaPath, window.location.origin).toString(), {
      credentials: 'include',
      headers: { accept: 'application/json,text/plain,*/*' },
    });
    return {
      status: response.status,
      body: await response.text(),
    };
  }, GEMINI_QUOTA_PATH);

  return parseGeminiQuotaPayload(payload);
}

export function parseGeminiQuotaPayload(payload: GeminiQuotaPayload): UsageRecord {
  if (payload.status < 200 || payload.status >= 300) {
    throw usageDrift('gemini', 'api', 'Gemini quota API returned a non-success status', {
      status: payload.status,
    });
  }

  const parsed = parseJsonBody(payload.body);
  const root = isRecord(parsed) && isRecord(parsed.quota) ? parsed.quota : parsed;
  if (!isRecord(root)) {
    throw usageDrift('gemini', 'api', 'Gemini quota API body is not an object');
  }

  const messagesUsed = findFirstNumber(root, [
    ['messages_used'],
    ['messagesUsed'],
    ['usage', 'messages_used'],
    ['usage', 'messagesUsed'],
    ['usage', 'used'],
    ['current'],
    ['used'],
  ]);
  const messagesLimit = findFirstNumber(root, [
    ['messages_limit'],
    ['messagesLimit'],
    ['usage', 'messages_limit'],
    ['usage', 'messagesLimit'],
    ['usage', 'limit'],
    ['limit'],
  ]);
  const windowSeconds = findFirstNumber(root, [
    ['window_seconds'],
    ['windowSeconds'],
    ['usage', 'window_seconds'],
    ['usage', 'windowSeconds'],
    ['resetWindowSeconds'],
  ]);

  if (messagesUsed === null || windowSeconds === null) {
    throw usageDrift('gemini', 'api', 'Gemini quota API is missing usage/window fields', {
      keys: Object.keys(root),
    });
  }

  const windowResetAt = findFirstString(root, [
    ['window_reset_at'],
    ['windowResetAt'],
    ['resetAt'],
    ['usage', 'window_reset_at'],
    ['usage', 'windowResetAt'],
  ]);
  const tier = findFirstString(root, [['tier'], ['plan'], ['subscription', 'tier']]) ?? undefined;
  const modelBreakdown = parseGeminiModelBreakdown(root);

  return buildUsageRecord({
    provider: 'gemini',
    messagesUsed,
    messagesLimit,
    windowSeconds,
    windowResetAt,
    modelBreakdown,
    tier,
    metadata: {
      source_path: GEMINI_QUOTA_PATH,
      source_kind: 'authenticated_fetch',
    },
  });
}

function parseJsonBody(body: string): unknown {
  const trimmed = body.trim().replace(/^\)\]\}'\s*/, '');
  try {
    return JSON.parse(trimmed);
  } catch (error) {
    throw usageDrift('gemini', 'api', 'Gemini quota API returned invalid JSON', {
      error: error instanceof Error ? error.message : String(error),
    });
  }
}

function parseGeminiModelBreakdown(root: Record<string, unknown>): UsageModelBreakdown[] {
  const raw =
    root.model_breakdown ??
    root.modelBreakdown ??
    (isRecord(root.usage) ? (root.usage.model_breakdown ?? root.usage.modelBreakdown) : undefined);
  if (!Array.isArray(raw)) {
    return [];
  }

  return raw.map((entry, index) => {
    if (!isRecord(entry)) {
      throw usageDrift('gemini', 'api', 'Gemini quota model_breakdown entry is not an object', {
        index,
      });
    }
    const model =
      typeof entry.model === 'string'
        ? entry.model
        : typeof entry.name === 'string'
          ? entry.name
          : null;
    if (!model) {
      throw usageDrift('gemini', 'api', 'Gemini quota model_breakdown entry is missing model', {
        index,
        keys: Object.keys(entry),
      });
    }
    const messagesUsed = parseNumber(entry.messages_used ?? entry.messagesUsed ?? entry.used);
    if (messagesUsed === null) {
      throw usageDrift('gemini', 'api', 'Gemini quota model_breakdown entry is missing usage', {
        index,
        model,
      });
    }
    return {
      model,
      messages_used: messagesUsed,
      messages_limit: parseNumber(entry.messages_limit ?? entry.messagesLimit ?? entry.limit),
      window_seconds: parseNumber(entry.window_seconds ?? entry.windowSeconds) ?? undefined,
      window_reset_at:
        typeof entry.window_reset_at === 'string'
          ? entry.window_reset_at
          : typeof entry.windowResetAt === 'string'
            ? entry.windowResetAt
            : null,
    };
  });
}

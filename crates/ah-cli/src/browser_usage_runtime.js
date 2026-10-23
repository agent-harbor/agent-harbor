// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/* global __AH_BROWSER_USAGE_SERVICE__, __AH_BROWSER_USAGE_BASE_URL__, browser */

const ahBrowserUsage = (() => {
  const service = __AH_BROWSER_USAGE_SERVICE__;
  const baseUrl = __AH_BROWSER_USAGE_BASE_URL__;

  function usageError(provider, surface, message, details) {
    const error = new Error(message);
    error.code = 'USAGE_DOM_DRIFT';
    error.details = { provider, surface, ...(details || {}) };
    return error;
  }

  function parseNumber(value) {
    if (typeof value === 'number' && Number.isFinite(value)) return value;
    if (typeof value !== 'string') return null;
    const match = /-?\d+(?:\.\d+)?/.exec(value.replace(/,/g, '').trim());
    if (!match) return null;
    const parsed = Number(match[0]);
    return Number.isFinite(parsed) ? parsed : null;
  }

  function parseUsagePair(text) {
    const match = /(\d[\d,]*)\s*(?:of|\/)\s*(\d[\d,]*)/i.exec(text);
    if (!match) return null;
    const used = parseNumber(match[1]);
    const limit = parseNumber(match[2]);
    return used === null || limit === null ? null : { used, limit };
  }

  function parseWindowSeconds(text) {
    const normalized = String(text || '').toLowerCase();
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
              ? 3600
              : unit === 'day'
                ? 86400
                : 604800;
      return Math.trunc(amount * multiplier);
    }
    if (normalized.includes('weekly')) return 604800;
    if (normalized.includes('daily')) return 86400;
    return null;
  }

  function normalizeIso(value) {
    if (typeof value !== 'string' || value.trim() === '') return null;
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? null : date.toISOString();
  }

  function buildRecord(provider, used, limit, seconds, resetAt, breakdown, tier, metadata) {
    if (!Number.isFinite(used) || used < 0) {
      throw usageError(provider, 'api', 'invalid messages_used in usage record', { used });
    }
    if (!Number.isFinite(seconds) || seconds <= 0) {
      throw usageError(provider, 'api', 'invalid window_seconds in usage record', { seconds });
    }
    if (limit !== null && (!Number.isFinite(limit) || limit < 0)) {
      throw usageError(provider, 'api', 'invalid messages_limit in usage record', { limit });
    }
    return {
      messages_used: Math.trunc(used),
      messages_limit: limit === null ? null : Math.trunc(limit),
      window_seconds: Math.trunc(seconds),
      window_reset_at: normalizeIso(resetAt),
      model_breakdown: breakdown || [],
      provider,
      tier,
      observed_at: new Date().toISOString(),
      metadata,
    };
  }

  function stripTags(html) {
    return String(html || '')
      .replace(/<script[\s\S]*?<\/script>/gi, '')
      .replace(/<style[\s\S]*?<\/style>/gi, '')
      .replace(/<[^>]+>/g, ' ')
      .replace(/\s+/g, ' ')
      .trim();
  }

  function attr(tag, name) {
    const re = new RegExp(`${name}\\s*=\\s*["']([^"']*)["']`, 'i');
    return re.exec(tag)?.[1] || null;
  }

  function tagInnerHtml(html, tagName, startIndex) {
    const close = new RegExp(`</${tagName}>`, 'i');
    const rest = html.slice(startIndex);
    const closeMatch = close.exec(rest);
    if (!closeMatch) return '';
    const openEnd = rest.indexOf('>');
    return openEnd < 0 ? '' : rest.slice(openEnd + 1, closeMatch.index);
  }

  function claudeMetersFromHtml(html) {
    const meters = [];
    for (const match of String(html || '').matchAll(/<([A-Za-z][A-Za-z0-9-]*)([^>]*)>/g)) {
      const tagName = match[1];
      const tag = match[0];
      const marker =
        attr(tag, 'data-testid') === 'usage-meter' ||
        attr(tag, 'data-usage-window') !== null ||
        attr(tag, 'data-messages-used') !== null ||
        attr(tag, 'role') === 'progressbar' ||
        tagName.toLowerCase() === 'progress';
      if (!marker) continue;
      const inner =
        tagName.toLowerCase() === 'progress' ? '' : tagInnerHtml(html, tagName, match.index || 0);
      const timeMatch = /<time[^>]+datetime\s*=\s*["']([^"']+)["']/i.exec(inner);
      meters.push({
        model: attr(tag, 'data-model') || attr(tag, 'aria-label') || 'default',
        used: attr(tag, 'data-messages-used') || attr(tag, 'aria-valuenow') || attr(tag, 'value'),
        limit: attr(tag, 'data-messages-limit') || attr(tag, 'aria-valuemax') || attr(tag, 'max'),
        windowSeconds: attr(tag, 'data-window-seconds') || attr(tag, 'data-usage-window'),
        resetAt: attr(tag, 'data-window-reset-at') || timeMatch?.[1] || null,
        tier: attr(tag, 'data-tier'),
        text: stripTags(inner || tag),
      });
    }
    return meters;
  }

  async function claudeUsage() {
    const url = new URL('/settings/usage', baseUrl).toString();
    await browser.goto(url, { waitUntil: 'domcontentloaded', timeout: 30000 });
    const meters = claudeMetersFromHtml(await browser.dom({ html: true }));
    if (!Array.isArray(meters) || meters.length === 0) {
      throw usageError('claude', 'dom', 'Claude usage page did not expose usage meters');
    }

    // Every meter is its own limit window (the 5-hour session, the weekly
    // limit, the per-model weekly limits), with its own counts, length and
    // reset. Each is reported on its own in `windows`; meters are never summed
    // and their windows never merged, so the 5-hour and weekly windows stay
    // apart (specs/Account-Limits-Dashboard.md, "Window kinds and scopes";
    // milestone AL9). The top-level fields repeat the first
    // meter only, for readers of the older single-window shape.
    let tier;
    const windows = meters.map(meter => {
      const pair = parseUsagePair(meter.text || '');
      const used = parseNumber(meter.used) ?? pair?.used ?? null;
      const limit = parseNumber(meter.limit) ?? pair?.limit ?? null;
      const seconds = parseNumber(meter.windowSeconds) ?? parseWindowSeconds(meter.text || '');
      if (used === null || seconds === null) {
        throw usageError('claude', 'dom', 'Claude usage meter is missing used/window data', {
          meter: meter.text,
        });
      }
      if (used < 0 || seconds <= 0 || (limit !== null && limit < 0)) {
        throw usageError('claude', 'dom', 'Claude usage meter has invalid used/limit/window', {
          used,
          limit,
          seconds,
        });
      }
      tier = tier || meter.tier || undefined;
      return {
        model: meter.model || 'default',
        scope: claudeMeterScope(meter.model),
        used,
        limit,
        seconds,
        resetAt: meter.resetAt || null,
      };
    });
    const breakdown = windows.map(window => ({
      model: window.model,
      messages_used: window.used,
      messages_limit: window.limit,
      window_seconds: window.seconds,
      window_reset_at: window.resetAt,
    }));
    const first = windows[0];
    const record = buildRecord(
      'claude',
      first.used,
      first.limit,
      first.seconds,
      first.resetAt,
      breakdown,
      tier,
      {
        source_kind: 'settings_usage_dom',
        source_url: 'https://claude.ai/settings/usage',
      },
    );
    record.windows = windows.map(window => ({
      scope: window.scope,
      label: window.model,
      messages_used: Math.trunc(window.used),
      messages_limit: window.limit === null ? null : Math.trunc(window.limit),
      window_seconds: Math.trunc(window.seconds),
      window_reset_at: normalizeIso(window.resetAt),
    }));
    return record;
  }

  // The scope of a Claude meter: '' for an account-wide window, else the
  // model family a per-model meter is limited to (spec Account-Limits-
  // Dashboard.md, "Window kinds and scopes": `opus`, `sonnet`).
  function claudeMeterScope(model) {
    const name = String(model || '').toLowerCase();
    if (name.includes('opus')) return 'opus';
    if (name.includes('sonnet')) return 'sonnet';
    return '';
  }

  // Gemini has no browser usage source. The page this runtime once fetched
  // (a cookie-authenticated GET of /v1internal:retrieveUserQuota on
  // gemini.google.com) is not an API Google serves: the real RPC is a POST
  // to cloudcode-pa.googleapis.com with the Gemini CLI login's OAuth token
  // (third-party/gemini-cli/packages/core/src/code_assist/server.ts). The
  // daemon's `google_code_assist.retrieve_user_quota` collector makes that
  // call (specs/Account-Limits-Dashboard.md, milestone AL12b), so this
  // runtime refuses the service without a request.
  function geminiUsageUnavailable() {
    const error = new Error(
      'Gemini has no browser usage source; the google-code-assist provider API collector ' +
        'reads its quota (ah credentials status --refresh --provider google-code-assist)',
    );
    error.code = 'USAGE_SOURCE_UNAVAILABLE';
    error.details = { provider: 'gemini', surface: 'api' };
    return error;
  }

  return Object.freeze({
    async getUsageInfo() {
      if (service === 'claude') return claudeUsage();
      if (service === 'gemini') throw geminiUsageUnavailable();
      throw usageError(service || 'unknown', 'api', `unsupported usage service: ${service}`);
    },
  });
})();

globalThis.ahBrowserUsage = ahBrowserUsage;

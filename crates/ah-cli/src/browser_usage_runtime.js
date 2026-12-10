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

  // ---------------------------------------------------------------------
  // capture(): the daemon's browser collector (specs/Account-Limits-
  // Dashboard.md, "Rank 4: browser pages"; milestone AL13).
  //
  // capture() loads the service's usage page in the account's own Agent
  // Harbor profile and answers what it sees, without reading a value: the
  // daemon parses the answer (ah_account_limits::browser_pages, through its
  // declared variants). In order:
  //
  // 1. Never log in. A page that landed on a login route or host, or shows
  //    a login form or the provider's login controls (the selectors of the
  //    Electron adapters' login checks, e.g. adapters/claude/selectors.ts
  //    `loggedOut`), answers `signed_out`. Nothing is typed, clicked or
  //    submitted: this runtime never calls browser.type or browser.click.
  // 2. A navigation answered 429 (the provider's rate-limit page) answers
  //    `throttled`.
  // 3. Data over DOM. The JSON the web app itself loads is fetched from the
  //    page, with the page's own session, as a declared plan of requests (a
  //    session or account lookup, then the usage call). A 401 answers
  //    `signed_out`, a 429 `throttled` with its Retry-After. A route that is
  //    not there (403/404/405/410, or not JSON) falls back to the DOM. A
  //    lookup that answers JSON without the member the plan takes from it
  //    (its anchor; the value is not read) is a JSON variant this runtime
  //    does not know, and answers `unknown_variant`: the DOM fallback is a
  //    variant of its own, never a guess after the JSON route drifted (spec
  //    § Collector health, "Variant recognition"; milestone AL24). Only the
  //    last response's body leaves the page: an access token a lookup
  //    returns stays inside the in-page function.
  // 4. The DOM fallback: the page's usage meters as logical elements, their
  //    anchors' raw values and text. A service without a DOM fallback (Grok)
  //    answers `no_source`.
  //
  // The endpoints are unconfirmed (the spec's provider table marks them U);
  // the live step confirms them.
  // ---------------------------------------------------------------------

  const LOGIN_BUTTON_TEXTS = ['Log in', 'Sign in', 'Sign up', 'Continue with Google'];

  // `page` is the usage page, relative to the base URL. `loginPaths` match
  // the path relative to the base URL's path; `loginHosts` are the
  // provider's sign-in hosts.
  const CAPTURE_SERVICES = Object.freeze({
    claude: {
      page: 'settings/usage',
      loginPaths: ['^login(?:[/?#]|$)'],
      loginHosts: [],
      loginSelectors: [
        '[data-testid="login-with-google"]',
        '[data-testid="email"]',
        '[data-testid="continue"]',
      ],
      // claude.ai's Settings > Usage loads the organization's usage JSON;
      // its `cedar_ember=1` variant (the page's own request) adds the
      // banked resets (specs/Account-Limits-Dashboard.md § Banked resets,
      // Open Question 14, Option B).
      json: [
        { path: 'api/organizations', take: { org: [0, 'uuid'] } },
        { path: 'api/organizations/{org}/usage?cedar_ember=1&skip_spend=1' },
      ],
      dom: true,
    },
    chatgpt: {
      page: 'codex/settings/usage',
      loginPaths: ['^auth/login', '^log-in'],
      loginHosts: ['auth.openai.com', 'auth0.openai.com'],
      loginSelectors: ['[data-testid="login-button"]'],
      // The web session's access token, then the usage endpoint Codex reads.
      json: [
        { path: 'api/auth/session', take: { token: ['accessToken'] }, missing: 'signed_out' },
        { path: 'backend-api/wham/usage', bearer: 'token' },
      ],
      dom: true,
    },
    cursor: {
      page: 'dashboard',
      loginPaths: ['^login', '^sign-in'],
      loginHosts: ['authenticator.cursor.sh'],
      loginSelectors: [],
      json: [
        { path: 'api/auth/me', take: { user: ['sub'] }, missing: 'signed_out' },
        { path: 'api/usage?user={user}' },
      ],
      dom: true,
    },
    grok: {
      page: '',
      loginPaths: ['^sign-in', '^sign-up'],
      loginHosts: ['accounts.x.ai'],
      loginSelectors: [
        'a[href="/sign-in"]',
        'a[href="/sign-up"]',
        '[data-testid="sign-in-button"]',
      ],
      json: [
        {
          path: 'rest/rate-limits',
          method: 'POST',
          body: { requestKind: 'DEFAULT', modelName: 'grok-3' },
        },
      ],
      dom: false,
    },
  });

  // In-page: where the page landed, as far as a login is concerned.
  // Self-contained (serialized into the page).
  function inPageLoginState(base, loginPaths, loginHosts, loginSelectors, buttonTexts) {
    const rendered = el => el.getClientRects().length > 0;
    const baseUrl = new URL(base);
    if (location.host !== baseUrl.host && loginHosts.includes(location.hostname)) {
      return { signedOut: 'login_host' };
    }
    let relative = location.pathname;
    if (relative.startsWith(baseUrl.pathname)) relative = relative.slice(baseUrl.pathname.length);
    relative = relative.replace(/^\/+/, '');
    if (loginPaths.some(pattern => new RegExp(pattern).test(relative))) {
      return { signedOut: 'login_path' };
    }
    for (const selector of loginSelectors) {
      for (const el of Array.from(document.querySelectorAll(selector))) {
        if (rendered(el)) return { signedOut: 'login_control' };
      }
    }
    for (const el of Array.from(document.querySelectorAll('input[type="password"]'))) {
      if (rendered(el)) return { signedOut: 'login_form' };
    }
    for (const el of Array.from(document.querySelectorAll('button, a[role="button"]'))) {
      const text = (el.textContent || '').replace(/\s+/g, ' ').trim();
      if (rendered(el) && buttonTexts.includes(text)) return { signedOut: 'login_control' };
    }
    const navigation = performance.getEntriesByType('navigation')[0];
    return { signedOut: null, status: navigation ? navigation.responseStatus || 0 : 0 };
  }

  // In-page: run the JSON plan with the page's own session. Self-contained.
  async function inPageJson(base, plan) {
    const vars = {};
    const fill = template =>
      template.replace(/\{(\w+)\}/g, (_, name) => encodeURIComponent(vars[name] ?? ''));
    for (let index = 0; index < plan.length; index += 1) {
      const step = plan[index];
      const headers = { Accept: 'application/json' };
      if (step.body) headers['Content-Type'] = 'application/json';
      if (step.bearer) headers.Authorization = `Bearer ${vars[step.bearer]}`;
      let response;
      try {
        response = await fetch(new URL(fill(step.path), base).toString(), {
          method: step.method || 'GET',
          headers,
          body: step.body ? JSON.stringify(step.body) : undefined,
          credentials: 'include',
        });
      } catch {
        return { kind: 'transport', code: 'connect' };
      }
      if (response.status === 429) {
        return { kind: 'throttled', retryAfter: response.headers.get('retry-after') };
      }
      if (response.status === 401) return { kind: 'signed_out', marker: 'json_401' };
      if ([403, 404, 405, 410].includes(response.status)) return { kind: 'unavailable' };
      if (response.status >= 500) return { kind: 'transport', code: 'status_5xx' };
      if (!response.ok) return { kind: 'transport', code: 'status_other' };
      if (!(response.headers.get('content-type') || '').includes('json')) {
        return { kind: 'unavailable' };
      }
      let body;
      try {
        body = await response.json();
      } catch {
        return { kind: 'unavailable' };
      }
      if (index === plan.length - 1) return { kind: 'json', body };
      for (const [name, path] of Object.entries(step.take || {})) {
        let value = body;
        for (const segment of path) value = value == null ? undefined : value[segment];
        if (typeof value !== 'string' || value === '') {
          return step.missing === 'signed_out'
            ? { kind: 'signed_out', marker: `json_no_${name}` }
            : { kind: 'unknown_variant' };
        }
        vars[name] = value;
      }
    }
    return { kind: 'unavailable' };
  }

  // In-page: the usage meters, as logical elements. Self-contained.
  function inPageMeters() {
    const selector = '[data-testid="usage-meter"], [role="progressbar"], progress';
    const all = Array.from(document.querySelectorAll(selector));
    // A meter inside another meter (a progress bar inside its card) is the
    // same window: keep the outer one.
    const outer = all.filter(el => !all.some(other => other !== el && other.contains(el)));
    const attr = (el, name) => el.getAttribute(name);
    const inner = (el, query) => el.querySelector(query);
    return outer.map(el => {
      const bar = inner(el, '[role="progressbar"], progress') || el;
      const labelledBy = attr(el, 'aria-labelledby');
      const labelEl = labelledBy ? document.getElementById(labelledBy) : null;
      const time = inner(el, 'time[datetime]');
      const text = (el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 200);
      return {
        label:
          attr(el, 'data-model') ||
          attr(el, 'aria-label') ||
          (labelEl ? (labelEl.textContent || '').trim() : null) ||
          attr(bar, 'aria-label'),
        used:
          attr(el, 'data-messages-used') ||
          attr(bar, 'aria-valuenow') ||
          (bar.tagName === 'PROGRESS' ? String(bar.value) : null),
        limit:
          attr(el, 'data-messages-limit') ||
          attr(bar, 'aria-valuemax') ||
          (bar.tagName === 'PROGRESS' ? String(bar.max) : null),
        window_seconds: attr(el, 'data-window-seconds') || attr(el, 'data-usage-window'),
        reset_at: attr(el, 'data-window-reset-at') || (time ? attr(time, 'datetime') : null),
        text: text || null,
      };
    });
  }

  async function capture() {
    const config = CAPTURE_SERVICES[service];
    if (!config) {
      if (service === 'gemini') throw geminiUsageUnavailable();
      throw usageError(service || 'unknown', 'api', `unsupported usage service: ${service}`);
    }
    const base = baseUrl.endsWith('/') ? baseUrl : `${baseUrl}/`;
    await browser.goto(new URL(config.page, base).toString(), {
      waitUntil: 'domcontentloaded',
      timeout: 30000,
    });
    const loginState = () =>
      browser.evaluate(
        inPageLoginState,
        base,
        config.loginPaths,
        config.loginHosts,
        config.loginSelectors,
        LOGIN_BUTTON_TEXTS,
      );
    const landed = await loginState();
    if (landed.signedOut) return { outcome: 'signed_out', marker: landed.signedOut };
    if (landed.status === 429) return { outcome: 'throttled', retry_after: null };
    if (landed.status >= 500) return { outcome: 'transport', code: 'status_5xx' };

    const json = await browser.evaluate(inPageJson, base, config.json);
    switch (json.kind) {
      case 'json':
        return { outcome: 'json', body: json.body };
      case 'throttled':
        return { outcome: 'throttled', retry_after: json.retryAfter || null };
      case 'signed_out':
        return { outcome: 'signed_out', marker: json.marker };
      case 'transport':
        return { outcome: 'transport', code: json.code };
      case 'unknown_variant':
        return { outcome: 'unknown_variant' };
      default:
        break;
    }
    if (!config.dom) return { outcome: 'no_source' };
    // The page renders its meters after it loads; give it a few seconds.
    try {
      await browser.waitFor('[data-testid="usage-meter"], [role="progressbar"], progress', {
        timeout: 5000,
      });
    } catch {
      // No meter: the daemon's variants decide (an unknown page is drift).
    }
    // A login form the page rendered late is still a login form.
    const settled = await loginState();
    if (settled.signedOut) return { outcome: 'signed_out', marker: settled.signedOut };
    return { outcome: 'dom', meters: await browser.evaluate(inPageMeters) };
  }

  // ---------------------------------------------------------------------
  // Claude's banked resets through the account's web session
  // (specs/3rd-Party-Agents/Claude-Code-Web.md § Design: banked resets,
  // CLD-AREQ12, CLD-AREQ17). `ah cloud resets` runs these in the account's
  // Agent Harbor profile: the requests are claude.ai's own (the usage page's
  // read, its "Reset for free" button's claim), made from inside the page
  // with the page's session, so no cookie or token leaves the browser.
  // Never logs in, never clicks.
  // ---------------------------------------------------------------------

  const RESET_READS = Object.freeze({
    plain: 'usage',
    cedar_ember: 'usage?cedar_ember=1&skip_spend=1',
    at_wall: 'usage?at_wall=1&skip_spend=1',
  });

  // In-page: the organization, then its usage body. Self-contained.
  async function inPageResetsRead(base, usagePath) {
    const get = async path => {
      try {
        return await fetch(new URL(path, base).toString(), {
          headers: { Accept: 'application/json' },
          credentials: 'include',
        });
      } catch {
        return null;
      }
    };
    const orgs = await get('api/organizations');
    if (!orgs) return { outcome: 'transport', code: 'connect' };
    if (orgs.status === 401 || orgs.status === 403) return { outcome: 'signed_out' };
    if (orgs.status === 429) return { outcome: 'throttled' };
    if (!orgs.ok) return { outcome: 'unavailable' };
    let org;
    try {
      org = (await orgs.json())?.[0]?.uuid;
    } catch {
      return { outcome: 'unavailable' };
    }
    if (typeof org !== 'string' || org === '') return { outcome: 'unknown_variant' };
    const usage = await get(`api/organizations/${encodeURIComponent(org)}/${usagePath}`);
    if (!usage) return { outcome: 'transport', code: 'connect' };
    if (usage.status === 401) return { outcome: 'signed_out' };
    if (usage.status === 429) return { outcome: 'throttled' };
    if (!usage.ok) return { outcome: 'unavailable' };
    try {
      return { outcome: 'json', org, body: await usage.json() };
    } catch {
      return { outcome: 'unavailable' };
    }
  }

  // In-page: one claim. The organization is looked up first; a failure
  // before the POST answers `not_sent`. The POST's answer, whatever its
  // status, is `answered`; a POST that threw is `unknown` (it may have
  // reached claude.ai). Self-contained.
  async function inPageResetsClaim(base, grantId, requestId) {
    let orgs;
    try {
      orgs = await fetch(new URL('api/organizations', base).toString(), {
        headers: { Accept: 'application/json' },
        credentials: 'include',
      });
    } catch {
      return { outcome: 'not_sent', reason: 'org_lookup_failed' };
    }
    if (orgs.status === 401 || orgs.status === 403) {
      return { outcome: 'not_sent', reason: 'signed_out' };
    }
    if (!orgs.ok) return { outcome: 'not_sent', reason: 'org_lookup_failed' };
    let org;
    try {
      org = (await orgs.json())?.[0]?.uuid;
    } catch {
      return { outcome: 'not_sent', reason: 'org_lookup_failed' };
    }
    if (typeof org !== 'string' || org === '') {
      return { outcome: 'not_sent', reason: 'no_organization' };
    }
    let response;
    try {
      response = await fetch(
        new URL(`api/organizations/${encodeURIComponent(org)}/reset_rate_limits`, base).toString(),
        {
          method: 'POST',
          headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
          body: JSON.stringify({
            program: 'cedar_ember',
            grant_id: grantId,
            request_id: requestId,
          }),
          credentials: 'include',
        },
      );
    } catch {
      return { outcome: 'unknown', code: 'connect' };
    }
    let body = '';
    try {
      body = (await response.text()).slice(0, 65536);
    } catch {
      return { outcome: 'unknown', code: 'body_lost' };
    }
    return { outcome: 'answered', status: response.status, body };
  }

  // Load the usage page and refuse a signed-out one before any request.
  async function claudeResetsPage() {
    const config = CAPTURE_SERVICES.claude;
    const base = baseUrl.endsWith('/') ? baseUrl : `${baseUrl}/`;
    await browser.goto(new URL(config.page, base).toString(), {
      waitUntil: 'domcontentloaded',
      timeout: 30000,
    });
    const landed = await browser.evaluate(
      inPageLoginState,
      base,
      config.loginPaths,
      config.loginHosts,
      config.loginSelectors,
      LOGIN_BUTTON_TEXTS,
    );
    return { base, signedOut: Boolean(landed.signedOut), status: landed.status };
  }

  async function resetsRead(read) {
    if (service !== 'claude') return { outcome: 'unavailable' };
    const usagePath = RESET_READS[read] || RESET_READS.cedar_ember;
    const page = await claudeResetsPage();
    if (page.signedOut) return { outcome: 'signed_out' };
    if (page.status === 429) return { outcome: 'throttled' };
    return browser.evaluate(inPageResetsRead, page.base, usagePath);
  }

  async function resetsClaim(grantId, requestId) {
    if (service !== 'claude') return { outcome: 'not_sent', reason: 'not_claude' };
    // The ids are checked by `ah` before the script is written; checked
    // again here so that this function never sends another shape.
    if (!/^[a-z0-9_-]{1,40}$/.test(grantId) || !/^[A-Za-z0-9_-]{1,64}$/.test(requestId)) {
      return { outcome: 'not_sent', reason: 'malformed_id' };
    }
    const page = await claudeResetsPage();
    if (page.signedOut) return { outcome: 'not_sent', reason: 'signed_out' };
    return browser.evaluate(inPageResetsClaim, page.base, grantId, requestId);
  }

  return Object.freeze({
    async getUsageInfo() {
      if (service === 'claude') return claudeUsage();
      if (service === 'gemini') throw geminiUsageUnavailable();
      throw usageError(service || 'unknown', 'api', `unsupported usage service: ${service}`);
    },
    capture,
    resetsRead,
    resetsClaim,
  });
})();

globalThis.ahBrowserUsage = ahBrowserUsage;

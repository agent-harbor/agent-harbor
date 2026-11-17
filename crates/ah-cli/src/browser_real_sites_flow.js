// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The read-only flow of one site of `ah browser real-sites`
// (`crate::browser_real_sites`; specs/Browser-Automation/Browser-Command.md
// § The real-site suite). It runs as an `ah browser run-script` script, in
// the script sandbox, as `realSiteFlow(CFG)` called by the Rust side:
//
//   navigate to the start page -> search (a GET) -> open N result links,
//   reading only each page's HTTP status and whether it is a challenge or a
//   block page.
//
// What this script never does, by construction: click, type, submit a form,
// sign in, accept a banner, or send anything but a GET navigation. Every
// navigation is `browser.goto` (a GET); the search is a URL built from the
// operator's template or from a GET form's own fields, then loaded with
// `goto`. The profile's site modes (read-only around the site) refuse any
// unsafe request the pages themselves would send.
//
// What it returns holds no page content: HTTP statuses, timings, fixed
// reason tokens, Chromium `ERR_*` error names and counts. No URL beyond the
// start page, no title, no text: listing titles, prices and sellers must not
// reach the report.

/* global browser */

// The Rust side appends `return await ahRealSiteFlow(<config>);`.

async function realSiteFlow(CFG) {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

  /** A person-like pause: uniform in [min_delay_ms, max_delay_ms]. */
  async function pace() {
    const span = Math.max(0, CFG.max_delay_ms - CFG.min_delay_ms);
    await sleep(CFG.min_delay_ms + Math.floor(Math.random() * (span + 1)));
  }

  /** Network errors that mean the site refused the connection: a block. */
  const NET_BLOCK =
    /^ERR_(CONNECTION_REFUSED|CONNECTION_RESET|CONNECTION_CLOSED|EMPTY_RESPONSE|BLOCKED_BY_RESPONSE)$/;

  function netErrorName(error) {
    const match = /ERR_[A-Z_]+/.exec(String((error && error.message) || ''));
    return match ? match[0] : null;
  }

  // Read in the page; returns only booleans, numbers and fixed tokens (and
  // `href`, which this script uses to find the status and never returns).
  const INSPECT = `(() => {
    const text = (s) => String(s || '').toLowerCase();
    const title = text(document.title);
    const heading = text(document.querySelector('h1') && document.querySelector('h1').textContent);
    const body = document.body ? text(document.body.innerText).slice(0, 4000) : '';
    const nav = performance.getEntriesByType('navigation')[0];
    const status = nav && typeof nav.responseStatus === 'number' ? nav.responseStatus : 0;

    // A challenge: a captcha widget, or a bot-check interstitial.
    // Only a widget a person would have to solve counts: shown, of a size to
    // click, and not an invisible (score-only) captcha or its corner badge,
    // which many ordinary pages carry.
    let challenge = null;
    const shown = (el) => {
      const style = getComputedStyle(el);
      if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) return false;
      const r = el.getBoundingClientRect();
      return r.width >= 100 && r.height >= 50;
    };
    const captchaFrame = Array.from(document.querySelectorAll('iframe[src]')).some(f => {
      const src = f.getAttribute('src');
      return /recaptcha|hcaptcha|turnstile|challenges\\.cloudflare\\.com|captcha/i.test(src)
        && !/size=invisible/i.test(src) && !f.closest('.grecaptcha-badge') && shown(f);
    });
    const captchaWidget = Array.from(document.querySelectorAll(
      '.g-recaptcha, .h-captcha, .cf-turnstile, [data-sitekey], #px-captcha'))
      .some(el => el.getAttribute('data-size') !== 'invisible' && shown(el));
    if (captchaFrame || captchaWidget) challenge = 'captcha';
    else if (document.querySelector('#challenge-form, #challenge-running, #cf-challenge-running, #challenge-stage')
      || /just a moment|attention required|are you a robot|verify you are (a )?human|security check|bot check|checking your browser/.test(title + ' ' + heading)
      || /verify you are (a )?human|checking (if the site connection is secure|your browser)|press (&|and) hold|enable javascript and cookies to continue/.test(body)) {
      challenge = 'interstitial';
    }

    // A block page: the site says no, whatever the status says.
    const denied = /access denied|forbidden|request blocked|you have been blocked|too many requests|rate limited/.test(title + ' ' + heading);

    // A consent overlay: a modal or fixed layer over most of the viewport that
    // talks about cookies or consent. It is never clicked.
    const vw = window.innerWidth || 1, vh = window.innerHeight || 1;
    const consent = Array.from(document.querySelectorAll('[role=dialog], [aria-modal=true], div, section, aside'))
      .slice(0, 3000)
      .some(el => {
        const style = getComputedStyle(el);
        if (!(style.position === 'fixed' || el.getAttribute('aria-modal') === 'true' || el.getAttribute('role') === 'dialog')) return false;
        if (style.display === 'none' || style.visibility === 'hidden') return false;
        const r = el.getBoundingClientRect();
        if (r.width * r.height < 0.3 * vw * vh) return false;
        return /cookie|consent|gdpr|privacy/.test(text(el.innerText).slice(0, 2000));
      });

    // A load that got no response (refused, reset, unreachable) lands on
    // Chromium's error page; the automation host's is blank, so the error's
    // name is not on it (null when it is not).
    const errorPage = location.protocol === 'chrome-error:';
    const net_error = errorPage
      ? ((/ERR_[A-Z_]+/.exec(document.documentElement.innerHTML) || [])[0] || null)
      : null;

    return { status, href: location.href, challenge, denied, consent, error_page: errorPage, net_error, title_chars: document.title.length };
  })()`;

  /** The verdict of a load that failed with Chromium error `name`. */
  function netErrorVerdict(name) {
    if (name && NET_BLOCK.test(name)) return { verdict: 'block', reason: 'connection_refused' };
    // Chromium's own error page for an empty 4xx/5xx body.
    if (name === 'ERR_HTTP_RESPONSE_CODE_FAILURE')
      return { verdict: 'block', reason: 'http_error_page' };
    if (name === 'ERR_TIMED_OUT' || name === 'ERR_CONNECTION_TIMED_OUT')
      return { verdict: 'error', reason: 'step_timeout' };
    return { verdict: 'error', reason: 'navigation_failed' };
  }

  const steps = [];

  /** Load `url` (a GET) as step `kind`; returns `{ verdict, reason }`. */
  async function visit(kind, url, extra) {
    const step = Object.assign({ kind }, extra || {});
    steps.push(step);
    const started = Date.now();
    browser.clearNetwork();
    try {
      await browser.goto(url, { waitUntil: 'domcontentloaded', timeout: CFG.step_timeout_ms });
    } catch (error) {
      step.ms = Date.now() - started;
      step.status = null;
      step.error_code = (error && error.code) || 'INTERNAL';
      step.net_error = netErrorName(error);
      if (step.error_code === 'SITE_MODE_REFUSED')
        return { verdict: 'error', reason: 'site_mode_refused' };
      if (step.error_code === 'TIMEOUT' && !step.net_error)
        return { verdict: 'error', reason: 'step_timeout' };
      return netErrorVerdict(step.net_error);
    }
    // Let an interstitial's own script draw its widget before reading the page.
    await sleep(CFG.settle_ms);
    const page = await browser.evaluate(INSPECT);
    let status = page.status;
    if (!status) {
      // Fallback: the main document's entry in the network log.
      const entries = await browser.network();
      const own = entries.filter(e => e.url === page.href && typeof e.status === 'number');
      status = own.length > 0 ? own[own.length - 1].status : null;
    }
    step.ms = Date.now() - started;
    step.status = status;
    if (page.error_page) {
      step.net_error = page.net_error;
      // The connection failed and the site sent no page: a block.
      return page.net_error
        ? netErrorVerdict(page.net_error)
        : { verdict: 'block', reason: 'connection_failed' };
    }
    step.title_chars = page.title_chars;
    step.consent_overlay = page.consent;
    if (page.challenge) return { verdict: 'challenge', reason: page.challenge };
    if (status === 403 || status === 429) return { verdict: 'block', reason: 'http_' + status };
    if (page.denied) return { verdict: 'block', reason: 'access_denied_page' };
    if (typeof status === 'number' && status >= 400)
      return { verdict: 'error', reason: 'http_' + status };
    return { verdict: 'ok', reason: null, consent: page.consent };
  }

  // The pages a read-only flow must not open, by path and query: sign-in,
  // account, cart, checkout, messaging, subscribing, posting. One pattern
  // (its source, as page scripts take strings) for the result links and for
  // the GET form a search may go through.
  const DENY = String.raw`(^|[\/_.?=&-])(login|log-in|signin|sign-in|logout|log-out|signout|register|signup|sign-up|account|my-account|profile|cart|basket|checkout|order|wishlist|favou?rites|compare|message|messages|chat|contact|password|auth|oauth|subscribe|newsletter|add|post|publish|new-ad|create)([\/_.?=&-]|$)`;

  // The URL of a search through the start page's first GET form with a text
  // field: the form's own action and fields, as a submit would send them, but
  // loaded with `goto` so nothing is submitted. A POST form is never used,
  // nor a GET form that is not a search: one with a password field (a GET
  // sign-in), one whose action is a denied page (a newsletter or sign-in
  // form), or any form of a page that is itself a denied page (the start
  // page redirected to a sign-in page).
  const GET_FORM_SEARCH = `((query, denySource) => {
    const deny = new RegExp(denySource, 'i');
    if (deny.test(location.pathname + location.search)) return null;
    for (const form of Array.from(document.forms)) {
      const method = (form.getAttribute('method') || 'get').toLowerCase();
      if (method !== 'get') continue;
      if (form.querySelector('input[type=password]')) continue;
      const field = form.querySelector('input[type=search][name], input[type=text][name], input:not([type])[name]');
      if (!field) continue;
      const url = new URL(form.getAttribute('action') || location.href, location.href);
      if (!/^https?:$/.test(url.protocol)) continue;
      if (deny.test(url.pathname)) continue;
      const params = new URLSearchParams();
      for (const hidden of Array.from(form.querySelectorAll('input[type=hidden][name]'))) {
        params.append(hidden.name, hidden.value);
      }
      params.append(field.name, query);
      url.search = params.toString();
      url.hash = '';
      return url.href;
    }
    return null;
  })`;

  // The result links of the results page: same-site http(s) links, main
  // content first, without the pages a read-only flow must not open
  // (sign-in, account, cart, checkout, messaging) and without this page.
  const RESULT_LINKS = `((site, pattern, selector, denySource) => {
    const deny = new RegExp(denySource, 'i');
    const re = pattern ? new RegExp(pattern) : null;
    const here = location.href.split('#')[0];
    const seen = new Set();
    const out = [];
    const roots = [document.querySelector('main, [role=main], #content, #main'), document].filter(Boolean);
    for (const root of roots) {
      for (const a of Array.from(root.querySelectorAll(selector || 'a[href]'))) {
        let url;
        try { url = new URL(a.getAttribute('href'), location.href); } catch (e) { continue; }
        if (!/^https?:$/.test(url.protocol)) continue;
        const host = url.hostname.toLowerCase();
        if (host !== site && !host.endsWith('.' + site)) continue;
        url.hash = '';
        const href = url.href;
        if (href === here || seen.has(href) || url.pathname === '/' ) continue;
        const tail = url.pathname + url.search;
        if (deny.test(tail)) continue;
        if (re && !re.test(tail)) continue;
        seen.add(href);
        out.push(href);
      }
    }
    return out;
  })`;

  async function flow() {
    let r = await visit('start', CFG.start_url);
    if (r.verdict !== 'ok') return r;

    let searchUrl = null;
    let via = 'template';
    if (CFG.search_url) {
      searchUrl = CFG.search_url.split('{query}').join(encodeURIComponent(CFG.query));
    } else {
      via = 'get_form';
      searchUrl = await browser.evaluate(
        GET_FORM_SEARCH + '(' + JSON.stringify(CFG.query) + ',' + JSON.stringify(DENY) + ')',
      );
      if (!searchUrl) {
        return {
          verdict: r.consent ? 'challenge' : 'error',
          reason: r.consent ? 'consent_wall' : 'no_get_search_form',
        };
      }
    }
    await pace();
    r = await visit('search', searchUrl, { via });
    if (r.verdict !== 'ok') return r;

    const links = await browser.evaluate(
      RESULT_LINKS +
        '(' +
        [CFG.site, CFG.result_link_pattern, CFG.result_link_selector, DENY]
          .map(v => JSON.stringify(v))
          .join(',') +
        ')',
    );
    results_found = links.length;
    if (links.length === 0) {
      return {
        verdict: r.consent ? 'challenge' : 'error',
        reason: r.consent ? 'consent_wall' : 'no_result_links',
      };
    }
    for (const link of links.slice(0, CFG.results)) {
      await pace();
      r = await visit('result', link, { index: results_opened });
      results_opened += 1;
      if (r.verdict !== 'ok') return r;
    }
    return { verdict: 'pass', reason: null };
  }

  let results_found = 0;
  let results_opened = 0;
  let verdict;
  try {
    verdict = await flow();
  } catch (error) {
    // An unexpected failure of the flow itself; its message may quote the
    // page, so only its code travels.
    verdict = {
      verdict: 'error',
      reason: 'flow_failed',
      error_code: (error && error.code) || 'INTERNAL',
    };
  }
  return {
    outcome: verdict.verdict,
    reason: verdict.reason,
    error_code: verdict.error_code || null,
    steps,
    results_found,
    results_opened,
  };
}

globalThis.ahRealSiteFlow = realSiteFlow;

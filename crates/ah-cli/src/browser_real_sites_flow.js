// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The read-only flow of one site of `ah browser real-sites`
// (`crate::browser_real_sites`; specs/Browser-Automation/Browser-Command.md
// § The real-site suite). It runs as an `ah browser run-script` script, in
// the script sandbox, as `realSiteFlow(CFG)` called by the Rust side:
//
//   navigate to the start page -> search (a GET) -> open N result links,
//   reading each page's HTTP status and whether it is a challenge or a
//   block page -> on each result page that is a listing, capture it and
//   read whether its price and availability are readable.
//
// What this script never does, by construction: click, type, submit a form,
// sign in, accept a banner, or send anything but a GET navigation. Every
// navigation is `browser.goto` (a GET); the search is a URL built from the
// operator's template or from a GET form's own fields, then loaded with
// `goto`. The profile's site modes (read-only around the site) refuse any
// unsafe request the pages themselves would send.
//
// What it returns holds no page content: HTTP statuses, timings, fixed
// reason tokens, Chromium `ERR_*` error names, booleans and counts. No URL
// beyond the start page, no title, no text: listing titles, prices and
// sellers must not reach the report. The one place a listing's content goes
// is its capture (a screenshot and a reduced snapshot: title, URL, price
// text, availability text), written with `browser.screenshot` and
// `browser.artifact` into the run's `--output-dir`, which the Rust side
// points at the operator's private capture directory.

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

  /** How long a configured listing selector is waited for on a page. */
  const LISTING_WAIT_MS = 10000;

  /** A sign-in page, by its path and query. */
  const SIGN_IN =
    /(^|[/_.?=&-])(login|log-in|signin|sign-in|logon|sso|auth|oauth|authenticate)([/_.?=&-]|$)/i;

  function pathAndQuery(href) {
    try {
      const url = new URL(href);
      return url.pathname + url.search;
    } catch {
      return '';
    }
  }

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
    return judgePage(step, started, url);
  }

  /**
   * Judge the page the browser shows now, recorded in `step`: a challenge,
   * a block, an error page, a sign-in redirect, or an ordinary page. `url`
   * is the URL that was loaded (null when the page is judged where another
   * script left it, so no sign-in redirect is inferred).
   */
  async function judgePage(step, started, url) {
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
    // A page the site sent to its sign-in page: the profile is not signed in
    // (a console, before the person signed in once with
    // `ah browser real-sites sign-in`). The flow never signs in itself.
    if (url && SIGN_IN.test(pathAndQuery(page.href)) && !SIGN_IN.test(pathAndQuery(url)))
      return { verdict: 'error', reason: 'sign_in_required' };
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

  // Whether the current page is a listing, and whether its price and
  // availability are readable. Runs in the page (stringified, so it must
  // not close over anything). Detectors, in order:
  //
  // 1. the site's own `listing_selector` (a CSS selector present only on a
  //    listing page) and its `price_selector` / `availability_selector`;
  // 2. schema.org markup (https://schema.org/Product, /Offer,
  //    /AggregateOffer) as JSON-LD (https://json-ld.org/) or microdata
  //    (https://html.spec.whatwg.org/multipage/microdata.html), which most
  //    shops and many classifieds carry for search engines;
  // 3. the site's `result_link_pattern`: a page reached through a link the
  //    operator said is a listing link.
  //
  // A configured selector that finds nothing falls back to schema.org. It
  // returns booleans and tokens for the report, and `snapshot` (the page's
  // title, URL, price text and availability text), which only ever goes to
  // the private capture.
  function listingProbe(cfg) {
    const clean = value =>
      String(value == null ? '' : value)
        .replace(/\s+/g, ' ')
        .trim()
        .slice(0, 300);
    let selectorError = false;
    const query = selector => {
      if (!selector) return null;
      try {
        return document.querySelector(selector);
      } catch {
        selectorError = true;
        return null;
      }
    };
    // An element's text: its `content` attribute, else its text, else (for
    // a web component that draws into an open shadow root) the shadow
    // root's text.
    const textOf = el => {
      if (!el) return '';
      const own = clean(el.getAttribute('content') || el.textContent);
      if (/\d/.test(own) || !el.shadowRoot) return own;
      return clean(el.shadowRoot.textContent) || own;
    };

    // schema.org: every JSON-LD node (arrays and `@graph` flattened), then
    // the microdata items.
    const typeNames = node => {
      const raw = node && node['@type'];
      return (Array.isArray(raw) ? raw : [raw]).map(t => String(t || '').replace(/^.*[/#:]/, ''));
    };
    const nodes = [];
    const walk = (value, depth) => {
      if (!value || typeof value !== 'object' || depth > 6 || nodes.length > 500) return;
      if (Array.isArray(value)) {
        value.forEach(v => walk(v, depth + 1));
        return;
      }
      nodes.push(value);
      for (const key of ['@graph', 'offers', 'mainEntity', 'itemOffered', 'hasVariant']) {
        if (value[key]) walk(value[key], depth + 1);
      }
    };
    for (const script of Array.from(
      document.querySelectorAll('script[type="application/ld+json"]'),
    ).slice(0, 50)) {
      try {
        walk(JSON.parse(script.textContent || ''), 0);
      } catch {
        // A malformed block is not a listing signal; skip it.
      }
    }
    const PRODUCT = /^(Product|ProductGroup|IndividualProduct|ProductModel|Vehicle|Car)$/;
    const OFFER = /^(Offer|AggregateOffer)$/;
    const products = nodes.filter(n => typeNames(n).some(t => PRODUCT.test(t)));
    const offers = nodes.filter(n => typeNames(n).some(t => OFFER.test(t)));
    const microItems = Array.from(document.querySelectorAll('[itemscope][itemtype]')).filter(el =>
      /schema\.org\/(Product|ProductGroup|IndividualProduct|Offer|AggregateOffer|Vehicle|Car)\b/i.test(
        el.getAttribute('itemtype'),
      ),
    );
    const schemaListing = products.length > 0 || offers.length > 0 || microItems.length > 0;

    const hasDigit = value => /\d/.test(String(value == null ? '' : value));
    const schemaPrice = () => {
      for (const offer of offers) {
        for (const key of ['price', 'lowPrice', 'highPrice']) {
          if (hasDigit(offer[key]))
            return (
              clean(offer[key]) + (offer.priceCurrency ? ' ' + clean(offer.priceCurrency) : '')
            );
        }
        const spec = offer.priceSpecification;
        const specs = Array.isArray(spec) ? spec : [spec];
        for (const s of specs) if (s && hasDigit(s.price)) return clean(s.price);
      }
      const micro = document.querySelector('[itemprop=price], [itemprop=lowPrice]');
      const microText = textOf(micro);
      if (hasDigit(microText)) return microText;
      const meta = document.querySelector(
        'meta[property="product:price:amount"], meta[property="og:price:amount"]',
      );
      if (meta && hasDigit(meta.getAttribute('content')))
        return clean(meta.getAttribute('content'));
      return '';
    };
    const schemaAvailability = () => {
      for (const offer of offers) {
        if (offer.availability) return clean(offer.availability);
      }
      const micro = document.querySelector('[itemprop=availability]');
      if (micro)
        return clean(
          micro.getAttribute('href') || micro.getAttribute('content') || micro.textContent,
        );
      const meta = document.querySelector(
        'meta[property="product:availability"], meta[property="og:availability"]',
      );
      return meta ? clean(meta.getAttribute('content')) : '';
    };

    const listingEl = query(cfg.listing_selector);
    const priceEl = query(cfg.price_selector);
    const availabilityEl = query(cfg.availability_selector);
    let detectedBy = null;
    if (listingEl) detectedBy = 'selector';
    else if (schemaListing) detectedBy = 'schema_org';
    else if (cfg.matched_pattern) detectedBy = 'pattern';

    let priceText = textOf(priceEl);
    let priceVia = hasDigit(priceText) ? 'selector' : null;
    if (!priceVia) {
      priceText = schemaPrice();
      priceVia = priceText ? 'schema_org' : null;
    }
    let availabilityText = textOf(availabilityEl);
    let availabilityVia = availabilityText ? 'selector' : null;
    if (!availabilityVia) {
      availabilityText = schemaAvailability();
      availabilityVia = availabilityText ? 'schema_org' : null;
    }

    // A normalized token: schema.org's ItemAvailability names
    // (https://schema.org/ItemAvailability) first, then common shop words.
    const lower = availabilityText.toLowerCase();
    let availability = 'unknown';
    if (
      /outofstock|soldout|discontinued|out of stock|sold out|unavailable|not available|ausverkauft|vergriffen|nicht (auf lager|verf|lieferbar)|nicht mehr|épuisé|epuise|agotado/.test(
        lower,
      )
    )
      availability = 'out_of_stock';
    else if (/preorder|presale|pre-order|vorbestell/.test(lower)) availability = 'preorder';
    else if (/backorder|back order|on request|auf anfrage|nachbestell/.test(lower))
      availability = 'backorder';
    else if (/limitedavailability|limited|few left|nur noch/.test(lower)) availability = 'limited';
    else if (
      /instock|instoreonly|onlineonly|in stock|available|auf lager|lieferbar|verfügbar|sofort|en stock|disponible/.test(
        lower,
      )
    )
      availability = 'in_stock';

    return {
      listing: detectedBy !== null,
      detected_by: detectedBy,
      price_readable: priceVia !== null,
      price_via: priceVia,
      availability_readable: availabilityVia !== null,
      availability_via: availabilityVia,
      availability,
      selector_error: selectorError,
      snapshot: {
        title: clean(document.title),
        url: location.href,
        price_text: priceText,
        availability_text: availabilityText,
      },
    };
  }

  /** Probe the current page; capture it when it is a listing. */
  async function inspectListing(index, matchedPattern) {
    // A page may draw its listings after its DOM is ready (a catalog
    // rendered by script): a configured listing selector is waited for, for
    // a bounded time, before the page is judged.
    if (CFG.listing_selector) {
      try {
        await browser.waitFor(CFG.listing_selector, {
          timeout: LISTING_WAIT_MS,
          state: 'attached',
        });
      } catch {
        // Not there (or not a valid selector, which the probe reports).
      }
    }
    // Likewise a price a component fills in late: a configured price
    // selector is given the same bounded time to hold a digit.
    if (CFG.price_selector) {
      const priced =
        '(() => { try { const el = document.querySelector(' +
        JSON.stringify(CFG.price_selector) +
        "); if (!el) return false; return /\\d/.test((el.getAttribute('content') || '') + el.textContent + (el.shadowRoot ? el.shadowRoot.textContent : '')); } catch { return true; } })()";
      const deadline = Date.now() + LISTING_WAIT_MS;
      while (!(await browser.evaluate(priced)) && Date.now() < deadline) await sleep(250);
    }
    const probe = await browser.evaluate(
      '(' +
        listingProbe.toString() +
        ')(' +
        JSON.stringify({
          listing_selector: CFG.listing_selector,
          price_selector: CFG.price_selector,
          availability_selector: CFG.availability_selector,
          matched_pattern: matchedPattern,
        }) +
        ')',
    );
    if (probe.selector_error) selector_error = true;
    if (!probe.listing) return;
    // Only these fields reach the report; the snapshot goes to the capture.
    const entry = {
      index,
      detected_by: probe.detected_by,
      price_readable: probe.price_readable,
      price_via: probe.price_via,
      availability_readable: probe.availability_readable,
      availability_via: probe.availability_via,
      availability: probe.availability,
      captured: false,
    };
    listings.push(entry);
    if (!CFG.capture) return;
    const name = 'listing-' + index;
    try {
      await browser.screenshot(name);
      const snapshot = Object.assign({}, probe.snapshot, {
        availability: probe.availability,
        detected_by: probe.detected_by,
        price_readable: probe.price_readable,
        availability_readable: probe.availability_readable,
        captured_at: new Date().toISOString(),
      });
      await browser.artifact(
        name + '.json',
        JSON.stringify(snapshot, null, 2) + '\n',
        'application/json',
      );
      entry.captured = true;
    } catch (error) {
      // A capture that fails leaves `captured` false; the Rust side counts
      // the files actually written.
      entry.capture_error = (error && error.code) || 'INTERNAL';
    }
  }

  // `ah browser real-sites sign-in`'s check, after the person's turn
  // (`CFG.sign_in_check`): is the console signed in? Where the person left
  // the page says nothing (they may press Done on a bot-check interstitial
  // or any account page), so the check loads the site's start page (a GET)
  // as the suite does and judges it by the suite's own rules (`visit`): a
  // redirect to a sign-in page is `still_on_sign_in`, a challenge page is
  // `interstitial`. A start page that lands on another host than its own
  // (an account host of the same site, say, after an OAuth redirect) has
  // not opened the console either. Only a start page that loads on its own
  // host, is no sign-in page and no challenge is `pass`.
  async function signInCheck() {
    const r = await visit('start', CFG.start_url);
    if (r.verdict === 'challenge') return { verdict: 'error', reason: 'interstitial' };
    if (r.verdict === 'error' && r.reason === 'sign_in_required')
      return { verdict: 'error', reason: 'still_on_sign_in' };
    if (r.verdict !== 'ok') return { verdict: 'error', reason: 'start_page_failed' };
    const host = String(await browser.evaluate('location.hostname')).toLowerCase();
    // The host it landed on goes back too, so the operator can be told
    // where to point `start_url`.
    if (host !== new URL(CFG.start_url).hostname.toLowerCase())
      return { verdict: 'error', reason: 'left_the_start_page', landed_host: host };
    return { verdict: 'pass', reason: null };
  }

  // A site pack's health check (SITE-AREQ5; `crate::browser_site_pack_health`)
  // runs the pack's own script between two judgements of this flow:
  //
  // - `health_start`: load the check's URL (a GET) and judge it as the
  //   suite's start page is judged, so a challenge or a block is reported as
  //   such before the pack's script runs at all;
  // - `health_after`: judge the page the pack's script left, without loading
  //   anything, after the script failed: a challenge or a block it ran into
  //   is the site's doing, not a broken pack.
  async function healthStart() {
    const r = await visit('start', CFG.start_url);
    return r.verdict === 'ok' ? { verdict: 'pass', reason: null } : r;
  }

  async function healthAfter() {
    const step = { kind: 'after' };
    steps.push(step);
    const r = await judgePage(step, Date.now(), null);
    return r.verdict === 'ok' ? { verdict: 'pass', reason: null } : r;
  }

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

    // A catalog that shows its listings on the results page itself (no page
    // per listing): the results page is the listing that is read and
    // captured, and no further page is opened.
    if (CFG.listings_on_results) {
      await inspectListing(0, false);
      return judge();
    }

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
      const index = results_opened;
      r = await visit('result', link, { index });
      results_opened += 1;
      if (r.verdict !== 'ok') return r;
      await inspectListing(index, Boolean(CFG.result_link_pattern));
    }
    return judge();
  }

  /** The verdict of a flow that loaded every page it meant to. */
  function judge() {
    if (selector_error) return { verdict: 'error', reason: 'invalid_selector' };
    // BRW-AREQ1's flow is "open a listing, capture it, read its price and
    // availability": a run that opened no listing, or none whose price and
    // availability both read, has not shown that, so it is not a pass.
    if (listings.length === 0) return { verdict: 'error', reason: 'no_listing_found' };
    if (!listings.some(l => l.price_readable && l.availability_readable))
      return { verdict: 'error', reason: 'price_or_availability_unreadable' };
    return { verdict: 'pass', reason: null };
  }

  let results_found = 0;
  let results_opened = 0;
  let selector_error = false;
  const listings = [];
  let verdict;
  try {
    verdict = await (CFG.sign_in_check === true
      ? signInCheck()
      : CFG.health === 'start'
        ? healthStart()
        : CFG.health === 'after'
          ? healthAfter()
          : flow());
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
    landed_host: verdict.landed_host || null,
    steps,
    results_found,
    results_opened,
    listings,
  };
}

globalThis.ahRealSiteFlow = realSiteFlow;

/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The custom-form helper (specs/Agent-Feedback.md § Helper library and § The
 * feedback kit), served at GET /api/v1/feedback-client.js. It speaks the
 * `ah.feedback.v1` postMessage protocol for the page, and adds the kit's
 * declarative layer: the named fields are collected and typed, a
 * <button data-ah-submit> submits them, data-ah-required blocks the submit
 * until filled, the frame's height follows the page, the theme follows the
 * parent's (`ah.feedback.init`, then `ah.feedback.theme` on every change),
 * and AhFeedback.chart(el, spec) and <figure data-ah-chart='…'> draw line,
 * bar and scatter charts as inline SVG with the UI kit's chart module.
 * The reference is feedback-kit.md.
 */
(function () {
  'use strict';
  var protocol = 'ah.feedback.v1';
  // The protocol's message version (the parent accepts 1.0.0 only).
  var version = '1.0.0';
  // 2.0.0: the shared UI kit (specs/Design-System/UI-Kit.md); the status
  // tokens, callout modifiers and button classes renamed with no aliases.
  var kitVersion = '2.0.0';
  var match = window.location.pathname.match(
    /\/tasks\/([^/]+)\/feedback\/([^/]+)\/content(?:\/|$)/,
  );
  var taskId = match ? decodeURIComponent(match[1]) : '';
  var feedbackId = match ? decodeURIComponent(match[2]) : '';
  var initHandlers = [];
  var initialized = false;
  var context = null;
  var themeHandlers = [];

  function envelope(type, payload) {
    var message = { protocol: protocol, version: version, type: type, feedbackId: feedbackId };
    if (payload !== undefined) message.payload = payload;
    return message;
  }
  function post(type, payload) {
    window.parent.postMessage(envelope(type, payload), '*');
  }

  /** The `--ah-*` token values a host sends are colours, never declarations. */
  var TOKEN_NAME = /^--ah-[a-z0-9-]+$/;
  var TOKEN_VALUE = /^[#(),.%/\w\s-]+$/;
  /** The token names the last theme set on <html>, so the next one replaces them all. */
  var appliedTokens = [];
  function applyTheme(ctx) {
    var root = document.documentElement;
    if (ctx.theme === 'dark' || ctx.theme === 'light') root.setAttribute('data-theme', ctx.theme);
    if (typeof ctx.themeId === 'string' && /^[\w-]+$/.test(ctx.themeId)) {
      root.setAttribute('data-theme-id', ctx.themeId);
    } else {
      root.removeAttribute('data-theme-id');
    }
    // A theme replaces the one before: a token it does not send falls back to
    // the kit's own value for its base, never to the previous theme's.
    appliedTokens.forEach(function (name) {
      root.style.removeProperty(name);
    });
    appliedTokens = [];
    var tokens = ctx.tokens;
    if (!tokens || typeof tokens !== 'object') return;
    Object.keys(tokens).forEach(function (name) {
      var value = tokens[name];
      if (TOKEN_NAME.test(name) && typeof value === 'string' && TOKEN_VALUE.test(value)) {
        root.style.setProperty(name, value);
        appliedTokens.push(name);
      }
    });
  }

  /** The theme part of a payload (`init`'s, or all of `ah.feedback.theme`'s). */
  function themeOf(payload) {
    var theme = { theme: payload.theme };
    if (payload.themeId !== undefined) theme.themeId = payload.themeId;
    if (payload.tokens !== undefined) theme.tokens = payload.tokens;
    return theme;
  }

  /**
   * `ah.feedback.theme`: the parent's theme changed while the form is open.
   * Applied as `init`'s is, and kept in the context; the page's own
   * `onTheme` handlers run after. Before `init` it is ignored (`init` carries
   * the theme of the moment).
   */
  function onThemeMessage(payload) {
    if (!initialized || !payload || typeof payload !== 'object') return;
    var theme = themeOf(payload);
    applyTheme(theme);
    context = Object.assign({}, context, theme);
    if (theme.themeId === undefined) delete context.themeId;
    if (theme.tokens === undefined) delete context.tokens;
    themeHandlers.forEach(function (handler) {
      handler(theme);
    });
  }

  window.addEventListener('message', function (event) {
    var data = event.data;
    // Only the hosting page speaks for the parent: a frame this page embeds
    // (a preview, any https: page) cannot hand it a context or a theme.
    if (event.source !== window.parent) return;
    if (!data || data.protocol !== protocol || data.feedbackId !== feedbackId) return;
    if (data.type === 'ah.feedback.theme') {
      onThemeMessage(data.payload);
      return;
    }
    if (data.type !== 'ah.feedback.init') return;
    initialized = true;
    context = data.payload || {};
    // Hosted: the WebUI shows the question as the form's title, so the
    // page's restated title (<h2 data-ah-title>) hides (feedback-kit.css).
    document.documentElement.setAttribute('data-ah-hosted', '');
    // The kit's tokens follow the theme the parent sends: its base (dark or
    // light, the kit's own two token sets) and, from a WebUI that sends them,
    // the theme's id and its resolved `--ah-*` tokens, so the page matches
    // every theme (Fjord, Daylight, ...), not only the two bases.
    applyTheme(context);
    // ... and its face: the parent hands over the font's bytes (this page's
    // opaque origin cannot fetch the parent's font), the first of --ah-font.
    var font = context.font;
    if (font && font.family && font.data && typeof FontFace === 'function' && document.fonts) {
      try {
        document.fonts.add(
          new FontFace(font.family, font.data, { weight: font.weight || 'normal' }),
        );
      } catch {
        // A face the browser cannot read leaves the fallback sans.
      }
    }
    initHandlers.forEach(function (handler) {
      handler(context, event);
    });
    redrawCharts();
  });

  // ------------------------------------------------------------ fields --

  var FIELD_SELECTOR = 'input[name], select[name], textarea[name]';

  function fieldsOf(root) {
    return Array.prototype.filter.call(
      (root || document).querySelectorAll(FIELD_SELECTOR),
      function (el) {
        return !el.disabled && !/^(button|submit|reset|image|file)$/i.test(el.type || '');
      },
    );
  }

  function typed(el, raw) {
    var as = el.getAttribute('data-ah-type');
    if (as === 'string') return raw;
    if (as === 'number' || (!as && /^(number|range)$/i.test(el.type || ''))) {
      return raw === '' || raw === null ? null : Number(raw);
    }
    if (as === 'boolean') return raw === true || raw === 'true' || raw === 'on' || raw === '1';
    if (as === 'json') {
      try {
        return JSON.parse(raw);
      } catch {
        return raw;
      }
    }
    return raw;
  }

  /**
   * The values of every named control: numbers for number and range inputs,
   * a boolean for a lone checkbox, an array for checkboxes sharing a name, a
   * multi-select or any other repeated name, the checked value (or null) for
   * radios. `data-ah-type="number|boolean|json|string"` overrides the type.
   */
  function values(root) {
    var groups = {};
    var order = [];
    fieldsOf(root).forEach(function (el) {
      if (!groups[el.name]) {
        groups[el.name] = [];
        order.push(el.name);
      }
      groups[el.name].push(el);
    });
    var out = {};
    order.forEach(function (name) {
      var els = groups[name];
      var first = els[0];
      var type = (first.type || '').toLowerCase();
      if (type === 'radio') {
        var checked = els.filter(function (el) {
          return el.checked;
        })[0];
        out[name] = checked ? typed(checked, checked.value) : null;
      } else if (type === 'checkbox') {
        if (els.length === 1 && !first.hasAttribute('data-ah-multiple')) {
          // A lone checkbox is a boolean (checked or not, whatever its value);
          // another data-ah-type sends its typed value when checked, else null.
          var as = first.getAttribute('data-ah-type');
          out[name] =
            as === null || as === 'boolean'
              ? first.checked
              : first.checked
                ? typed(first, first.value)
                : null;
        } else {
          out[name] = els
            .filter(function (el) {
              return el.checked;
            })
            .map(function (el) {
              return typed(el, el.value);
            });
        }
      } else if (first.tagName === 'SELECT' && first.multiple) {
        out[name] = Array.prototype.filter
          .call(first.options, function (o) {
            return o.selected;
          })
          .map(function (o) {
            return typed(first, o.value);
          });
      } else if (els.length > 1) {
        out[name] = els.map(function (el) {
          return typed(el, el.value);
        });
      } else {
        out[name] = typed(first, first.value);
      }
    });
    return out;
  }

  function filled(name, root) {
    var els = fieldsOf(root).filter(function (el) {
      return el.name === name;
    });
    if (!els.length) return true;
    var type = (els[0].type || '').toLowerCase();
    if (type === 'radio' || type === 'checkbox') {
      return els.some(function (el) {
        return el.checked;
      });
    }
    if (els[0].tagName === 'SELECT' && els[0].multiple) {
      return Array.prototype.some.call(els[0].options, function (o) {
        return o.selected && o.value !== '';
      });
    }
    return els.some(function (el) {
      return String(el.value).trim() !== '';
    });
  }

  /** The names of the required fields not filled yet (`data-ah-required` on a field or its fieldset). */
  function missing(root) {
    var names = [];
    Array.prototype.forEach.call(
      (root || document).querySelectorAll('[data-ah-required]'),
      function (holder) {
        var named = holder.matches(FIELD_SELECTOR) ? [holder] : fieldsOf(holder);
        named.forEach(function (el) {
          if (names.indexOf(el.name) < 0 && !filled(el.name, root)) names.push(el.name);
        });
      },
    );
    return names;
  }

  function markMissing(names) {
    fieldsOf().forEach(function (el) {
      if (names.indexOf(el.name) >= 0) el.setAttribute('aria-invalid', 'true');
      else if (el.getAttribute('aria-invalid') === 'true') el.removeAttribute('aria-invalid');
    });
  }

  function refreshSubmit() {
    var blocked = missing().length > 0;
    Array.prototype.forEach.call(document.querySelectorAll('[data-ah-submit]'), function (b) {
      b.disabled = blocked;
      if (blocked) b.setAttribute('aria-disabled', 'true');
      else b.removeAttribute('aria-disabled');
    });
  }

  function submitFrom(button) {
    var names = missing();
    markMissing(names);
    if (names.length) {
      var first = fieldsOf().filter(function (el) {
        return el.name === names[0];
      })[0];
      if (first && first.focus) first.focus();
      return false;
    }
    var response = values();
    // The pressed button's own name and value, as an HTML form's submitter.
    if (button && button.name) response[button.name] = typed(button, button.value);
    window.AhFeedback.submit(response);
    return true;
  }

  document.addEventListener('click', function (event) {
    var target = event.target && event.target.closest ? event.target : null;
    if (!target) return;
    var submit = target.closest('[data-ah-submit]');
    if (submit) {
      event.preventDefault();
      submitFrom(submit);
      return;
    }
    if (target.closest('[data-ah-cancel]')) {
      event.preventDefault();
      window.AhFeedback.cancel();
    }
  });
  // A <form> never navigates (the CSP forbids it): Enter submits through the kit.
  document.addEventListener('submit', function (event) {
    event.preventDefault();
    var button = event.target.querySelector('[data-ah-submit]');
    if (button) submitFrom(button);
  });
  ['input', 'change'].forEach(function (type) {
    document.addEventListener(type, function () {
      if (document.querySelector('[aria-invalid="true"]')) markMissing(missing());
      refreshSubmit();
    });
  });

  // ------------------------------------------------------------ resize --

  var lastHeight = 0;
  var resizeQueued = false;
  // The content's own height, not the document's: the document is at least as
  // tall as the frame, so measuring it would let the frame grow but never
  // shrink. The body (height auto) and its in-flow children give the bottom of
  // the content, whatever the frame's current height.
  function marginBottom(el) {
    return parseFloat(window.getComputedStyle(el).marginBottom) || 0;
  }
  function measuredHeight() {
    var body = document.body;
    var doc = document.documentElement;
    if (!body) return Math.ceil(doc ? doc.scrollHeight : 0);
    var bottom = body.getBoundingClientRect().bottom + marginBottom(body);
    for (var child = body.firstElementChild; child; child = child.nextElementSibling) {
      var position = window.getComputedStyle(child).position;
      if (position === 'fixed' || position === 'absolute') continue;
      bottom = Math.max(bottom, child.getBoundingClientRect().bottom + marginBottom(child));
    }
    var scrolled = window.pageYOffset || (doc ? doc.scrollTop : 0) || 0;
    return Math.ceil(bottom + scrolled);
  }
  function autoResize() {
    if (resizeQueued) return;
    resizeQueued = true;
    (window.requestAnimationFrame || window.setTimeout)(function () {
      resizeQueued = false;
      var height = measuredHeight();
      if (height > 0 && Math.abs(height - lastHeight) > 1) {
        lastHeight = height;
        post('ah.feedback.resize', { height: height });
      }
    });
  }

  // ------------------------------------------------------------- chart --

  // The UI kit's chart module (assets/ui-kit/ah-chart.js), shared with the
  // Extension Page Kit. GENERATED between the markers by
  // webui/app/scripts/build-ui-kit.ts (`just ui-kit-build`): edit the module,
  // not this copy. This page has one URL and no module loader, so the
  // module is inlined rather than imported.
  // @ah-chart-module:begin
  var AhChart = (function () {
    'use strict';
    /**
     * The UI kit's chart module (specs/Design-System/UI-Kit.md § Classes,
     * `figure[data-ah-chart]`), shared by both kits: the Question Kit's
     * `AhFeedback.chart` and the Extension Page Kit's client runtime, which draws
     * every `figure[data-ah-chart]` after a morph.
     *
     * A chart spec is `{type: 'line'|'bar'|'scatter', x: [...], series: [{name,
     * values, tone?, color?, dashed?}], xLabel?, yLabel?, title?, height?, yMin?,
     * yMax?, markers?: [{x, label?}], legend?}`. It is drawn as inline SVG in the
     * kit's palette (`--ah-chart-1..6`, or a series' tone), so it follows the
     * theme.
     *
     * Inert by construction: a spec may come from an extension or an agent, so
     * every label is placed with `textContent`, every element is made with DOM
     * calls (never by parsing a string as markup), a series colour is only a
     * kit token, a tone or a hex colour, and a declared spec is parsed as JSON
     * under size limits. A spec that does not parse or validate leaves the
     * figure as it was: its figcaption still says what it shows.
     */

    const SVG_NS = 'http://www.w3.org/2000/svg';

    /** Limits on a declared spec: its JSON text, its series and its points. */
    const CHART_LIMITS = Object.freeze({ bytes: 64 * 1024, series: 24, points: 5000 });

    const TYPES = ['line', 'bar', 'scatter'];
    const TONES = [
      'active',
      'queued',
      'waiting',
      'warning',
      'error',
      'success',
      'paused',
      'skipped',
      'neutral',
    ];
    const SAFE_COLOR = /^(#[0-9a-f]{3,8}|var\(--ah-[a-z0-9-]+\))$/i;

    /**
     * Validates a chart spec object. Returns the spec, or null with no partial
     * acceptance: an unknown type, a series without an array of values, a value
     * that is neither a finite number nor null, or a spec past the limits.
     */
    function validateChartSpec(spec) {
      if (!spec || typeof spec !== 'object' || Array.isArray(spec)) return null;
      if (spec.type !== undefined && !TYPES.includes(spec.type)) return null;
      if (!Array.isArray(spec.series) || spec.series.length > CHART_LIMITS.series) return null;
      let points = 0;
      for (const s of spec.series) {
        if (!s || typeof s !== 'object' || !Array.isArray(s.values)) return null;
        points += s.values.length;
        if (!s.values.every(v => v === null || (typeof v === 'number' && Number.isFinite(v)))) {
          return null;
        }
      }
      if (spec.x !== undefined) {
        if (!Array.isArray(spec.x)) return null;
        if (
          !spec.x.every(v => typeof v === 'string' || (typeof v === 'number' && Number.isFinite(v)))
        ) {
          return null;
        }
        points += spec.x.length;
      }
      if (points > CHART_LIMITS.points) return null;
      if (spec.markers !== undefined && !Array.isArray(spec.markers)) return null;
      return spec;
    }

    /** Parses a declared spec (`data-ah-chart`'s text); null when it is not a valid one. */
    function parseChartSpec(text) {
      if (typeof text !== 'string' || text.length === 0 || text.length > CHART_LIMITS.bytes) {
        return null;
      }
      try {
        return validateChartSpec(JSON.parse(text));
      } catch {
        return null;
      }
    }

    function niceStep(range, count) {
      const raw = range / Math.max(1, count);
      const power = 10 ** Math.floor(Math.log10(raw || 1));
      const unit = raw / power;
      return (unit >= 5 ? 10 : unit >= 2 ? 5 : unit >= 1 ? 2 : 1) * power;
    }

    function ticks(min, max, count) {
      if (!(max > min)) return [min];
      const step = niceStep(max - min, count);
      const start = Math.floor(min / step) * step;
      const end = Math.ceil(max / step) * step;
      const out = [];
      for (let v = start; v <= end + step / 2; v += step) out.push(Number(v.toPrecision(12)));
      return out;
    }

    /** A short label for a value: 1.2M, 34.5k, 0.25. */
    function formatValue(value) {
      if (typeof value !== 'number') return String(value);
      const abs = Math.abs(value);
      if (abs >= 1e6) return `${Number((value / 1e6).toPrecision(3))}M`;
      if (abs >= 1e4) return `${Number((value / 1e3).toPrecision(3))}k`;
      return String(Number(value.toPrecision(4)));
    }

    function node(doc, parent, name, attrs, text) {
      const el = doc.createElementNS(SVG_NS, name);
      for (const [key, value] of Object.entries(attrs)) {
        if (value !== undefined) el.setAttribute(key, String(value));
      }
      if (text !== undefined) el.textContent = String(text);
      parent.appendChild(el);
      return el;
    }

    /** A series' colour: its tone, a safe colour it names, else the palette's next. */
    function seriesColor(index, series) {
      if (series && TONES.includes(series.tone)) return `var(--ah-tone-${series.tone})`;
      if (series && typeof series.color === 'string' && SAFE_COLOR.test(series.color.trim())) {
        return series.color.trim();
      }
      return `var(--ah-chart-${(index % 6) + 1})`;
    }

    function titled(doc, el, text) {
      node(doc, el, 'title', {}, text);
      return el;
    }

    /**
     * Draws a validated spec into `el` (its content is replaced) as inline SVG,
     * with a legend when there are several series. Returns the SVG element.
     */
    function drawChart(el, spec, options = {}) {
      const doc = el.ownerDocument;
      const type = spec.type || 'line';
      const series = spec.series || [];
      const xs = spec.x || (series[0] ? series[0].values.map((_, i) => i) : []);
      const numericX = type !== 'bar' && xs.every(v => typeof v === 'number' && Number.isFinite(v));
      const width = Math.max(240, Math.round(options.width || el.clientWidth || spec.width || 640));
      const height = spec.height || Math.round(Math.min(320, Math.max(180, width * 0.42)));
      const L = 52;
      const R = 16;
      const T = 12;
      const B = spec.xLabel ? 44 : 30;
      const all = [];
      for (const s of series) for (const v of s.values) if (typeof v === 'number') all.push(v);
      let yMin = spec.yMin !== undefined ? spec.yMin : Math.min(...all, ...(type === 'bar' ? [0] : []));
      let yMax = spec.yMax !== undefined ? spec.yMax : Math.max(...all);
      if (!all.length) {
        yMin = 0;
        yMax = 1;
      }
      const yTicks = ticks(yMin, yMax, 4);
      yMin = Math.min(yMin, yTicks[0]);
      yMax = Math.max(yMax, yTicks[yTicks.length - 1]);
      const plotW = width - L - R;
      const plotH = height - T - B;
      const y = v => T + plotH - ((v - yMin) / (yMax - yMin || 1)) * plotH;
      const xMin = numericX ? Math.min(...xs) : 0;
      const xMax = numericX ? Math.max(...xs) : 0;
      const band = plotW / Math.max(1, xs.length);
      const x = (v, i) =>
        numericX ? L + ((v - xMin) / (xMax - xMin || 1)) * plotW : L + band * (i + 0.5);

      el.textContent = '';
      el.classList.add('ah-chart');
      const svg = node(doc, el, 'svg', {
        viewBox: `0 0 ${width} ${height}`,
        role: 'img',
        'aria-label': spec.title || [spec.yLabel, spec.xLabel].filter(Boolean).join(' by ') || 'chart',
        'font-family': 'inherit',
        'font-size': 11,
      });
      for (const t of yTicks) {
        node(doc, svg, 'line', {
          x1: L,
          x2: width - R,
          y1: y(t),
          y2: y(t),
          style: 'stroke: var(--ah-chart-grid)',
        });
        node(
          doc,
          svg,
          'text',
          { x: L - 6, y: y(t) + 4, 'text-anchor': 'end', style: 'fill: var(--ah-chart-axis)' },
          formatValue(t),
        );
      }
      const xTickValues = numericX ? ticks(xMin, xMax, Math.max(2, Math.floor(plotW / 80))) : xs;
      const every = numericX
        ? 1
        : Math.max(1, Math.ceil(xs.length / Math.max(1, Math.floor(plotW / 60))));
      xTickValues.forEach((v, i) => {
        if (numericX && (v < xMin || v > xMax)) return;
        if (!numericX && i % every) return;
        node(
          doc,
          svg,
          'text',
          {
            x: x(v, i),
            y: T + plotH + 16,
            'text-anchor': 'middle',
            style: 'fill: var(--ah-chart-axis)',
          },
          formatValue(v),
        );
      });
      node(doc, svg, 'line', {
        x1: L,
        x2: width - R,
        y1: T + plotH,
        y2: T + plotH,
        style: 'stroke: var(--ah-chart-axis)',
      });
      if (spec.xLabel) {
        node(
          doc,
          svg,
          'text',
          {
            x: L + plotW / 2,
            y: height - 4,
            'text-anchor': 'middle',
            style: 'fill: var(--ah-text-secondary)',
          },
          spec.xLabel,
        );
      }
      if (spec.yLabel) {
        node(
          doc,
          svg,
          'text',
          {
            x: 12,
            y: T + plotH / 2,
            'text-anchor': 'middle',
            transform: `rotate(-90 12 ${T + plotH / 2})`,
            style: 'fill: var(--ah-text-secondary)',
          },
          spec.yLabel,
        );
      }

      series.forEach((s, si) => {
        const stroke = seriesColor(si, s);
        const label = s.name ? `${s.name}: ` : '';
        if (type === 'bar') {
          const groupW = band * 0.72;
          const barW = groupW / Math.max(1, series.length);
          s.values.forEach((v, i) => {
            if (typeof v !== 'number') return;
            const base = y(Math.min(Math.max(0, yMin), yMax));
            const end = y(v);
            titled(
              doc,
              node(doc, svg, 'rect', {
                x: L + band * i + (band - groupW) / 2 + barW * si,
                y: Math.min(end, base),
                width: Math.max(1, barW - 2),
                height: Math.max(1, Math.abs(base - end)),
                rx: 2,
                style: `fill: ${stroke}`,
                'data-series': s.name,
              }),
              label + formatValue(v),
            );
          });
          return;
        }
        const points = [];
        s.values.forEach((v, i) => {
          if (typeof v === 'number') points.push([x(xs[i], i), y(v), v, xs[i]]);
        });
        if (type === 'line') {
          node(doc, svg, 'path', {
            d: points.map((p, i) => `${i ? 'L' : 'M'}${p[0].toFixed(1)} ${p[1].toFixed(1)}`).join(' '),
            fill: 'none',
            'stroke-width': 2.25,
            'stroke-linejoin': 'round',
            'stroke-dasharray': s.dashed ? '6 4' : undefined,
            style: `stroke: ${stroke}`,
            'data-series': s.name,
          });
        }
        if (type === 'scatter' || points.length <= 24) {
          for (const p of points) {
            titled(
              doc,
              node(doc, svg, 'circle', {
                cx: p[0].toFixed(1),
                cy: p[1].toFixed(1),
                r: type === 'scatter' ? 4 : 2.5,
                style: `fill: ${stroke}`,
                'data-series': s.name,
              }),
              `${label}${formatValue(p[3])}, ${formatValue(p[2])}`,
            );
          }
        }
      });

      for (const m of spec.markers || []) {
        if (!m || typeof m !== 'object') continue;
        const index = xs.indexOf(m.x);
        const mx = numericX ? x(m.x, 0) : x(m.x, index < 0 ? 0 : index);
        if (!Number.isFinite(mx)) continue;
        node(doc, svg, 'line', {
          x1: mx,
          x2: mx,
          y1: T,
          y2: T + plotH,
          'stroke-dasharray': '3 3',
          style: 'stroke: var(--ah-text-secondary)',
          'data-marker': String(m.x),
        });
        if (m.label) {
          node(
            doc,
            svg,
            'text',
            { x: mx + 4, y: T + 10, style: 'fill: var(--ah-text-secondary)' },
            m.label,
          );
        }
      }

      if (series.length > 1 || (series[0] && series[0].name && spec.legend !== false)) {
        const legend = doc.createElement('div');
        legend.className = 'ah-chart-legend';
        series.forEach((s, si) => {
          const item = doc.createElement('span');
          const swatch = doc.createElement('i');
          swatch.style.background = seriesColor(si, s);
          item.appendChild(swatch);
          item.appendChild(doc.createTextNode(s.name || `Series ${si + 1}`));
          legend.appendChild(item);
        });
        el.appendChild(legend);
      }
      return svg;
    }

    /**
     * Draws every `figure[data-ah-chart]` under `root` (the root included) into
     * a box before its figcaption, replacing an earlier drawing. Returns how many
     * were drawn; a figure whose spec is not valid is left untouched.
     */
    function drawDeclaredCharts(root) {
      const figures = [];
      if (root.matches && root.matches('figure[data-ah-chart]')) figures.push(root);
      if (root.querySelectorAll) figures.push(...root.querySelectorAll('figure[data-ah-chart]'));
      let drawn = 0;
      for (const figure of figures) {
        const spec = parseChartSpec(figure.getAttribute('data-ah-chart'));
        if (!spec) continue;
        const doc = figure.ownerDocument;
        let box = figure.querySelector(':scope > [data-ah-chart-box]');
        if (!box) {
          box = doc.createElement('div');
          box.setAttribute('data-ah-chart-box', '');
          figure.insertBefore(box, figure.querySelector(':scope > figcaption'));
        }
        drawChart(box, spec, { width: figure.clientWidth || undefined });
        drawn++;
      }
      return drawn;
    }
    return { CHART_LIMITS, validateChartSpec, parseChartSpec, formatValue, seriesColor, drawChart, drawDeclaredCharts };
  })();
  // @ah-chart-module:end

  var charts = [];

  /**
   * Draws `spec` into `el` as inline SVG in the kit's palette (the chart
   * module's spec: `{type: 'line'|'bar'|'scatter', x, series: [{name,
   * values, tone?, dashed?}], xLabel?, yLabel?, height?, yMin?, yMax?,
   * markers?: [{x, label?}]}`), then lets the frame follow the new height.
   */
  function draw(el, spec) {
    if (!spec || typeof spec !== 'object' || !Array.isArray(spec.series)) {
      throw new Error('AhFeedback.chart: the spec needs a series array');
    }
    var svg = AhChart.drawChart(el, spec);
    autoResize();
    return svg;
  }

  function chart(el, spec) {
    if (typeof el === 'string') el = document.querySelector(el);
    if (!el) throw new Error('AhFeedback.chart: no element');
    var entry = { el: el, spec: spec };
    charts.push(entry);
    draw(el, spec);
    return {
      element: el,
      update: function (next) {
        entry.spec = next;
        draw(el, next);
      },
    };
  }

  /** Redraws the page's charts at their boxes' widths: the scripted and the declared ones. */
  function redrawCharts() {
    charts.forEach(function (entry) {
      draw(entry.el, entry.spec);
    });
    if (AhChart.drawDeclaredCharts(document)) autoResize();
  }

  // --------------------------------------------------------------- API --

  window.AhFeedback = {
    protocol: protocol,
    version: version,
    kitVersion: kitVersion,
    taskId: taskId,
    feedbackId: feedbackId,
    /** The context of `ah.feedback.init` (theme, locale, …), or null before it. */
    context: function () {
      return context;
    },
    ready: function () {
      post('ah.feedback.ready');
    },
    /** With no argument, the page's own height (the kit does this by itself as the page changes). */
    resize: function (payload) {
      if (payload === undefined) {
        lastHeight = measuredHeight();
        post('ah.feedback.resize', { height: lastHeight });
        return;
      }
      post('ah.feedback.resize', payload || {});
    },
    submit: function (response, annotations) {
      var payload = { response: response };
      if (annotations !== undefined) payload.annotations = annotations;
      post('ah.feedback.submit', payload);
    },
    cancel: function () {
      post('ah.feedback.cancel');
    },
    log: function (level, message) {
      post('ah.feedback.log', { level: level || 'info', message: String(message || '') });
    },
    onInit: function (handler) {
      if (typeof handler !== 'function') return;
      initHandlers.push(handler);
      if (initialized) handler(context);
    },
    /**
     * Runs `handler({theme, themeId?, tokens?})` each time the parent's theme
     * changes while the form is open (`ah.feedback.theme`), after the kit has
     * applied it. The kit's own controls and charts need no handler.
     */
    onTheme: function (handler) {
      if (typeof handler === 'function') themeHandlers.push(handler);
    },
    /** The typed values of the named fields (what data-ah-submit sends). */
    values: values,
    /** The names of the required fields not filled yet. */
    missing: missing,
    chart: chart,
  };

  function start() {
    refreshSubmit();
    // <figure data-ah-chart='{…}'>: a chart with no script of the page's own.
    AhChart.drawDeclaredCharts(document);
    window.AhFeedback.ready();
    autoResize();
    if (typeof ResizeObserver === 'function') {
      var observer = new ResizeObserver(autoResize);
      observer.observe(document.documentElement);
      if (document.body) observer.observe(document.body);
    }
    window.addEventListener('load', autoResize);
    var width = window.innerWidth;
    window.addEventListener('resize', function () {
      if (window.innerWidth === width) return;
      width = window.innerWidth;
      redrawCharts();
    });
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
  var readyAttempts = 0;
  var readyTimer = window.setInterval(function () {
    if (initialized || readyAttempts >= 20) {
      window.clearInterval(readyTimer);
      return;
    }
    readyAttempts += 1;
    window.AhFeedback.ready();
  }, 250);
})();

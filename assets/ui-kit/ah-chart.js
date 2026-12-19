// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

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
export const CHART_LIMITS = Object.freeze({ bytes: 64 * 1024, series: 24, points: 5000 });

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
export function validateChartSpec(spec) {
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
export function parseChartSpec(text) {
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
export function formatValue(value) {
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
export function seriesColor(index, series) {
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
export function drawChart(el, spec, options = {}) {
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
export function drawDeclaredCharts(root) {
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

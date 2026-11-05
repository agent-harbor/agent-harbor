// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion panel's web rendering: one HTML fragment per frame, pushed with
 * the `outer` morph strategy into the box the WebUI's plugin panel container
 * gives the panel (`webui/app/src/components/plugins/LivePluginPanels.tsx`).
 *
 * One row per repository, in urgency order (promotion-status's order): phase,
 * agents ahead, dev ahead, stabilisation branch, pull request and its checks,
 * owning session. A chip per phase filters the rows. Links to the pull request
 * and the session carry `data-ah-action`, which the WebUI's mini-LiveView
 * runtime forwards to the plugin as a `contribution/event`, while the `href`
 * itself opens the page.
 *
 * Styling: the WebUI compiles its Tailwind classes from its own sources, so a
 * plugin cannot rely on a utility class existing. The fragment therefore
 * carries one `<style>` block, scoped under `.ahpm`, that uses only the
 * WebUI's design tokens (the `--surface-*`, `--text-*`, `--border-*`,
 * `--status-*` and `--brand-*` custom properties of `webui/app/src/app.css`,
 * which its light theme redefines) and Tailwind's theme scale variables
 * (`--spacing`, `--text-xs`, `--radius-*`, `--font-mono`). No colour or size is
 * written literally, so the panel follows both WebUI themes.
 *
 * Pure: `renderWeb(state)` returns a string and reads nothing else.
 */

import {
  FILTER_ACTION,
  toneOf,
  checksVerdict,
  formatAge,
  formatUtc,
  githubUrls,
  httpsUrl,
  phaseCounts,
  phaseKey,
  sessionHref,
  stabilisationAgeHours,
  visibleRows,
} from './panel-state.mjs';

/** @typedef {import('./panel-state.mjs').PanelState} PanelState */
/** @typedef {import('./panel-state.mjs').Row} Row */

/** The panel id, as in `ah-plugin.json`. */
export const PANEL_ID = 'promotions';

/** The `data-ah-action` prefixes the fragment emits (handled by `index.mjs`). */
export const ACTIONS = Object.freeze({
  /** `filter:<phase>` or `filter:all` (see `reduceEvent`) */
  filter: FILTER_ACTION,
  /** `open-pr:<repo>`: the pull request link was followed */
  openPr: 'open-pr',
  /** `open-session:<repo>`: the session link was followed */
  openSession: 'open-session',
});

const sp = (/** @type {number} */ n) => `calc(var(--spacing) * ${n})`;

/** Each tone as the WebUI token it is drawn in (see `PHASE_TONE`). */
const TONE_TOKEN = Object.freeze({
  error: 'var(--status-error)',
  attention: 'var(--status-active)',
  warning: 'var(--status-warning)',
  active: 'var(--brand-primary)',
  progress: 'var(--text-secondary)',
  success: 'var(--status-success)',
  plain: 'var(--text-primary)',
  quiet: 'var(--status-neutral)',
});

const STYLE = [
  `.ahpm{display:flex;flex-direction:column;gap:${sp(2)};padding:${sp(3)};border:thin solid var(--border-default);border-radius:var(--radius-lg);background:var(--surface-card);color:var(--text-primary);font-size:var(--text-xs);min-width:0;container-type:inline-size}`,
  `.ahpm-head{display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;gap:${sp(2)}}`,
  `.ahpm-head h3{margin:0;font-size:var(--text-sm);font-weight:600;color:var(--text-heading)}`,
  `.ahpm-muted{color:var(--text-muted)}`,
  `.ahpm-banner{margin:0;padding:${sp(1.5)} ${sp(2)};border:thin solid currentColor;border-radius:var(--radius-md);background:color-mix(in srgb,currentColor 10%,transparent)}`,
  `.ahpm-filter{display:flex;flex-wrap:wrap;gap:${sp(1)}}`,
  `.ahpm-chip{font:inherit;cursor:pointer;padding:${sp(0.5)} ${sp(2)};border:thin solid var(--border-default);border-radius:var(--radius-md);background:transparent;color:var(--text-secondary)}`,
  `.ahpm-chip:hover{background:var(--surface-hover)}`,
  `.ahpm-chip[aria-pressed="true"]{background:var(--surface-hover);border-color:var(--border-active);color:var(--text-heading)}`,
  `.ahpm-chip b{font-weight:600}`,
  `.ahpm-scroll{overflow:auto;max-height:${sp(120)}}`,
  `.ahpm-table{width:100%;border-collapse:collapse;white-space:nowrap}`,
  `.ahpm-table th{position:sticky;top:0;background:var(--surface-card);text-align:left;font-weight:600;color:var(--text-muted)}`,
  `.ahpm-table th,.ahpm-table td{padding:${sp(1)} ${sp(2)};border-bottom:thin solid var(--border-subtle);vertical-align:top}`,
  `.ahpm-num{text-align:right;font-variant-numeric:tabular-nums}`,
  `.ahpm-mono{font-family:var(--font-mono)}`,
  `.ahpm a{color:var(--brand-primary);text-decoration:none}`,
  `.ahpm a:hover{text-decoration:underline}`,
  `.ahpm-badge{display:inline-block;padding:0 ${sp(1.5)};border-radius:var(--radius-sm);background:color-mix(in srgb,currentColor 15%,transparent)}`,
  `.ahpm-await{font-weight:600}`,
  ...Object.entries(TONE_TOKEN).map(([tone, token]) => `.ahpm-tone-${tone}{color:${token}}`),
  // A box narrower than Tailwind's `md` breakpoint (48rem; a container query
  // cannot read the `--breakpoint-md` variable) cannot show eight columns
  // (the Analytics grid gives a panel a third of the screen on wide ones):
  // each repository becomes a wrapped line of labelled values, empty ones
  // left out.
  `@container (max-width: 48rem){` +
    `.ahpm-table thead{display:none}` +
    `.ahpm-table,.ahpm-table tbody{display:block}` +
    `.ahpm-table tr{display:flex;flex-wrap:wrap;align-items:baseline;column-gap:${sp(3)};row-gap:${sp(0.5)};padding:${sp(1.5)} 0;border-bottom:thin solid var(--border-subtle)}` +
    `.ahpm-table td{padding:0;border:0;white-space:normal}` +
    `.ahpm-table td.ahpm-none{display:none}` +
    `.ahpm-table td[data-label]::before{content:attr(data-label) " ";color:var(--text-muted)}` +
    `}`,
].join('');

/**
 * Escape text for HTML element content and quoted attribute values.
 *
 * @param {unknown} s
 * @returns {string}
 */
export function escapeHtml(s) {
  return String(s).replace(
    /[&<>"']/g,
    c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] ?? c,
  );
}

const DASH = '<span class="ahpm-muted">—</span>';

/**
 * A link that opens in a new tab and, when `action` is given, also tells the
 * plugin it was followed.
 *
 * @param {string} href
 * @param {string} text already-escaped content
 * @param {string | null} [action]
 * @param {string} [cls]
 */
function link(href, text, action = null, cls = '') {
  const external = /^https?:/.test(href) ? ' target="_blank" rel="noopener noreferrer"' : '';
  return (
    `<a href="${escapeHtml(href)}"${external}` +
    (action ? ` data-ah-action="${escapeHtml(action)}"` : '') +
    (cls ? ` class="${cls}"` : '') +
    `>${text}</a>`
  );
}

/** @param {Row} row */
function phaseCell(row) {
  const key = phaseKey(row);
  const title = row.errors?.length ? ` title="${escapeHtml(row.errors.join('; '))}"` : '';
  return `<span class="ahpm-badge ahpm-tone-${toneOf(key)}"${title}>${escapeHtml(key)}</span>`;
}

/** @param {Row} row */
function repoCell(row) {
  const urls = githubUrls(row.repo);
  const name = escapeHtml(row.repo);
  return urls ? link(urls.repo, name, null, 'ahpm-mono') : `<span class="ahpm-mono">${name}</span>`;
}

/** @param {number | undefined} n */
function countCell(n) {
  return typeof n === 'number' ? escapeHtml(n) : DASH;
}

/**
 * One table cell. `label` names the value where the compact layout drops the
 * column headers; a cell holding only the dash is left out of that layout.
 *
 * @param {string} content already-escaped content
 * @param {string} [label]
 * @param {string} [cls]
 */
function td(content, label = '', cls = '') {
  const classes = [cls, content === DASH ? 'ahpm-none' : ''].filter(Boolean).join(' ');
  return (
    `<td` +
    (classes ? ` class="${classes}"` : '') +
    (label ? ` data-label="${label}"` : '') +
    `>${content}</td>`
  );
}

/**
 * The stabilisation branch with its age; for `anomaly-several-open`, every
 * unlanded branch (that is the anomaly).
 *
 * @param {Row} row
 */
function branchCell(row) {
  if (row.phase === 'anomaly-several-open') {
    const open = (row.branches ?? []).filter(b => !b.landed);
    return open
      .map(
        b =>
          `<span class="ahpm-mono">${escapeHtml(b.name)}</span> <span class="ahpm-muted">${escapeHtml(formatAge(b.tipAgeHours))}</span>`,
      )
      .join('<br>');
  }
  if (!row.stabilisation) return DASH;
  const age = stabilisationAgeHours(row);
  return (
    `<span class="ahpm-mono">${escapeHtml(row.stabilisation)}</span>` +
    (age === null ? '' : ` <span class="ahpm-muted">${escapeHtml(formatAge(age))}</span>`)
  );
}

/** @param {Row} row */
function prCell(row) {
  const pr = row.pr;
  if (!pr) return DASH;
  const state = pr.state === 'OPEN' ? '' : ` <span class="ahpm-muted">${escapeHtml(String(pr.state).toLowerCase())}</span>`;
  const label = `#${escapeHtml(pr.number)}`;
  // Only an https address becomes a link (see `httpsUrl`).
  const href = httpsUrl(pr.url);
  return (href ? link(href, label, `${ACTIONS.openPr}:${row.repo}`) : label) + state;
}

/** @param {Row} row */
function checksCell(row) {
  if (!row.pr) return DASH;
  const v = checksVerdict(row.pr.checks);
  return `<span class="ahpm-tone-${v.tone}">${escapeHtml(v.label)}</span>`;
}

/**
 * The owning session: its window (a link to the session when the hub knows
 * it), its host, and whether it waits for input.
 *
 * @param {Row} row
 * @param {PanelState} state
 */
function sessionCell(row, state) {
  const s = row.session;
  if (!s) return `<span class="ahpm-muted" title="No session owns this repository">none</span>`;
  const host = s.host ? ` <span class="ahpm-muted">${escapeHtml(s.host)}</span>` : '';
  if (!s.id) {
    const why = state.hub === 'unreachable' ? 'hub unreachable' : 'not on hub';
    return `${escapeHtml(s.window)}${host} <span class="ahpm-muted">(${why})</span>`;
  }
  const awaiting = s.awaitingInput
    ? ` <span class="ahpm-badge ahpm-tone-error ahpm-await">awaiting input</span>`
    : '';
  const idle =
    typeof s.idleHours === 'number'
      ? ` <span class="ahpm-muted">idle ${escapeHtml(formatAge(s.idleHours))}</span>`
      : '';
  return link(sessionHref(s.id), escapeHtml(s.window), `${ACTIONS.openSession}:${row.repo}`) + host + awaiting + idle;
}

/**
 * @param {Row} row
 * @param {PanelState} state
 */
function rowHtml(row, state) {
  return (
    `<tr data-repo="${escapeHtml(row.repo)}" data-phase="${escapeHtml(phaseKey(row))}">` +
    td(phaseCell(row)) +
    td(repoCell(row)) +
    td(countCell(row.agentsAhead), 'ahead', 'ahpm-num') +
    td(countCell(row.devAhead), 'dev ahead', 'ahpm-num') +
    td(branchCell(row), 'branch') +
    td(prCell(row), 'PR') +
    td(checksCell(row), 'checks') +
    td(sessionCell(row, state), 'session') +
    `</tr>`
  );
}

/** @param {PanelState} state */
function filterHtml(state) {
  const counts = phaseCounts(state.rows);
  // Keep a selected phase that no row holds any more, so it can be cleared.
  if (state.filter !== null && !counts.some(c => c.key === state.filter)) {
    counts.push({ key: state.filter, count: 0 });
  }
  if (counts.length === 0) return '';
  const chip = (/** @type {string} */ key, /** @type {string} */ label, /** @type {number} */ n, /** @type {boolean} */ on) =>
    `<button type="button" class="ahpm-chip" data-ah-action="${ACTIONS.filter}:${escapeHtml(key)}" aria-pressed="${on}">` +
    `${label} <b>${escapeHtml(n)}</b></button>`;
  return (
    `<nav class="ahpm-filter" aria-label="Filter by phase">` +
    chip('all', 'all', state.rows.length, state.filter === null) +
    counts
      .map(c => chip(c.key, `<span class="ahpm-tone-${toneOf(c.key)}">${escapeHtml(c.key)}</span>`, c.count, state.filter === c.key))
      .join('') +
    `</nav>`
  );
}

/** @param {PanelState} state */
function bannersHtml(state) {
  const out = [];
  if (state.status === 'loading') {
    out.push(
      `<p class="ahpm-banner ahpm-tone-active" role="status">${escapeHtml(state.message ?? 'Reading GitHub and the hub…')}</p>`,
    );
  } else if (state.status === 'forge-error') {
    out.push(
      `<p class="ahpm-banner ahpm-tone-error" role="alert">${escapeHtml(state.message ?? 'Reading GitHub failed.')}</p>`,
    );
  } else if (state.message) {
    out.push(`<p class="ahpm-banner ahpm-tone-quiet" role="status">${escapeHtml(state.message)}</p>`);
  }
  if (state.hub === 'unreachable') {
    const name = state.hubName ? ` (${escapeHtml(state.hubName)})` : '';
    out.push(
      `<p class="ahpm-banner ahpm-tone-warning" role="status">The hub${name} is unreachable: owning sessions are unknown.</p>`,
    );
  }
  return out.join('');
}

/** @param {PanelState} state */
function metaHtml(state) {
  const parts = [`${escapeHtml(state.rows.length)} repositories`];
  if (state.hubName) parts.push(`hub ${escapeHtml(state.hubName)}`);
  const at = formatUtc(state.refreshedAt);
  parts.push(
    at
      ? `refreshed <time datetime="${escapeHtml(state.refreshedAt)}">${escapeHtml(at)}</time>`
      : 'not refreshed yet',
  );
  return `<span class="ahpm-muted">${parts.join(' · ')}</span>`;
}

/** @param {PanelState} state */
function bodyHtml(state) {
  const rows = visibleRows(state);
  if (rows.length === 0) {
    if (state.status !== 'ready' || state.message) return '';
    const text =
      state.filter !== null
        ? `No repository is in phase ${escapeHtml(state.filter)}.`
        : 'No repositories to show.';
    return `<p class="ahpm-muted">${text}</p>`;
  }
  const head = [
    ['Phase', ''],
    ['Repository', ''],
    ['Agents ahead', ' class="ahpm-num" title="Commits agents has and dev lacks"'],
    ['Dev ahead', ' class="ahpm-num" title="Commits dev has and agents lacks"'],
    ['Stabilisation branch', ''],
    ['PR', ''],
    ['Checks', ''],
    ['Session', ''],
  ]
    .map(([label, attrs]) => `<th scope="col"${attrs}>${label}</th>`)
    .join('');
  const shown =
    state.filter !== null
      ? `<p class="ahpm-muted">Showing ${escapeHtml(rows.length)} of ${escapeHtml(state.rows.length)} (${escapeHtml(state.filter)}).</p>`
      : '';
  return (
    `<div class="ahpm-scroll"><table class="ahpm-table"><thead><tr>${head}</tr></thead>` +
    `<tbody>${rows.map(r => rowHtml(r, state)).join('')}</tbody></table></div>` +
    shown
  );
}

/**
 * The panel's web frame for a state.
 *
 * @param {PanelState} state
 * @returns {string} one `<section>` element (the `outer` morph strategy's single root)
 */
export function renderWeb(state) {
  return (
    `<section class="ahpm" data-ah-panel="${PANEL_ID}" data-ah-status="${escapeHtml(state.status)}">` +
    `<style>${STYLE}</style>` +
    `<header class="ahpm-head"><h3>Promotions</h3>${metaHtml(state)}</header>` +
    bannersHtml(state) +
    filterHtml(state) +
    bodyHtml(state) +
    `</section>`
  );
}

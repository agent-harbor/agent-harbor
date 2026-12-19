// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion panel's web rendering: one HTML fragment per frame, pushed with
 * the `outer` morph strategy into the box the WebUI's plugin panel container
 * gives the panel (`webui/app/src/components/plugins/LivePluginPanels.tsx`).
 *
 * Every repository in urgency order (promotion-status's order) with its phase,
 * agents ahead, dev ahead, stabilisation branch, pull request and its checks,
 * and owning session; a summary (how many need someone, the phase
 * distribution); phase tabs that filter; the last refresh. Links to the pull
 * request and the session carry `data-ah-action`, which the WebUI's
 * mini-LiveView runtime forwards to the plugin as a `contribution/event`,
 * while the `href` itself opens the page.
 *
 * The body is a table of aligned columns with quiet phase chips, made for a
 * full-width placement (PMON-P1 round 2, the operator's direction A). In a
 * narrower box it stays readable by itself: the header, summary and tabs
 * wrap, the session column wraps before the table grows, and what still does
 * not fit scrolls sideways inside the panel with the repository column pinned
 * (narrowed to a truncated name below the WebUI's `md` width), so the page
 * itself never overflows.
 *
 * Styling: the fragment is built on the Extension Page Kit
 * (specs/Design-System/UI-Kit.md § The Extension Page Kit): its root carries
 * `ah-kit`, so the WebUI's kit stylesheets and token bridge apply inside it,
 * and every control is a kit class (`ah-panel`, `ah-chip`, `ah-stacked-bar`,
 * `ah-table`, `ah-badge`, `ah-callout`, `ah-dot`), so the panel follows every
 * theme, live. The tones are the kit's nine states (`toneOf`). One small
 * `<style>` block, scoped under `.ahpm`, holds only the layout the kit lacks
 * and reads `--ah-*` tokens only (see `STYLE`).
 *
 * Pure: `renderWeb(state)` returns a string and reads nothing else.
 */

import {
  FILTER_ACTION,
  awaitsInput,
  toneOf,
  checksVerdict,
  formatAge,
  formatUtc,
  githubUrls,
  hintOf,
  httpsUrl,
  needsSomeone,
  phaseCounts,
  phaseKey,
  sessionHref,
  stabilisationAgeHours,
  visibleRows,
} from './panel-state.mjs';
import { BRANCH_PREFIX } from './phases.mjs';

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

// ---- style ---------------------------------------------------------------------

/**
 * The panel's own rules: only the layout the kit lacks (specs/Design-System/UI-Kit.md
 * § The Extension Page Kit: "A plugin's own `<style>` block remains allowed
 * for what the kit lacks; it should read `--ah-*` tokens only"). Every
 * control, surface, colour and type size is the kit's: the panel is an
 * `ah-panel`, the filters `ah-chip`s in an `ah-toolbar`, the phase bar an
 * `ah-stacked-bar`, the table an `ah-table` in an `ah-scroll-x` box, the
 * status words `ah-badge`s and `ah-callout`s with an `ah-dot`. What stays:
 * the inline headline figure, the dot before a phase name, the table's
 * scroll box and column widths, and the narrow-box layout. Lengths are
 * literal (a plugin reads no WebUI spacing token); colours are `--ah-*` only.
 */
const STYLE = [
  // The headline figure, a sentence ("12 need someone of 83 repositories")
  // whose number is drawn as the kit draws a headline figure (`ah-kpi-strip`).
  `.ahpm-figure{display:flex;flex-wrap:wrap;align-items:baseline;gap:8px;color:var(--ah-text-secondary)}`,
  `.ahpm-figure b{color:var(--ah-heading);font-size:var(--ah-text-2xl);font-weight:700;line-height:1.2;font-variant-numeric:tabular-nums}`,
  `.ahpm-second{color:var(--ah-text-secondary)}`,
  // A dot before a word: the phase in a cell, the dot in a callout.
  `.ahpm-phase>.ah-dot{margin-right:6px}`,
  `.ahpm-banner{display:flex;align-items:center;gap:6px}`,
  // The repository name reads as a name, not a link, until hovered.
  `.ahpm-repo{color:var(--ah-text);text-decoration:none}`,
  `.ahpm-repo:hover{color:var(--ah-brand);text-decoration:underline}`,
  // The awaiting-input marker leading the pinned repository name.
  `.ahpm-lead{margin-right:6px}`,
  // The table scrolls inside the panel both ways (a long campaign, a narrow
  // box); the frame around it holds the narrow box's scroll cue (below).
  `.ahpm-scrollbox{position:relative;min-width:0}`,
  `.ahpm-scroll{overflow:auto;max-height:640px}`,
  `.ahpm table{white-space:nowrap}`,
  // A dense table, as the Analytics tiles draw theirs (the kit has no dense
  // variant): the kit's small type and 8 px cells, the outer columns flush
  // with the panel's content edge, so nine columns fit a full-width row.
  `.ahpm table{font-size:var(--ah-text-xs)}`,
  `.ahpm th,.ahpm td{padding:6px 8px}`,
  `.ahpm th:first-child,.ahpm td:first-child{padding-left:0}`,
  `.ahpm th:last-child,.ahpm td:last-child{padding-right:0}`,
  // The session column wraps a badge and the idle time under the window, but
  // keeps a window and its hub note on one line (below 48rem the note wraps
  // too). A window name breaks only before its `@session`.
  `.ahpm td:last-child{white-space:normal;min-width:304px}`,
  `.ahpm-pair{white-space:nowrap}`,
  `.ahpm-win>span{white-space:nowrap}`,
  // A panel narrower than the WebUI's `md` breakpoint (48rem; a container
  // query cannot read a custom property): the pinned repository column
  // narrows to a truncated name (the full name is its title) with an edge the
  // other columns scroll under; the awaiting-input marker shrinks to its dot
  // (labelled), so the name keeps the cell; the session column drops its
  // width so that a whole session fits beside the pinned column; and the
  // scroll box's right edge fades into the panel to say that more columns
  // follow, fading out at the scroll end where the browser has scroll-driven
  // animations (CSS only: the frame runs no script). The fade-out sits in an
  // `@supports` guard: a browser without them (Firefox) would otherwise apply
  // the animation's fill at 0s, opacity 0, and hide the cue for good.
  // Container queries: https://www.w3.org/TR/css-contain-3/#container-queries;
  // scroll timelines and `timeline-scope`: https://www.w3.org/TR/scroll-animations-1/.
  `@container ah-panel (max-width: 48rem){` +
    `.ahpm table th:first-child,.ahpm table td:first-child{border-right:1px solid var(--ah-border-quiet)}` +
    `.ahpm table td:first-child{max-width:128px;overflow:hidden;text-overflow:ellipsis}` +
    `.ahpm-lead{gap:0;padding:0;background:transparent}` +
    `.ahpm-lead>.ahpm-word{display:none}` +
    `.ahpm td:last-child{min-width:168px}` +
    `.ahpm-pair{white-space:normal}` +
    `.ahpm-scroll{scroll-timeline:--ahpm-x x}` +
    `.ahpm-scrollbox{timeline-scope:--ahpm-x}` +
    `.ahpm-scrollbox::after{content:"";position:absolute;top:0;right:0;bottom:0;width:32px;pointer-events:none;background:linear-gradient(to right,transparent,var(--ah-page))}` +
    `@supports (animation-timeline: --ahpm-x){.ahpm-scrollbox::after{animation:ahpm-cue linear both;animation-timeline:--ahpm-x}}` +
    `}`,
  // The scroll cue's fade-out over the last tenth of the sideways scroll.
  `@keyframes ahpm-cue{0%,90%{opacity:1}100%{opacity:0}}`,
].join('');

// ---- shared cells ---------------------------------------------------------------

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

const DASH = '<span class="ah-muted">—</span>';

/** The Session cell while owning sessions are not read (`sessionsKnown: false`). */
const SESSION_UNKNOWN = '<span class="ah-muted" title="Owning sessions are not read yet">—</span>';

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

/** @param {string} key */
function dot(key) {
  return `<span class="ah-dot ah-tone-${toneOf(key)}" aria-hidden="true"></span>`;
}

/**
 * The quiet phase chip: a dot in the phase's tone and its name; a row whose
 * read failed carries the errors as its title.
 *
 * @param {Row} row
 */
function phaseChip(row) {
  const key = phaseKey(row);
  const title = row.errors?.length ? row.errors.join('; ') : hintOf(key);
  return `<span class="ahpm-phase ah-mono ahpm-second" title="${escapeHtml(title)}">${dot(key)}${escapeHtml(key)}</span>`;
}

/** The repository name, linked to GitHub when the spec parses. @param {Row} row */
function repoLink(row) {
  const urls = githubUrls(row.repo);
  const name = escapeHtml(row.repo);
  return urls ? link(urls.repo, name, null, 'ahpm-repo') : name;
}

/** @param {number | undefined} n */
function count(n) {
  if (typeof n !== 'number') return DASH;
  return n === 0 ? `<span class="ah-muted">0</span>` : escapeHtml(n);
}

/**
 * The stabilisation branches a row shows: its own, or for
 * `anomaly-several-open` every unlanded one (that is the anomaly).
 *
 * @param {Row} row
 * @returns {{ name: string, age: number | null }[]}
 */
function branchesOf(row) {
  if (row.phase === 'anomaly-several-open') {
    return (row.branches ?? []).filter(b => !b.landed).map(b => ({ name: b.name, age: b.tipAgeHours }));
  }
  return row.stabilisation ? [{ name: row.stabilisation, age: stabilisationAgeHours(row) }] : [];
}

/**
 * A stabilisation branch name without the prefix every one shares (the full
 * name stays the title), for the table's narrow column.
 *
 * @param {string} name
 */
function branchShort(name) {
  const short = name.startsWith(BRANCH_PREFIX) ? name.slice(BRANCH_PREFIX.length) : name;
  return `<span title="${escapeHtml(name)}">${escapeHtml(short)}</span>`;
}

/** @param {number | null} age */
function ageText(age) {
  return age === null ? '' : escapeHtml(formatAge(age));
}

/** The pull request number, a link only when its address is https. @param {Row} row */
function prLink(row) {
  const pr = row.pr;
  if (!pr) return '';
  const label = `#${escapeHtml(pr.number)}`;
  // Only an https address becomes a link (see `httpsUrl`).
  const href = httpsUrl(pr.url);
  const state = pr.state === 'OPEN' ? '' : ` <span class="ah-muted">${escapeHtml(String(pr.state).toLowerCase())}</span>`;
  return (href ? link(href, label, `${ACTIONS.openPr}:${row.repo}`) : label) + state;
}

const CHECK_GLYPH = Object.freeze({ success: '✓', error: '✗', active: '●', neutral: '—' });

/** The checks verdict as glyph and word. @param {Row} row */
function checks(row) {
  if (!row.pr) return '';
  const v = checksVerdict(row.pr.checks);
  const glyph = CHECK_GLYPH[/** @type {keyof typeof CHECK_GLYPH} */ (v.tone)] ?? '';
  const label = escapeHtml(v.label);
  // A kit badge: the word on its tone's tint. The glyph repeats the word:
  // assistive technology reads the word only.
  return `<span class="ah-badge ah-tone-${v.tone}"><span aria-hidden="true">${glyph}</span>${label}</span>`;
}

/**
 * A session's window name, breakable only before its `@session` part (a
 * narrow box wraps it there rather than at a hyphen).
 *
 * @param {string} name
 */
function windowName(name) {
  const n = String(name);
  const at = n.lastIndexOf('@');
  const parts = at > 0 ? [n.slice(0, at), n.slice(at)] : [n];
  return `<span class="ahpm-win">${parts.map(p => `<span>${escapeHtml(p)}</span>`).join('<wbr>')}</span>`;
}

/**
 * The owning session: its window (a link to the session when the hub knows
 * it; the host it runs on as the title, to keep the column narrow), and
 * whether it waits for input.
 *
 * @param {Row} row
 * @param {PanelState} state
 */
function session(row, state) {
  // Owning sessions not read at all (the live panel until PMON-M3): unknown,
  // not "no session".
  if (state.sessionsKnown === false) return SESSION_UNKNOWN;
  const s = row.session;
  if (!s) return `<span class="ah-muted" title="No session owns this repository">no session</span>`;
  const onHost = s.host ? ` title="on ${escapeHtml(s.host)}"` : '';
  if (!s.id) {
    // With the hub unreachable the banner says so once for every row; a
    // per-row note would repeat it and push the cell onto a second line.
    if (state.hub === 'unreachable') {
      const title = `${s.host ? `on ${s.host}; ` : ''}hub unreachable, session state unknown`;
      return `<span class="ahpm-second" title="${escapeHtml(title)}">${windowName(s.window)}</span>`;
    }
    // The window and its note stay on one line (below 48rem the note wraps
    // under the window).
    return (
      `<span class="ahpm-pair"><span class="ahpm-second"${onHost}>${windowName(s.window)}</span> ` +
      `<span class="ahpm-second ah-nowrap">(not on hub)</span></span>`
    );
  }
  const awaiting = s.awaitingInput
    ? ` <span class="ah-badge ah-tone-waiting"><span class="ah-dot" aria-hidden="true"></span>awaiting input</span>`
    : '';
  const idle =
    typeof s.idleHours === 'number'
      ? ` <span class="ahpm-second ah-nowrap">idle ${escapeHtml(formatAge(s.idleHours))}</span>`
      : '';
  return (
    `<span${onHost}>${link(sessionHref(s.id), windowName(s.window), `${ACTIONS.openSession}:${row.repo}`)}</span>` +
    awaiting +
    idle
  );
}

/**
 * The marker leading the pinned repository name of a row whose session awaits
 * input, so it shows in the first screen at every width (the session column
 * is off-screen in a narrow box). Placed before the name, which the narrow
 * box truncates; there (below 48rem) only its dot shows, so the name keeps
 * the cell. Labelled as an image, so the word is not read twice.
 */
const AWAITING_MARK =
  `<span class="ah-badge ah-tone-waiting ahpm-lead" role="img" aria-label="Awaiting input" title="Its session awaits input">` +
  `<span class="ah-dot" aria-hidden="true"></span><span class="ahpm-word">input</span></span>`;

/** The attributes every repository element carries. @param {Row} row */
function repoAttrs(row) {
  return `data-repo="${escapeHtml(row.repo)}" data-phase="${escapeHtml(phaseKey(row))}"`;
}

// ---- table ---------------------------------------------------------------------

/**
 * @param {Row[]} rows
 * @param {PanelState} state
 */
function tableHtml(rows, state) {
  const head = [
    ['Repository', ''],
    ['Phase', ''],
    ['Ahead', ' class="num" title="Commits agents has and dev lacks"'],
    ['Dev', ' class="num" title="Commits dev has and agents lacks"'],
    ['Stabilisation branch', ''],
    ['Age', ' class="num"'],
    ['PR', ''],
    ['Checks', ''],
    ['Session', ''],
  ]
    .map(([label, attrs]) => `<th scope="col"${attrs}>${label}</th>`)
    .join('');
  const row = (/** @type {Row} */ r) => {
    const bs = branchesOf(r);
    return (
      `<tr ${repoAttrs(r)}>` +
      `<td class="ah-mono" title="${escapeHtml(r.repo)}${awaitsInput(r) ? ': its session awaits input' : ''}">` +
      `${awaitsInput(r) ? AWAITING_MARK : ''}${repoLink(r)}</td>` +
      `<td>${phaseChip(r)}</td>` +
      `<td class="num">${count(r.agentsAhead)}</td>` +
      `<td class="num">${count(r.devAhead)}</td>` +
      `<td class="ah-mono ahpm-second">${bs.length ? bs.map(b => branchShort(b.name)).join('<br>') : DASH}</td>` +
      `<td class="num ahpm-second">${bs.map(b => ageText(b.age)).join('<br>')}</td>` +
      `<td class="ah-mono">${prLink(r) || DASH}</td>` +
      `<td>${checks(r) || DASH}</td>` +
      `<td>${session(r, state)}</td>` +
      `</tr>`
    );
  };
  return (
    `<div class="ahpm-scrollbox"><div class="ah-scroll-x ahpm-scroll"><table class="ah-table"><thead><tr>${head}</tr></thead>` +
    `<tbody>${rows.map(row).join('')}</tbody></table></div></div>`
  );
}

// ---- frame -----------------------------------------------------------------------

/**
 * How many need someone, and the phase distribution as a segmented bar.
 *
 * @param {PanelState} state
 */
function summaryHtml(state) {
  const counts = phaseCounts(state.rows);
  if (counts.length === 0) return '';
  const need = needsSomeone(state.rows);
  const waitingRows = state.rows.filter(awaitsInput);
  const awaiting = waitingRows.length;
  // One session often owns many repositories (a window per group of them).
  const sessions = new Set(waitingRows.map(r => r.session?.id ?? r.session?.window)).size;
  const bySessions = `${sessions} ${sessions === 1 ? 'session' : 'sessions'}`;
  const label = counts.map(c => `${c.key} ${c.count}`).join(', ');
  return (
    `<div class="ah-stack">` +
    `<p class="ahpm-figure"><b>${escapeHtml(need)}</b><span>need someone</span>` +
    `<span class="ahpm-second">of ${escapeHtml(state.rows.length)} repositories</span></p>` +
    (awaiting > 0
      ? `<p class="ahpm-awaiting"><span class="ah-badge ah-tone-waiting" title="Repositories whose owning session awaits input, marked in the Repository column">` +
        `<span class="ah-dot" aria-hidden="true"></span>${escapeHtml(awaiting)} awaiting input (${escapeHtml(bySessions)})</span></p>`
      : '') +
    `<div class="ah-stacked-bar" role="img" aria-label="${escapeHtml(`By phase: ${label}`)}">` +
    counts
      .map(
        c =>
          `<span class="ah-tone-${toneOf(c.key)}" style="flex-grow:${escapeHtml(c.count)}" title="${escapeHtml(`${c.key} ${c.count}`)}"></span>`,
      )
      .join('') +
    `</div></div>`
  );
}

/**
 * @param {PanelState} state
 */
function filterHtml(state) {
  const counts = phaseCounts(state.rows);
  // Keep a selected phase that no row holds any more, so it can be cleared.
  if (state.filter !== null && !counts.some(c => c.key === state.filter)) {
    counts.push({ key: state.filter, count: 0 });
  }
  if (counts.length === 0) return '';
  const chip = (
    /** @type {string} */ key,
    /** @type {string} */ label,
    /** @type {string} */ title,
    /** @type {number} */ n,
    /** @type {boolean} */ on,
  ) =>
    `<button type="button" class="ah-chip" data-ah-action="${ACTIONS.filter}:${escapeHtml(key)}" aria-pressed="${on}"` +
    (title ? ` title="${escapeHtml(title)}"` : '') +
    `>${label} <span class="ah-muted">${escapeHtml(n)}</span></button>`;
  return (
    `<nav class="ah-toolbar" aria-label="Filter by phase">` +
    chip('all', 'all', '', state.rows.length, state.filter === null) +
    counts
      .map(c =>
        chip(c.key, `${dot(c.key)}${escapeHtml(c.key)}`, `${c.key}: ${hintOf(c.key)}`, c.count, state.filter === c.key),
      )
      .join('') +
    `</nav>`
  );
}

/**
 * @param {string} tone
 * @param {string} role
 * @param {string} text already-escaped content
 */
function banner(tone, role, text) {
  return `<p class="ah-callout ah-tone-${tone} ahpm-banner" role="${role}"><span class="ah-dot" aria-hidden="true"></span>${text}</p>`;
}

/** @param {PanelState} state */
function bannersHtml(state) {
  const out = [];
  if (state.status === 'loading') {
    out.push(banner('active', 'status', escapeHtml(state.message ?? 'Reading GitHub and the hub…')));
  } else if (state.status === 'forge-error') {
    out.push(banner('error', 'alert', escapeHtml(state.message ?? 'Reading GitHub failed.')));
  } else if (state.message) {
    out.push(banner('neutral', 'status', escapeHtml(state.message)));
  }
  if (state.hub === 'unreachable') {
    const name = state.hubName ? ` (${escapeHtml(state.hubName)})` : '';
    out.push(banner('warning', 'status', `The hub${name} is unreachable: owning sessions are unknown.`));
  }
  return out.join('');
}

/** @param {PanelState} state */
function metaHtml(state) {
  /** @type {string[]} */
  const parts = [];
  if (state.hubName) parts.push(`hub ${escapeHtml(state.hubName)}`);
  const at = formatUtc(state.refreshedAt);
  parts.push(
    at
      ? `<span class="ah-nowrap">refreshed <time datetime="${escapeHtml(state.refreshedAt)}">${escapeHtml(at)}</time></span>`
      : 'not refreshed yet',
  );
  // The live panel's next read (it polls at the refresh-interval option).
  const next = formatUtc(state.nextRefreshAt);
  if (next) {
    parts.push(
      `<span class="ah-nowrap" data-ah-next-refresh>next <time datetime="${escapeHtml(state.nextRefreshAt)}">${escapeHtml(next.slice(11))}</time></span>`,
    );
  }
  return `<span class="ah-panel-meta">${parts.join(' · ')}</span>`;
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
    return `<p class="ah-empty">${text}</p>`;
  }
  const shown =
    state.filter !== null
      ? `<p class="ah-muted">Showing ${escapeHtml(rows.length)} of ${escapeHtml(state.rows.length)} (${escapeHtml(state.filter)}).</p>`
      : '';
  return tableHtml(rows, state) + shown;
}

/**
 * The panel's web frame for a state.
 *
 * @param {PanelState} state
 * @returns {string} one `<section>` element (the `outer` morph strategy's single root)
 */
export function renderWeb(state) {
  return (
    `<section class="ah-kit ah-panel ahpm" data-ah-panel="${PANEL_ID}" data-ah-status="${escapeHtml(state.status)}">` +
    `<style>${STYLE}</style>` +
    `<header class="ah-panel-head"><h3>Promotions</h3>${metaHtml(state)}</header>` +
    bannersHtml(state) +
    summaryHtml(state) +
    filterHtml(state) +
    bodyHtml(state) +
    `</section>`
  );
}

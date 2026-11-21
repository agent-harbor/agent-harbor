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
 * Styling: the WebUI compiles its Tailwind classes from its own sources, so a
 * plugin cannot rely on a utility class existing. The fragment therefore
 * carries one `<style>` block, scoped under `.ahpm`, that reproduces the
 * WebUI's Analytics tile, task feed card and Task Details list styles through
 * the same tokens those components use: the semantic `--surface-*`,
 * `--text-*`, `--border-*`, `--status-*` and `--brand-*` custom properties of
 * `webui/app/src/app.css` (which its light theme redefines) and Tailwind's
 * theme variables (`--spacing`, `--text-xs`/`-sm`/`-2xl`, `--radius-*`,
 * `--font-jetbrains-mono`, `--font-weight-*`). A tinted fill is a token
 * mixed with transparency, as Tailwind's `/10` opacity modifier compiles.
 * No colour, size or font is written literally, so the panel follows both
 * WebUI themes.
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

const sp = (/** @type {number} */ n) => `calc(var(--spacing) * ${n})`;
/** A token at a share of its strength, as Tailwind compiles `bg-<token>/<pct>`. */
const tint = (/** @type {string} */ token, /** @type {number} */ pct) =>
  `color-mix(in oklab, ${token} ${pct}%, transparent)`;
const MONO = 'var(--font-jetbrains-mono)';
/** Text in its parent's status tone, mixed with the primary text for contrast. */
const INK = 'color-mix(in oklab, currentColor 60%, var(--text-primary))';

/** Each tone as the WebUI token it is drawn in (see `PHASE_TONE`). */
const TONE_TOKEN = Object.freeze({
  error: 'var(--status-error)',
  attention: 'var(--status-active)',
  warning: 'var(--status-warning)',
  active: 'var(--brand-primary)',
  progress: 'var(--text-secondary)',
  success: 'var(--status-success)',
  plain: 'var(--text-muted)',
  quiet: 'var(--status-neutral)',
});

/** The panel's rules: the tile, header, summary, tabs, banners, table. */
const STYLE = [
  // The Analytics tile: rounded-xl border-bdr-subtle bg-surface-card p-4.
  `.ahpm{display:flex;flex-direction:column;gap:${sp(3)};padding:${sp(4)};border:thin solid var(--border-subtle);border-radius:var(--radius-xl);background:var(--surface-card);color:var(--text-primary);font-size:var(--text-xs);line-height:var(--text-xs--line-height);min-width:0;container-type:inline-size}`,
  `.ahpm-head{display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;column-gap:${sp(3)};row-gap:${sp(1)}}`,
  // The tile heading: text-sm font-semibold text-heading.
  `.ahpm-head h3{margin:0;font-size:var(--text-sm);line-height:var(--text-sm--line-height);font-weight:var(--font-weight-semibold);color:var(--text-heading)}`,
  `.ahpm-muted{color:var(--text-muted)}`,
  `.ahpm-second{color:var(--text-secondary)}`,
  `.ahpm-mono{font-family:${MONO}}`,
  `.ahpm-num{text-align:right;font-family:${MONO};font-variant-numeric:tabular-nums}`,
  // The summary: the tile's figure (text-2xl font-bold) and a segmented bar
  // like the task card's milestone segments (h-1.5 rounded-full; the tone at
  // 80 % rather than its 60 %, which read as olive on the dark card;
  // the radius is half the height, which is what rounded-full draws).
  `.ahpm-summary{display:flex;flex-direction:column;gap:${sp(2)}}`,
  `.ahpm-figure{margin:0;display:flex;flex-wrap:wrap;align-items:baseline;gap:${sp(2)};color:var(--text-secondary)}`,
  `.ahpm-figure b{font-size:var(--text-2xl);line-height:var(--text-2xl--line-height);font-weight:var(--font-weight-bold);color:var(--text-heading)}`,
  // The repositories whose session awaits input, a pill under the figure.
  `.ahpm-awaiting{margin:0;display:flex}`,
  `.ahpm-bar{display:flex;gap:${sp(0.5)};height:${sp(1.5)}}`,
  `.ahpm-bar span{flex-basis:0;min-width:${sp(1)};border-radius:${sp(0.75)};background:${tint('currentColor', 80)}}`,
  // Phase tabs: the Analytics scope tabs (rounded-lg px-3 py-1 font-mono
  // text-xs; selected bg-surface-hover text-heading, else text-secondary).
  `.ahpm-filter{display:flex;flex-wrap:wrap;gap:${sp(1)}}`,
  `.ahpm-chip{display:inline-flex;align-items:center;gap:${sp(1.5)};padding:${sp(1)} ${sp(2)};border:thin solid transparent;border-radius:var(--radius-lg);background:transparent;color:var(--text-secondary);font-family:${MONO};font-size:var(--text-xs);line-height:var(--text-xs--line-height);cursor:pointer}`,
  // Hover: the primary text at 5 %, as the row hover (the light theme's
  // --surface-hover equals its card, so a surface tint was invisible there).
  `.ahpm-chip:hover{background:${tint('var(--text-primary)', 5)}}`,
  `.ahpm-chip:focus-visible,.ahpm a:focus-visible{outline:${sp(0.5)} solid var(--border-active);outline-offset:0}`,
  `.ahpm-chip[aria-pressed="true"]{background:var(--brand-light);border-color:var(--border-active);color:var(--text-heading)}`,
  `.ahpm-chip b{font-weight:var(--font-weight-normal);color:var(--text-muted)}`,
  // A status dot (the task card's w-1.5 h-1.5 rounded-full in a tone).
  `.ahpm-dot{display:inline-block;flex:none;width:${sp(1.5)};height:${sp(1.5)};border-radius:50%;background:currentColor;vertical-align:middle}`,
  // The quiet phase chip: a dot in the phase's tone, the name in secondary text.
  `.ahpm-phase{font-family:${MONO};color:var(--text-secondary)}`,
  `.ahpm-phase>.ahpm-dot{margin-right:${sp(1.5)}}`,
  // A pill (the task card's status pill: rounded border px-1.5 font-medium,
  // tone text on a 10 % fill with a 20 % border).
  `.ahpm-pill{display:inline-flex;align-items:center;gap:${sp(1)};padding:0 ${sp(1.5)};border:thin solid ${tint('currentColor', 20)};border-radius:var(--radius-sm);background:${tint('currentColor', 10)};font-weight:var(--font-weight-medium)}`,
  // A banner (the task card's "Needs input" strip: rounded px-2 py-1, 8 %
  // fill, 15 % border, a dot and the text in the tone).
  `.ahpm-banner{display:flex;align-items:center;gap:${sp(1.5)};margin:0;padding:${sp(1)} ${sp(2)};border:thin solid ${tint('currentColor', 15)};border-radius:var(--radius-sm);background:${tint('currentColor', 8)}}`,
  `.ahpm a{color:var(--brand-primary);text-decoration:none}`,
  `.ahpm a:hover{text-decoration:underline}`,
  `.ahpm a.ahpm-repo{color:var(--text-primary)}`,
  `.ahpm a.ahpm-repo:hover{color:var(--brand-primary)}`,
  `.ahpm-note{margin:0;color:var(--text-muted)}`,
  `.ahpm-nowrap,.ahpm-head time{white-space:nowrap}`,
  // Words in a status tone (pills, banners, the checks verdict): the tone
  // mixed with the primary text. The pure tones are too light for text on the
  // light card (warning 2.6:1, success 3.0:1); the mix reaches 5.2:1 or more
  // there, and raises contrast on the dark card too. The dot, fill, border
  // and glyph keep the pure tone (currentColor of the toned parent).
  `.ahpm-ink{color:${INK}}`,
  // The awaiting-input pill leading the pinned repository name.
  `.ahpm-lead{margin-right:${sp(1.5)}}`,
  ...Object.entries(TONE_TOKEN).map(([tone, token]) => `.ahpm-tone-${tone}{color:${token}}`),
  // The table scrolls inside the panel, both ways (a long campaign, a narrow box).
  // The frame around it holds the narrow box's scroll cue (see below).
  `.ahpm-scrollbox{position:relative;min-width:0}`,
  `.ahpm-scroll{overflow:auto;max-height:${sp(160)}}`,
  `.ahpm-table{width:100%;border-collapse:separate;border-spacing:0;white-space:nowrap}`,
  // Column headers in secondary text (muted was too faint on the dark card),
  // over a rule in --border-interactive, stronger than the row separators
  // in both themes (the light theme's --border-default is the fainter one).
  `.ahpm-table th{position:sticky;top:0;z-index:1;background:var(--surface-card);text-align:left;font-weight:var(--font-weight-medium);color:var(--text-secondary);padding:${sp(1.5)} ${sp(2)};border-bottom:thin solid var(--border-interactive)}`,
  `.ahpm-table td{padding:${sp(1.5)} ${sp(2)};border-bottom:thin solid var(--border-subtle);vertical-align:baseline}`,
  `.ahpm-table tbody tr:last-child td{border-bottom:0}`,
  // The pinned column (below 48rem it gets a --border-subtle right edge the
  // other columns scroll under; above, the whole table fits and needs none).
  `.ahpm-table th:first-child,.ahpm-table td:first-child{position:sticky;left:0;padding-left:0;background:var(--surface-card)}`,
  `.ahpm-table th:first-child{z-index:2}`,
  `.ahpm-table th:last-child,.ahpm-table td:last-child{padding-right:0}`,
  // The session column wraps a pill and the idle time under the window, but
  // keeps a window and its hub note on one line (below 48rem the note wraps
  // too; see the query). A window name breaks only before its `@session`.
  `.ahpm-table td:last-child{white-space:normal;min-width:${sp(76)}}`,
  // Row hover: the primary text at 5 % laid over each cell's own background
  // (the light theme's --surface-hover equals its card), so the pinned
  // column stays opaque.
  `.ahpm-table tbody tr:hover td{background-image:linear-gradient(${tint('var(--text-primary)', 5)},${tint('var(--text-primary)', 5)})}`,
  `.ahpm-table th.ahpm-num{text-align:right}`,
  `.ahpm-pair{white-space:nowrap}`,
  `.ahpm-win>span{white-space:nowrap}`,
  // A box narrower than the WebUI's `md` breakpoint (48rem, Tailwind's
  // `--breakpoint-md`; a container query cannot read a custom property, so
  // this is the one literal length): the pinned repository column narrows to
  // a truncated name (the full name is its title), leaving room to scroll
  // the other columns past it; the awaiting-input marker shrinks to its dot
  // (labelled), so the name keeps the cell; the session column drops its
  // width so that a whole session fits beside the pinned column (the hub
  // note and the idle time wrap under the window); and the scroll box's right
  // edge fades into the card to say that more columns follow, fading out at
  // the scroll end where the browser has scroll-driven animations (CSS only:
  // the plugin's frame runs no script). The fade-out sits in an `@supports`
  // guard: a browser without them (Firefox) would otherwise apply the
  // animation's fill at 0s, opacity 0, and hide the cue for good; there the
  // cue stays visible throughout. Container queries:
  // https://www.w3.org/TR/css-contain-3/#container-queries; scroll timelines
  // and `timeline-scope`: https://www.w3.org/TR/scroll-animations-1/.
  `@container (max-width: 48rem){` +
    `.ahpm-table th:first-child,.ahpm-table td:first-child{border-right:thin solid var(--border-subtle)}` +
    `.ahpm-table td:first-child{max-width:${sp(32)};overflow:hidden;text-overflow:ellipsis}` +
    `.ahpm-lead{gap:0;padding:0;border-color:transparent;background:transparent}` +
    `.ahpm-lead>.ahpm-ink{display:none}` +
    `.ahpm-lead>.ahpm-dot{width:${sp(2)};height:${sp(2)}}` +
    `.ahpm-table td:last-child{min-width:${sp(42)}}` +
    `.ahpm-pair{white-space:normal}` +
    `.ahpm-scroll{scroll-timeline:--ahpm-x x}` +
    `.ahpm-scrollbox{timeline-scope:--ahpm-x}` +
    `.ahpm-scrollbox::after{content:"";position:absolute;top:0;right:0;bottom:0;width:${sp(8)};pointer-events:none;background:linear-gradient(to right,transparent,var(--surface-card))}` +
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

const DASH = '<span class="ahpm-muted">—</span>';

/** The Session cell while owning sessions are not read (`sessionsKnown: false`). */
const SESSION_UNKNOWN = '<span class="ahpm-muted" title="Owning sessions are not read yet">—</span>';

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
  return `<span class="ahpm-dot ahpm-tone-${toneOf(key)}" aria-hidden="true"></span>`;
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
  return `<span class="ahpm-phase" title="${escapeHtml(title)}">${dot(key)}${escapeHtml(key)}</span>`;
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
  return n === 0 ? `<span class="ahpm-muted">0</span>` : escapeHtml(n);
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
  const state = pr.state === 'OPEN' ? '' : ` <span class="ahpm-muted">${escapeHtml(String(pr.state).toLowerCase())}</span>`;
  return (href ? link(href, label, `${ACTIONS.openPr}:${row.repo}`) : label) + state;
}

const CHECK_GLYPH = Object.freeze({ success: '✓', error: '✗', active: '●', quiet: '—' });

/** The checks verdict as glyph and word. @param {Row} row */
function checks(row) {
  if (!row.pr) return '';
  const v = checksVerdict(row.pr.checks);
  const glyph = CHECK_GLYPH[/** @type {keyof typeof CHECK_GLYPH} */ (v.tone)] ?? '';
  const label = escapeHtml(v.label);
  // The glyph repeats the word: assistive technology reads the word only.
  return `<span class="ahpm-tone-${v.tone}"><span aria-hidden="true">${glyph}</span> <span class="ahpm-ink">${label}</span></span>`;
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
  if (!s) return `<span class="ahpm-muted" title="No session owns this repository">no session</span>`;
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
      `<span class="ahpm-second ahpm-nowrap">(not on hub)</span></span>`
    );
  }
  const awaiting = s.awaitingInput
    ? ` <span class="ahpm-pill ahpm-tone-warning"><span class="ahpm-dot" aria-hidden="true"></span><span class="ahpm-ink">awaiting input</span></span>`
    : '';
  const idle =
    typeof s.idleHours === 'number'
      ? ` <span class="ahpm-second">idle ${escapeHtml(formatAge(s.idleHours))}</span>`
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
  `<span class="ahpm-pill ahpm-tone-warning ahpm-lead" role="img" aria-label="Awaiting input" title="Its session awaits input">` +
  `<span class="ahpm-dot" aria-hidden="true"></span><span class="ahpm-ink">input</span></span>`;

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
    ['Ahead', ' class="ahpm-num" title="Commits agents has and dev lacks"'],
    ['Dev', ' class="ahpm-num" title="Commits dev has and agents lacks"'],
    ['Stabilisation branch', ''],
    ['Age', ' class="ahpm-num"'],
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
      `<td class="ahpm-mono" title="${escapeHtml(r.repo)}${awaitsInput(r) ? ': its session awaits input' : ''}">` +
      `${awaitsInput(r) ? AWAITING_MARK : ''}${repoLink(r)}</td>` +
      `<td>${phaseChip(r)}</td>` +
      `<td class="ahpm-num">${count(r.agentsAhead)}</td>` +
      `<td class="ahpm-num">${count(r.devAhead)}</td>` +
      `<td class="ahpm-mono ahpm-second">${bs.length ? bs.map(b => branchShort(b.name)).join('<br>') : DASH}</td>` +
      `<td class="ahpm-num ahpm-second">${bs.map(b => ageText(b.age)).join('<br>')}</td>` +
      `<td class="ahpm-mono">${prLink(r) || DASH}</td>` +
      `<td>${checks(r) || DASH}</td>` +
      `<td>${session(r, state)}</td>` +
      `</tr>`
    );
  };
  return (
    `<div class="ahpm-scrollbox"><div class="ahpm-scroll"><table class="ahpm-table"><thead><tr>${head}</tr></thead>` +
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
    `<div class="ahpm-summary">` +
    `<p class="ahpm-figure"><b>${escapeHtml(need)}</b><span>need someone</span>` +
    `<span class="ahpm-muted">of ${escapeHtml(state.rows.length)} repositories</span></p>` +
    (awaiting > 0
      ? `<p class="ahpm-awaiting"><span class="ahpm-pill ahpm-tone-warning" title="Repositories whose owning session awaits input, marked in the Repository column">` +
        `<span class="ahpm-dot" aria-hidden="true"></span><span class="ahpm-ink">${escapeHtml(awaiting)} awaiting input (${escapeHtml(bySessions)})</span></span></p>`
      : '') +
    `<div class="ahpm-bar" role="img" aria-label="${escapeHtml(`By phase: ${label}`)}">` +
    counts
      .map(
        c =>
          `<span class="ahpm-tone-${toneOf(c.key)}" style="flex-grow:${escapeHtml(c.count)}" title="${escapeHtml(`${c.key} ${c.count}`)}"></span>`,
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
    `<button type="button" class="ahpm-chip" data-ah-action="${ACTIONS.filter}:${escapeHtml(key)}" aria-pressed="${on}"` +
    (title ? ` title="${escapeHtml(title)}"` : '') +
    `>${label} <b>${escapeHtml(n)}</b></button>`;
  return (
    `<nav class="ahpm-filter" aria-label="Filter by phase">` +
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
  return `<p class="ahpm-banner ahpm-tone-${tone}" role="${role}"><span class="ahpm-dot" aria-hidden="true"></span><span class="ahpm-ink">${text}</span></p>`;
}

/** @param {PanelState} state */
function bannersHtml(state) {
  const out = [];
  if (state.status === 'loading') {
    out.push(banner('active', 'status', escapeHtml(state.message ?? 'Reading GitHub and the hub…')));
  } else if (state.status === 'forge-error') {
    out.push(banner('error', 'alert', escapeHtml(state.message ?? 'Reading GitHub failed.')));
  } else if (state.message) {
    out.push(banner('quiet', 'status', escapeHtml(state.message)));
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
      ? `<span class="ahpm-nowrap">refreshed <time datetime="${escapeHtml(state.refreshedAt)}">${escapeHtml(at)}</time></span>`
      : 'not refreshed yet',
  );
  // The live panel's next read (it polls at the refresh-interval option).
  const next = formatUtc(state.nextRefreshAt);
  if (next) {
    parts.push(
      `<span class="ahpm-nowrap" data-ah-next-refresh>next <time datetime="${escapeHtml(state.nextRefreshAt)}">${escapeHtml(next.slice(11))}</time></span>`,
    );
  }
  return `<span class="ahpm-second">${parts.join(' · ')}</span>`;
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
    return `<p class="ahpm-note">${text}</p>`;
  }
  const shown =
    state.filter !== null
      ? `<p class="ahpm-note">Showing ${escapeHtml(rows.length)} of ${escapeHtml(state.rows.length)} (${escapeHtml(state.filter)}).</p>`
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
    `<section class="ahpm" data-ah-panel="${PANEL_ID}" data-ah-status="${escapeHtml(state.status)}">` +
    `<style>${STYLE}</style>` +
    `<header class="ahpm-head"><h3>Promotions</h3>${metaHtml(state)}</header>` +
    bannersHtml(state) +
    summaryHtml(state) +
    filterHtml(state) +
    bodyHtml(state) +
    `</section>`
  );
}

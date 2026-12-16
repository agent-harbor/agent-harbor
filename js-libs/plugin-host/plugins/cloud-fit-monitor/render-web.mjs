// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The cloud-fit panel's web rendering: one HTML fragment per frame, pushed with
 * the `outer` morph strategy into the full-row box the WebUI's plugin panel
 * container gives it (`span: "row"`, PF-AREQ1).
 *
 * A header (last refresh, next read, last ingest), a summary (verdict counts
 * for the selected tier as a segmented bar, how many repositories need a
 * measurement), tabs for the tier, the verdict and the freshness, a search
 * box, and a table: Repository, Freshness, Bundle, Disk need, Peak RAM, one
 * dot per tier, the selected tier's need of capacity, and the bottleneck. A
 * repository's name expands its breakdown. specs/Workspace-Cloud-Fit-Monitor.md
 * § Panel.
 *
 * Styling follows the promotion monitor's (`../promotion-monitor/render-web.mjs`):
 * one `<style>` block scoped under `.ahcf`, every colour, size and font a
 * WebUI design token (`webui/app/src/app.css`, which the light theme
 * redefines) or a Tailwind theme variable, so the panel follows both themes.
 * Every string from a record is escaped; only an `https:` URL becomes a link.
 *
 * Pure: `renderWeb(state)` returns a string and reads nothing else.
 */

import { GIB, VERDICTS, formatBytes, tierSpecs } from './fit.mjs';
import { FRESHNESS } from './freshness.mjs';
import {
  AWS_GP3_USD_GB_MONTH,
  HETZNER_VOLUME_EUR_GB_MONTH,
  PRICED_ON,
  RENT_HOURS,
  RENT_VMS,
  estimate,
  money,
  rentalFor,
} from './pricing.mjs';
import {
  ACTIONS,
  DEVSET_SEP,
  FRESH_TONE,
  PAGE_ROWS,
  RENT_HOURS_MODEL,
  RENT_VMS_MODEL,
  SEARCH_MODEL,
  VERDICT_HINT,
  bundleSize,
  developSetOf,
  diskOf,
  figureLabel,
  fitOf,
  formatUtc,
  freshnessCounts,
  httpsUrl,
  measureCommand,
  memoryOf,
  needingMeasurement,
  selectedTier,
  shortCommit,
  verdictCounts,
  verdictOf,
  verdictTone,
  visibleRows,
} from './panel-state.mjs';

/** @typedef {import('./panel-state.mjs').PanelState} PanelState */
/** @typedef {import('./panel-state.mjs').Row} Row */

/** The panel id, as in `ah-plugin.json`. */
export const PANEL_ID = 'cloud-fit';

// ---- style ---------------------------------------------------------------------

const sp = (/** @type {number} */ n) => `calc(var(--spacing) * ${n})`;
const tint = (/** @type {string} */ token, /** @type {number} */ pct) =>
  `color-mix(in oklab, ${token} ${pct}%, transparent)`;
const MONO = 'var(--font-jetbrains-mono)';
/** Text in its parent's status tone, mixed with the primary text for contrast (as the promotion monitor's). */
const INK = 'color-mix(in oklab, currentColor 60%, var(--text-primary))';

const TONE_TOKEN = Object.freeze({
  error: 'var(--status-error)',
  warning: 'var(--status-warning)',
  success: 'var(--status-success)',
  active: 'var(--brand-primary)',
  plain: 'var(--text-muted)',
  quiet: 'var(--status-neutral)',
});

const STYLE = [
  `.ahcf{display:flex;flex-direction:column;gap:${sp(3)};padding:${sp(4)};border:thin solid var(--border-subtle);border-radius:var(--radius-xl);background:var(--surface-card);color:var(--text-primary);font-size:var(--text-xs);line-height:var(--text-xs--line-height);min-width:0;container-type:inline-size}`,
  `.ahcf-head{display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;column-gap:${sp(3)};row-gap:${sp(1)}}`,
  `.ahcf-head h3{margin:0;font-size:var(--text-sm);line-height:var(--text-sm--line-height);font-weight:var(--font-weight-semibold);color:var(--text-heading)}`,
  `.ahcf-muted{color:var(--text-muted)}`,
  `.ahcf-second{color:var(--text-secondary)}`,
  `.ahcf-mono{font-family:${MONO}}`,
  `.ahcf-num{text-align:right;font-family:${MONO};font-variant-numeric:tabular-nums}`,
  `.ahcf-nowrap{white-space:nowrap}`,
  `.ahcf-summary{display:flex;flex-direction:column;gap:${sp(2)}}`,
  `.ahcf-figure{margin:0;display:flex;flex-wrap:wrap;align-items:baseline;gap:${sp(2)};color:var(--text-secondary)}`,
  `.ahcf-figure b{font-size:var(--text-2xl);line-height:var(--text-2xl--line-height);font-weight:var(--font-weight-bold);color:var(--text-heading)}`,
  `.ahcf-bar{display:flex;gap:${sp(0.5)};height:${sp(1.5)}}`,
  `.ahcf-bar span{flex-basis:0;min-width:${sp(1)};border-radius:${sp(0.75)};background:${tint('currentColor', 80)}}`,
  `.ahcf-controls{display:flex;flex-direction:column;gap:${sp(2)}}`,
  `.ahcf-filter{display:flex;flex-wrap:wrap;align-items:center;gap:${sp(1)}}`,
  `.ahcf-filter>span{margin-right:${sp(1)};color:var(--text-muted)}`,
  `.ahcf-tierbox{display:flex;flex-direction:column;gap:${sp(1)};margin-top:calc(-1 * ${sp(1)});padding:${sp(2)};border:thin solid var(--border-subtle);border-radius:var(--radius-lg)}`,
  `.ahcf-billing{margin:0;color:var(--text-secondary)}`,
  `.ahcf-billing>span,.ahcf-rent>span{margin-right:${sp(1)};color:var(--text-muted)}`,
  `.ahcf-rent{display:flex;flex-wrap:wrap;align-items:center;gap:${sp(1)} ${sp(3)}}`,
  `.ahcf-rent label{color:var(--text-secondary)}`,
  `.ahcf-num-in{min-width:0;width:${sp(16)}}`,
  `.ahcf-renttable{flex-basis:100%;border-collapse:collapse}`,
  `.ahcf-renttable th,.ahcf-renttable td{padding:${sp(0.5)} ${sp(2)} ${sp(0.5)} 0;text-align:left;font-weight:var(--font-weight-normal)}`,
  `.ahcf-renttable th{color:var(--text-muted)}`,
  `.ahcf-renttable .ahcf-num{text-align:right}`,
  `.ahcf-tierspec{margin:0;font-family:${MONO};font-size:var(--text-xs);line-height:var(--text-xs--line-height);color:var(--text-secondary)}`,
  `.ahcf-tierspec b{margin-right:${sp(1)};font-weight:var(--font-weight-medium);color:var(--text-heading)}`,
  `.ahcf-chip{display:inline-flex;align-items:center;gap:${sp(1.5)};padding:${sp(1)} ${sp(2)};border:thin solid transparent;border-radius:var(--radius-lg);background:transparent;color:var(--text-secondary);font-family:${MONO};font-size:var(--text-xs);line-height:var(--text-xs--line-height);cursor:pointer}`,
  `.ahcf-chip:hover{background:${tint('var(--text-primary)', 5)}}`,
  `.ahcf-chip:focus-visible,.ahcf a:focus-visible,.ahcf-link:focus-visible,.ahcf-search:focus-visible{outline:${sp(0.5)} solid var(--border-active);outline-offset:0}`,
  `.ahcf-chip[aria-pressed="true"]{background:var(--brand-light);border-color:var(--border-active);color:var(--text-heading)}`,
  `.ahcf-chip b{font-weight:var(--font-weight-normal);color:var(--text-muted)}`,
  `.ahcf-search{min-width:${sp(48)};padding:${sp(1)} ${sp(2)};border:thin solid var(--border-interactive);border-radius:var(--radius-lg);background:var(--surface-card);color:var(--text-primary);font-family:${MONO};font-size:var(--text-xs)}`,
  `.ahcf-dot{display:inline-block;flex:none;width:${sp(1.5)};height:${sp(1.5)};border-radius:50%;background:currentColor;vertical-align:middle}`,
  `.ahcf-dots{display:inline-flex;gap:${sp(1)}}`,
  `.ahcf-dots .ahcf-dot{width:${sp(2)};height:${sp(2)}}`,
  `.ahcf-dots .ahcf-sel{outline:thin solid var(--text-secondary);outline-offset:${sp(0.5)}}`,
  `.ahcf-verdict{font-family:${MONO};color:var(--text-secondary)}`,
  `.ahcf-verdict>.ahcf-dot{margin-right:${sp(1.5)}}`,
  `.ahcf-banner{display:flex;align-items:center;gap:${sp(1.5)};margin:0;padding:${sp(1)} ${sp(2)};border:thin solid ${tint('currentColor', 15)};border-radius:var(--radius-sm);background:${tint('currentColor', 8)}}`,
  `.ahcf-ink{color:${INK}}`,
  `.ahcf a{color:var(--brand-primary);text-decoration:none}`,
  `.ahcf a:hover{text-decoration:underline}`,
  `.ahcf-link{padding:0;border:0;background:none;color:var(--text-primary);font:inherit;font-family:${MONO};cursor:pointer;text-align:left}`,
  `.ahcf-link:hover{color:var(--brand-primary)}`,
  `.ahcf-note{margin:0;color:var(--text-muted)}`,
  `.ahcf-note code,.ahcf-detail code{font-family:${MONO};color:var(--text-secondary)}`,
  ...Object.entries(TONE_TOKEN).map(([tone, token]) => `.ahcf-tone-${tone}{color:${token}}`),
  `.ahcf-scroll{overflow:auto;max-height:${sp(160)}}`,
  `.ahcf-table{width:100%;border-collapse:separate;border-spacing:0;white-space:nowrap}`,
  `.ahcf-table th{position:sticky;top:0;z-index:1;background:var(--surface-card);text-align:left;font-weight:var(--font-weight-medium);color:var(--text-secondary);padding:${sp(1.5)} ${sp(2)};border-bottom:thin solid var(--border-interactive)}`,
  `.ahcf-table th button{padding:0;border:0;background:none;color:inherit;font:inherit;cursor:pointer}`,
  `.ahcf-table th button:hover{color:var(--text-heading)}`,
  `.ahcf-table td{padding:${sp(1.5)} ${sp(2)};border-bottom:thin solid var(--border-subtle);vertical-align:baseline}`,
  `.ahcf-table th:first-child,.ahcf-table td:first-child{position:sticky;left:0;padding-left:0;background:var(--surface-card)}`,
  `.ahcf-table th:first-child{z-index:2}`,
  `.ahcf-table th.ahcf-num{text-align:right}`,
  `.ahcf-table tbody tr:hover td{background-image:linear-gradient(${tint('var(--text-primary)', 5)},${tint('var(--text-primary)', 5)})}`,
  `.ahcf-table tr.ahcf-detail td{white-space:normal;position:static;background:${tint('var(--text-primary)', 3)}}`,
  `.ahcf-detail dl{display:grid;grid-template-columns:max-content max-content max-content max-content;column-gap:${sp(4)};row-gap:${sp(0.5)};margin:0 0 ${sp(2)}}`,
  `.ahcf-detail dt{color:var(--text-secondary)}`,
  `.ahcf-detail dd{margin:0}`,
  `.ahcf-detail p{margin:0 0 ${sp(1)}}`,
  `.ahcf-devset{display:flex;flex-direction:column;gap:${sp(1.5)};margin:${sp(2)} 0;padding:${sp(2)};border:thin solid var(--border-subtle);border-radius:var(--radius-lg)}`,
  `.ahcf-devset h4{margin:0;font-size:var(--text-xs);font-weight:var(--font-weight-semibold);color:var(--text-heading)}`,
  `.ahcf-devset p{margin:0}`,
  `.ahcf-sibs{display:grid;grid-template-columns:max-content minmax(${sp(24)},${sp(48)}) max-content 1fr;align-items:center;column-gap:${sp(3)};row-gap:${sp(1)};margin:0;padding:0;list-style:none}`,
  `.ahcf-sibs li{display:contents}`,
  `.ahcf-check{display:inline-flex;align-items:center;gap:${sp(1.5)};padding:0;border:0;background:none;color:var(--text-primary);font:inherit;font-family:${MONO};cursor:pointer}`,
  `.ahcf-check:focus-visible{outline:${sp(0.5)} solid var(--border-active);outline-offset:0}`,
  `.ahcf-check:disabled{cursor:default;color:var(--text-muted)}`,
  `.ahcf-box{display:inline-block;width:${sp(3)};height:${sp(3)};border:thin solid var(--border-interactive);border-radius:var(--radius-sm);text-align:center;line-height:${sp(3)}}`,
  `.ahcf-check[aria-checked="true"] .ahcf-box{background:var(--brand-light);border-color:var(--border-active)}`,
  `.ahcf-ovbar{display:flex;height:${sp(2)};border-radius:var(--radius-sm);overflow:hidden;background:${tint('var(--text-primary)', 6)}}`,
  `.ahcf-ovbar span{flex-basis:0;background:currentColor}`,
  `.ahcf-key{display:inline-flex;align-items:center;gap:${sp(1)};margin-right:${sp(3)}}`,
  `@container (max-width: 48rem){.ahcf-sibs{grid-template-columns:max-content 1fr max-content}.ahcf-sibs .ahcf-sibnote{grid-column:1 / -1}}`,
  `@container (max-width: 48rem){` +
    `.ahcf-table th:first-child,.ahcf-table td:first-child{border-right:thin solid var(--border-subtle)}` +
    `.ahcf-table td:first-child{max-width:${sp(32)};overflow:hidden;text-overflow:ellipsis}` +
    `.ahcf-detail dl{grid-template-columns:max-content max-content}` +
    `}`,
].join('');

// ---- helpers ---------------------------------------------------------------------

/**
 * Escape text for HTML element content and quoted attribute values.
 *
 * @param {unknown} s
 */
export function escapeHtml(s) {
  return String(s).replace(
    /[&<>"']/g,
    c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] ?? c,
  );
}

const DASH = '<span class="ahcf-muted">—</span>';

/** @param {string} tone */
const dot = tone => `<span class="ahcf-dot ahcf-tone-${tone}" aria-hidden="true"></span>`;

/** @param {number | null} n */
const bytesCell = n => (n === null ? DASH : escapeHtml(formatBytes(n)));

/** @param {string} tone @param {string} role @param {string} text already escaped */
const banner = (tone, role, text) =>
  `<p class="ahcf-banner ahcf-tone-${tone}" role="${role}"><span class="ahcf-dot" aria-hidden="true"></span><span class="ahcf-ink">${text}</span></p>`;

/** A size in GiB with one decimal (the need-of-capacity cell). @param {number} n */
const gib = n => `${(n / GIB).toFixed(1)}`;

// ---- parts -------------------------------------------------------------------------

/** @param {PanelState} state */
function metaHtml(state) {
  const parts = [];
  const at = formatUtc(state.refreshedAt);
  parts.push(
    at
      ? `<span class="ahcf-nowrap">refreshed <time datetime="${escapeHtml(state.refreshedAt)}">${escapeHtml(at)}</time></span>`
      : 'not refreshed yet',
  );
  const next = formatUtc(state.nextRefreshAt);
  if (next) {
    parts.push(
      `<span class="ahcf-nowrap" data-ah-next-refresh>next <time datetime="${escapeHtml(state.nextRefreshAt)}">${escapeHtml(next.slice(11))}</time></span>`,
    );
  }
  if (state.ingest) {
    const i = state.ingest;
    parts.push(
      `<span class="ahcf-nowrap" data-ah-ingest title="${escapeHtml(`last ingest ${formatUtc(i.at) ?? ''}`)}">ingested ${escapeHtml(i.records)} records from ${escapeHtml(i.files)} files${i.rejected ? `, ${escapeHtml(i.rejected)} rejected` : ''}</span>`,
    );
  }
  return `<span class="ahcf-second">${parts.join(' · ')}</span>`;
}

/** @param {PanelState} state */
function bannersHtml(state) {
  if (state.status === 'loading') return banner('active', 'status', escapeHtml(state.message ?? 'Reading the measurements…'));
  if (state.status === 'error') return banner('error', 'alert', escapeHtml(state.message ?? 'Reading the measurements failed.'));
  return state.message ? banner('quiet', 'status', escapeHtml(state.message)) : '';
}

/** @param {PanelState} state */
function summaryHtml(state) {
  if (state.rows.length === 0) return '';
  const tier = selectedTier(state);
  const counts = verdictCounts(state);
  const over = counts.find(c => c.key === 'does-not-fit')?.count ?? 0;
  const need = needingMeasurement(state).length;
  const label = counts.map(c => `${c.key} ${c.count}`).join(', ');
  return (
    `<div class="ahcf-summary">` +
    `<p class="ahcf-figure"><b>${escapeHtml(over)}</b><span>do not fit ${escapeHtml(tier?.name ?? '')}</span>` +
    `<span class="ahcf-muted">of ${escapeHtml(state.rows.length)} repositories` +
    (need > 0 ? ` · ${escapeHtml(need)} need a measurement` : '') +
    `</span></p>` +
    `<div class="ahcf-bar" role="img" aria-label="${escapeHtml(`${tier?.name ?? ''}: ${label}`)}">` +
    counts
      .map(
        c =>
          `<span class="ahcf-tone-${verdictTone(c.key)}" style="flex-grow:${escapeHtml(c.count)}" title="${escapeHtml(`${c.key} ${c.count}`)}"></span>`,
      )
      .join('') +
    `</div></div>`
  );
}

/**
 * @param {string} action
 * @param {string} label already escaped
 * @param {boolean} on
 * @param {string} [title]
 * @param {number} [n]
 */
function chip(action, label, on, title = '', n) {
  return (
    `<button type="button" class="ahcf-chip" data-ah-action="${escapeHtml(action)}" aria-pressed="${on}"` +
    (title ? ` title="${escapeHtml(title)}"` : '') +
    `>${label}${n === undefined ? '' : ` <b>${escapeHtml(n)}</b>`}</button>`
  );
}

/**
 * One provider's line of the rental calculator.
 *
 * @param {string} provider @param {string} server what is rented
 * @param {import('./pricing.mjs').ProviderEstimate | null} est
 * @param {'EUR' | 'USD'} cur @param {number} vms
 */
function rentRow(provider, server, est, cur, vms) {
  if (!est)
    return `<tr data-provider="${provider}"><th scope="row">${provider}</th><td colspan="3" class="ahcf-muted">no listed server is large enough</td></tr>`;
  return (
    `<tr data-provider="${provider}"><th scope="row">${provider}</th><td>${escapeHtml(server)}</td>` +
    `<td class="ahcf-num" data-rent="monthly">${money(est.monthly, cur)}/mo</td>` +
    `<td class="ahcf-num ahcf-muted" data-rent="hourly">${money(est.hourly, cur)}/h${vms > 1 ? ' per VM' : ''}</td></tr>`
  );
}

/**
 * The selected tier, directly below the tier selector: its hardware, what the
 * LLM provider charges for the VM and its limits, and what renting a similar
 * server would cost, live in the viewer's hours a day and number of VMs.
 *
 * @param {PanelState} state
 */
function tierBoxHtml(state) {
  const tier = selectedTier(state);
  if (!tier) return '';
  const rental = rentalFor(tier);
  const est = estimate(rental, state.rentHours, state.rentVms);
  const hz = rental.hetzner;
  const aws = rental.aws;
  const hzServer = hz
    ? `${hz.plan.name} (${hz.plan.vcpu} vCPU · ${hz.plan.ramGB} GB · ${hz.plan.diskGB} GB)` +
      (hz.volumeGB ? ` + ${hz.volumeGB} GB volume` : '') +
      `, ${money(hz.plan.hourly, 'EUR')}/h up to ${money(hz.plan.monthlyCap, 'EUR')}/mo`
    : '';
  const awsServer = aws
    ? `${aws.instance.name} (${aws.instance.vcpu} vCPU · ${aws.instance.ramGiB} GiB) + ${aws.gp3GB} GB gp3, ` +
      `${money(aws.instance.hourly, 'USD')}/h`
    : '';
  const num = (
    /** @type {string} */ model,
    /** @type {number} */ value,
    /** @type {{min:number,max:number}} */ r,
    /** @type {string} */ label,
  ) =>
    `<label>${label} <input type="number" class="ahcf-search ahcf-num-in" data-ah-model="${model}" min="${r.min}" max="${r.max}" step="1" value="${value}" aria-label="${label}"></label>`;
  return (
    `<section class="ahcf-tierbox" data-tier="${escapeHtml(tier.id)}" aria-label="Selected tier" aria-live="polite">` +
    `<p class="ahcf-tierspec"><b>${escapeHtml(tier.name)}</b> ${escapeHtml(tierSpecs(tier))}</p>` +
    (tier.billing
      ? `<p class="ahcf-billing"><span>LLM provider</span> ${escapeHtml(tier.billing)}</p>`
      : '') +
    `<div class="ahcf-rent"><span>Renting a similar server</span>` +
    num(RENT_HOURS_MODEL, state.rentHours, RENT_HOURS, 'hours a day') +
    num(RENT_VMS_MODEL, state.rentVms, RENT_VMS, 'concurrent VMs') +
    `<table class="ahcf-renttable"><tbody>` +
    rentRow('Hetzner', hzServer, est.hetzner, 'EUR', est.vms) +
    rentRow('AWS', awsServer, est.aws, 'USD', est.vms) +
    `</tbody></table>` +
    `<p class="ahcf-note">Prices of ${PRICED_ON}, excl. VAT: Hetzner Cloud cost-optimized, EU (EUR; servers listed as unavailable that day; volumes ${money(HETZNER_VOLUME_EUR_GB_MONTH, 'EUR')}/GB-mo from secondary sources) and AWS EC2 on-demand Linux, us-east-1 (USD; gp3 ${money(AWS_GP3_USD_GB_MONTH, 'USD')}/GB-mo). ` +
    `${Math.round(est.hours)} h of use a month per VM: Hetzner bills a server until it is deleted, AWS a stopped instance's volume; storage counts the whole month.</p>` +
    `</div></section>`
  );
}

/** @param {PanelState} state */
function controlsHtml(state) {
  if (state.rows.length === 0) return '';
  const tiers = state.tiers
    .map(t =>
      chip(
        `${ACTIONS.tier}:${t.id}`,
        escapeHtml(t.name),
        state.tier === t.id,
        tierSpecs(t),
      ),
    )
    .join('');
  const vc = verdictCounts(state);
  if (state.verdict !== null && !vc.some(c => c.key === state.verdict)) vc.push({ key: state.verdict, count: 0 });
  const verdicts =
    chip(`${ACTIONS.verdict}:all`, 'all', state.verdict === null, '', state.rows.length) +
    VERDICTS.filter(v => vc.some(c => c.key === v))
      .map(v =>
        chip(
          `${ACTIONS.verdict}:${v}`,
          `${dot(verdictTone(v))}${escapeHtml(v)}`,
          state.verdict === v,
          `${v}: ${VERDICT_HINT[v]}`,
          vc.find(c => c.key === v)?.count ?? 0,
        ),
      )
      .join('');
  const fc = freshnessCounts(state);
  const fresh =
    chip(`${ACTIONS.fresh}:all`, 'all', state.fresh === null) +
    FRESHNESS.filter(f => fc.some(c => c.key === f) || state.fresh === f)
      .map(f =>
        chip(`${ACTIONS.fresh}:${f}`, `${dot(FRESH_TONE[f])}${escapeHtml(f)}`, state.fresh === f, '', fc.find(c => c.key === f)?.count ?? 0),
      )
      .join('');
  return (
    `<div class="ahcf-controls">` +
    `<nav class="ahcf-filter" aria-label="Cloud tier"><span>tier</span>${tiers}</nav>` +
    tierBoxHtml(state) +
    `<nav class="ahcf-filter" aria-label="Filter by verdict"><span>verdict</span>${verdicts}</nav>` +
    `<nav class="ahcf-filter" aria-label="Filter by freshness"><span>data</span>${fresh}` +
    `<input type="search" class="ahcf-search" data-ah-model="${SEARCH_MODEL}" value="${escapeHtml(state.search)}" placeholder="search repositories" aria-label="Search repositories"></nav>` +
    `</div>`
  );
}

/** @param {Row} row */
function freshnessCell(row) {
  const f = row.freshness;
  const title = [...f.reasons, f.tipRead ? '' : 'branch tip not read'].filter(Boolean).join('; ');
  const extra =
    f.state === 'unmeasured'
      ? ''
      : f.behind !== null
        ? ` <span class="ahcf-muted">${escapeHtml(f.behind)} behind</span>`
        : ' <span class="ahcf-muted">tip not read</span>';
  return `<span class="ahcf-verdict" title="${escapeHtml(title)}">${dot(FRESH_TONE[f.state])}${escapeHtml(f.state)}</span>${extra}`;
}

/** @param {Row} row @param {PanelState} state */
function dotsCell(row, state) {
  // One title for the group, which is also its accessible name (a `role="img"`
  // is named by its title, https://www.w3.org/TR/accname-1.2/ step 2I): every
  // row has this cell, so it carries the tier names once, not per dot.
  const parts = state.tiers.map(t => ({ t, v: fitOf(row, t.id)?.verdict ?? 'unmeasured' }));
  return (
    `<span class="ahcf-dots" role="img" title="${escapeHtml(parts.map(p => `${p.t.name}: ${p.v}`).join('; '))}">` +
    parts
      .map(({ t, v }) => `<i class="ahcf-dot ahcf-tone-${verdictTone(v)}${t.id === state.tier ? ' ahcf-sel' : ''}"></i>`)
      .join('') +
    `</span>`
  );
}

/** @param {Row} row @param {PanelState} state */
function selectedCell(row, state) {
  const fit = fitOf(row, state.tier);
  if (!fit) return DASH;
  const v = fit.verdict;
  const disk = fit.disk.need ?? fit.disk.lowerBound;
  const parts = [];
  if (disk !== null) parts.push(`disk ${gib(disk)}${fit.disk.need === null ? '+' : ''} of ${gib(fit.disk.capacity)}`);
  if (fit.memory.need !== null) parts.push(`RAM ${gib(fit.memory.need)} of ${gib(fit.memory.capacity)}`);
  return (
    `<span class="ahcf-verdict" data-verdict="${escapeHtml(v)}" title="${escapeHtml(VERDICT_HINT[v])}">${dot(verdictTone(v))}${escapeHtml(v)}</span>` +
    (parts.length ? ` <span class="ahcf-muted">${escapeHtml(parts.join(' · '))} GiB</span>` : '')
  );
}

/** @param {Row} row @param {PanelState} state */
function bottleneckCell(row, state) {
  const b = fitOf(row, state.tier)?.bottleneck;
  if (!b) return DASH;
  return `<span class="ahcf-second">${escapeHtml(b.label)} ${escapeHtml(formatBytes(b.bytes))}</span> <span class="ahcf-muted">${escapeHtml(b.dimension)}</span>`;
}

/** @param {Row} row */
function bundleCell(row) {
  const b = bundleSize(row);
  if (b.unpacked === null && b.compressed === null) return DASH;
  return `${bytesCell(b.unpacked)} <span class="ahcf-muted">/ ${escapeHtml(formatBytes(b.compressed))}</span>`;
}

/** @param {Row} row */
function diskCell(row) {
  const d = diskOf(row);
  if (d.bytes === null) return DASH;
  return d.known
    ? escapeHtml(formatBytes(d.bytes))
    : `<span title="lower bound: the steady need is not measured">≥ ${escapeHtml(formatBytes(d.bytes))}</span>`;
}

/** @param {Row} row */
function memoryCell(row) {
  const m = memoryOf(row);
  if (m.build === null && m.test === null) return DASH;
  return `${bytesCell(m.build)} <span class="ahcf-muted">/</span> ${bytesCell(m.test)}`;
}

/** The repository cell: its name as the expand toggle, and a link when the URL is https. @param {Row} row @param {PanelState} state */
function repoCell(row, state) {
  const open = state.expanded === row.key;
  const name =
    `<button type="button" class="ahcf-link" data-ah-action="${escapeHtml(`${ACTIONS.expand}:${row.key}`)}" aria-expanded="${open}">` +
    `${open ? '▾' : '▸'} ${escapeHtml(row.repo)}</button>`;
  const scope = row.scope ? ` <span class="ahcf-muted">${escapeHtml(row.scope)}</span>` : '';
  const href = httpsUrl(row.url);
  const link = href
    ? ` <a href="${escapeHtml(href)}" target="_blank" rel="noopener noreferrer" title="${escapeHtml(href)}" aria-label="${escapeHtml(`${row.repo} on its forge`)}">↗</a>`
    : '';
  return name + scope + link;
}

/** Bytes with a sign, for a change: `+1.20 GiB`. @param {number} n */
const plus = n => `+${formatBytes(n)}`;

/**
 * The develop set of an expanded row: which siblings it can take with their
 * sources and dev shells, each with a bar of how its dev shell overlaps the
 * set already chosen (shared, another pin of a package the set holds, new)
 * and what it adds; the set's total and the selected tier's verdict with it.
 * Without a recorded closure, how to record one.
 * specs/Workspace-Cloud-Fit-Monitor.md § Develop set and dependency overlap.
 *
 * @param {Row} row @param {PanelState} state
 */
function developSetHtml(row, state) {
  const head = `<h4>Develop set &amp; dependency overlap</h4>`;
  const ds = developSetOf(state, row);
  const open = `<section class="ahcf-devset" data-devset="${escapeHtml(row.key)}" aria-label="Develop set and dependency overlap">`;
  if (!ds) {
    return (
      open +
      head +
      `<p class="ahcf-note" data-devset-missing>No dev shell closure is recorded for ${escapeHtml(row.repo)}, so what its siblings would add is not known. ` +
      `Record it from the checkout with <code>${escapeHtml(`ah-cloud-fit closure --checkout <path to ${row.repo}> --dep <sibling>…`)}</code>, ` +
      `which runs <code>nix develop --profile</code> and <code>nix path-info --recursive --json</code> on the dev shell, ` +
      `or drop a <code>ah.cloud-fit.closures.v1</code> document for the whole workspace into the spool.</p></section>`
    );
  }
  const { overlap: o, fit } = ds;
  const tier = selectedTier(state);
  const sibs = o.siblings
    .map(s => {
      const action = `${ACTIONS.devset}:${row.key}${DEVSET_SEP}${s.key}`;
      const box = `<span class="ahcf-box" aria-hidden="true">${s.checked ? '✓' : ''}</span>`;
      if (!s.available) {
        return (
          `<li data-sibling="${escapeHtml(s.key)}" data-available="false">` +
          `<button type="button" class="ahcf-check" role="checkbox" aria-checked="false" disabled>${box}${escapeHtml(s.repo)}</button>` +
          `<span class="ahcf-ovbar" aria-hidden="true"></span><span class="ahcf-num ahcf-muted">—</span>` +
          `<span class="ahcf-muted ahcf-sibnote">no dev shell closure recorded</span></li>`
        );
      }
      const pct = (/** @type {number} */ n) => (s.shellBytes > 0 ? ((100 * n) / s.shellBytes).toFixed(1) : '0');
      const seg = (/** @type {number} */ n, /** @type {string} */ tone, /** @type {string} */ what) =>
        n > 0
          ? `<span class="ahcf-tone-${tone}" style="flex-grow:${pct(n)}" title="${escapeHtml(`${what} ${formatBytes(n)}`)}"></span>`
          : '';
      const parts = [
        `shared ${formatBytes(s.shared)}`,
        `pin drift ${formatBytes(s.drift)}`,
        `new ${formatBytes(s.unique)}`,
        `sources ${formatBytes(s.sourceBytes)}`,
      ];
      const top = s.top.length
        ? ` · heaviest added: ${s.top.map(t => `${plus(t.bytes)} ${t.name}${t.drift ? ' (pin drift)' : ''}`).join(', ')}`
        : '';
      return (
        `<li data-sibling="${escapeHtml(s.key)}" data-checked="${s.checked}">` +
        `<button type="button" class="ahcf-check" role="checkbox" aria-checked="${s.checked}" data-ah-action="${escapeHtml(action)}">${box}${escapeHtml(s.repo)}</button>` +
        // The parts are spelled out beside the bar, so the bar itself is decoration.
        `<span class="ahcf-ovbar" aria-hidden="true">` +
        seg(s.shared, 'success', 'shared') +
        seg(s.drift, 'warning', 'pin drift') +
        seg(s.unique, 'error', 'new') +
        `</span>` +
        `<span class="ahcf-num" data-overlap="delta" title="${s.checked ? 'unchecking it removes this' : 'checking it adds this'}">${escapeHtml(plus(s.delta))}</span>` +
        `<span class="ahcf-muted ahcf-sibnote" data-overlap="parts">${escapeHtml(parts.join(' · ') + top)}</span></li>`
      );
    })
    .join('');
  const alone = o.shellBytes + o.sourceBytes;
  const n = o.checked.length;
  const total =
    `<p data-devset-total="${o.total.bytes}"><b>${escapeHtml(row.repo)}</b> alone: sources ${escapeHtml(formatBytes(o.sourceBytes))} + dev shell ${escapeHtml(formatBytes(o.shellBytes))} = ${escapeHtml(formatBytes(alone))}. ` +
    (n > 0
      ? `With ${escapeHtml(n)} sibling${n === 1 ? '' : 's'}: <b>${escapeHtml(formatBytes(o.total.bytes))}</b> (${escapeHtml(plus(o.added.bytes))}: sources ${escapeHtml(plus(o.added.sourceBytes))}, dev shells ${escapeHtml(plus(o.added.shellBytes))})` +
        (o.total.drift > 0 ? `, of which ${escapeHtml(formatBytes(o.total.drift))} are second pins of the same packages` : '') +
        '.'
      : 'Check siblings to add their sources and dev shells.') +
    `</p>`;
  let verdict = '';
  if (fit && tier) {
    const need = fit.disk.need ?? fit.disk.lowerBound;
    const left = need === null ? null : fit.disk.capacity - need;
    verdict =
      `<p data-devset-verdict="${escapeHtml(fit.verdict)}">On ${escapeHtml(tier.name)} with this develop set: ` +
      `<span class="ahcf-verdict" title="${escapeHtml(VERDICT_HINT[fit.verdict])}">${dot(verdictTone(fit.verdict))}${escapeHtml(fit.verdict)}</span>` +
      (need === null
        ? ''
        : ` <span class="ahcf-muted">disk ${fit.disk.need === null ? '≥ ' : ''}${escapeHtml(formatBytes(need))} of ${escapeHtml(formatBytes(fit.disk.capacity))}, ` +
          `${left !== null && left >= 0 ? `${escapeHtml(formatBytes(left))} left` : `${escapeHtml(formatBytes(-(left ?? 0)))} over`}</span>`) +
      `</p>`;
  }
  const legend =
    `<p class="ahcf-muted"><span class="ahcf-key">${dot('success')}shared: already in the set, adds 0 B</span>` +
    `<span class="ahcf-key">${dot('warning')}pin drift: a package the set holds, at another pin</span>` +
    `<span class="ahcf-key">${dot('error')}new</span>` +
    `Each figure is what the sibling adds to the set as checked now; the total counts every store path once.</p>`;
  return (
    open +
    head +
    total +
    verdict +
    (o.siblings.length
      ? `<ul class="ahcf-sibs">${sibs}</ul>${legend}`
      : `<p class="ahcf-note">No direct sibling dependency is recorded for ${escapeHtml(row.repo)}.</p>`) +
    `</section>`
  );
}

/** The breakdown under an expanded row. @param {Row} row @param {PanelState} state @param {number} span */
function detailHtml(row, state, span) {
  const figures = Object.entries(row.figures)
    .map(
      ([k, p]) =>
        `<dt>${escapeHtml(figureLabel(k))}</dt><dd class="ahcf-num">${escapeHtml(formatBytes(p.value))}</dd>` +
        `<dd class="ahcf-muted">${escapeHtml(p.provenance)} @ <code>${escapeHtml(shortCommit(p.commit))}</code></dd>` +
        `<dd class="ahcf-muted">${escapeHtml(formatUtc(p.measuredAt) ?? '')}</dd>`,
    )
    .join('');
  const notes = [];
  const meta = row.meta;
  if (meta) {
    const s = meta.status;
    const st = [
      s.buildOk === undefined ? '' : `build ${s.buildOk ? 'ok' : 'failed'}`,
      s.testsRan === undefined ? '' : s.testsRan ? `tests ran${s.testsPassed === false ? ', some failed' : ''}` : 'tests did not run to a verdict',
    ].filter(Boolean);
    if (st.length) notes.push(`Last probe: ${escapeHtml(st.join(', '))}.`);
    if (meta.bottlenecks.length) {
      notes.push(
        `Largest in the work directory: ${meta.bottlenecks.map(b => `${escapeHtml(b.label)} ${escapeHtml(formatBytes(b.bytes))}`).join(', ')}.`,
      );
    }
  }
  for (const r of row.regressions) {
    notes.push(
      `Grew: ${escapeHtml(figureLabel(r.figure))} ${escapeHtml(formatBytes(r.from))} → ${escapeHtml(formatBytes(r.to))} (+${escapeHtml(Math.round(r.pct))} %) since <code>${escapeHtml(shortCommit(r.fromCommit))}</code>.`,
    );
  }
  if (row.freshness.reasons.length) notes.push(`${escapeHtml(row.freshness.state)}: ${escapeHtml(row.freshness.reasons.join('; '))}.`);
  if (row.freshness.state !== 'fresh') notes.push(`Measure it: <code>${escapeHtml(measureCommand(row))}</code>`);
  const tierLines = state.tiers
    .map(t => {
      const f = fitOf(row, t.id);
      return `${escapeHtml(t.name)}: ${escapeHtml(f?.verdict ?? 'unmeasured')}`;
    })
    .join(' · ');
  notes.push(`<span class="ahcf-muted">${tierLines}</span>`);
  return (
    `<tr class="ahcf-detail" data-detail="${escapeHtml(row.key)}"><td colspan="${span}">` +
    (figures ? `<dl>${figures}</dl>` : '') +
    notes.map(n => `<p>${n}</p>`).join('') +
    developSetHtml(row, state) +
    `</td></tr>`
  );
}

/** @param {PanelState} state */
function tableHtml(state) {
  const all = visibleRows(state);
  const rows = all.slice(0, state.limit);
  const tier = selectedTier(state);
  const sortHead = (/** @type {string} */ key, /** @type {string} */ label, num = false) => {
    const on = state.sort.key === key;
    const arrow = on ? (state.sort.dir === 'asc' ? ' ↑' : ' ↓') : '';
    return `<th scope="col"${num ? ' class="ahcf-num"' : ''} aria-sort="${on ? (state.sort.dir === 'asc' ? 'ascending' : 'descending') : 'none'}"><button type="button" data-ah-action="${ACTIONS.sort}:${key}">${label}${arrow}</button></th>`;
  };
  const head =
    sortHead('repo', 'Repository') +
    sortHead('freshness', 'Data') +
    sortHead('bundle', 'Bundle', true) +
    sortHead('disk', 'Disk need', true) +
    sortHead('memory', 'RAM build / test', true) +
    `<th scope="col">Tiers</th>` +
    sortHead('verdict', escapeHtml(tier?.name ?? 'Tier')) +
    `<th scope="col">Bottleneck</th>`;
  const span = 8;
  const body = rows
    .map(r => {
      const tr =
        `<tr data-repo="${escapeHtml(r.key)}" data-verdict="${escapeHtml(verdictOf(r, state))}" data-fresh="${escapeHtml(r.freshness.state)}">` +
        `<td title="${escapeHtml(r.key)}">${repoCell(r, state)}</td>` +
        `<td>${freshnessCell(r)}</td>` +
        `<td class="ahcf-num">${bundleCell(r)}</td>` +
        `<td class="ahcf-num">${diskCell(r)}</td>` +
        `<td class="ahcf-num">${memoryCell(r)}</td>` +
        `<td>${dotsCell(r, state)}</td>` +
        `<td>${selectedCell(r, state)}</td>` +
        `<td>${bottleneckCell(r, state)}</td>` +
        `</tr>`;
      return state.expanded === r.key ? tr + detailHtml(r, state, span) : tr;
    })
    .join('');
  const more =
    all.length > rows.length
      ? ` <button type="button" class="ahcf-chip" data-ah-action="${ACTIONS.more}:all">Show ${escapeHtml(Math.min(PAGE_ROWS, all.length - rows.length))} more</button>`
      : '';
  const shown =
    rows.length < state.rows.length
      ? `<p class="ahcf-note">Showing ${escapeHtml(rows.length)} of ${escapeHtml(state.rows.length)}.${more}</p>`
      : '';
  if (rows.length === 0) return `<p class="ahcf-note">No repository matches the filters.</p>`;
  return (
    `<div class="ahcf-scroll"><table class="ahcf-table"><thead><tr>${head}</tr></thead>` +
    `<tbody>${body}</tbody></table></div>${shown}`
  );
}

/** @param {PanelState} state */
function bodyHtml(state) {
  if (state.rows.length > 0) return tableHtml(state);
  if (state.status !== 'ready' || state.message) return '';
  return (
    `<p class="ahcf-note">No measurements yet. Measure a repository with ` +
    `<code>ah-cloud-fit measure --checkout &lt;path&gt; --build '&lt;command&gt;'</code>, ` +
    `or import a workspace baseline with <code>ah-cloud-fit import-baseline &lt;file&gt;</code>.</p>`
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
    `<section class="ahcf" data-ah-panel="${PANEL_ID}" data-ah-status="${escapeHtml(state.status)}">` +
    `<style>${STYLE}</style>` +
    `<header class="ahcf-head"><h3>Cloud fit</h3>${metaHtml(state)}</header>` +
    bannersHtml(state) +
    summaryHtml(state) +
    controlsHtml(state) +
    bodyHtml(state) +
    `</section>`
  );
}

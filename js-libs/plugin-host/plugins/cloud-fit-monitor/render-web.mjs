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
 * Styling: the fragment is built on the Extension Page Kit
 * (specs/Design-System/UI-Kit.md § The Extension Page Kit), as the promotion
 * monitor's (`../promotion-monitor/render-web.mjs`): its root carries
 * `ah-kit`, every control is a kit class, the tones are the kit's nine states
 * (`verdictTone`, `FRESH_TONE`), and one small `<style>` block, scoped under
 * `.ahcf`, holds only the layout the kit lacks, reading `--ah-*` tokens only
 * (see `STYLE`); so the panel follows every theme, live. Every string from a record is escaped; only an `https:` URL becomes a link.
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

/**
 * The panel's own rules: only the layout the kit lacks (specs/Design-System/UI-Kit.md
 * § The Extension Page Kit), reading `--ah-*` tokens only. Every control,
 * surface, colour and type size is the kit's: the panel is an `ah-panel`, the
 * filters `ah-chip`s in `ah-toolbar`s, the verdict bar and the overlap bars
 * `ah-stacked-bar`s, the tier box and the develop set `ah-card`s, the table an
 * `ah-table` (sortable headers by `aria-sort`, expandable rows by
 * `aria-expanded` and `tr.ah-detail`) in an `ah-scroll-x` box, the status
 * marks `ah-dot`s and `ah-callout`s. What stays: the inline headline figure,
 * the dot before a verdict, the tier dots and their selection ring, the
 * rental calculator's inline fields, the breakdown's grid, the develop set's
 * sibling grid and its checkbox buttons, and the narrow-box layout. Lengths
 * are literal (a plugin reads no WebUI spacing token).
 */
const STYLE = [
  // The headline figure, a sentence ("3 do not fit … of 12 repositories")
  // whose number is drawn as the kit draws a headline figure (`ah-kpi-strip`).
  `.ahcf-figure{display:flex;flex-wrap:wrap;align-items:baseline;gap:8px;color:var(--ah-text-secondary)}`,
  `.ahcf-figure b{color:var(--ah-heading);font-size:var(--ah-text-2xl);font-weight:700;line-height:1.2;font-variant-numeric:tabular-nums}`,
  `.ahcf-second{color:var(--ah-text-secondary)}`,
  `.ahcf-num{text-align:right;font-variant-numeric:tabular-nums}`,
  `.ahcf-banner{display:flex;align-items:center;gap:6px}`,
  // A verdict or freshness: a dot before the word.
  `.ahcf-verdict>.ah-dot{margin-right:6px}`,
  // The tier box's lines and the rental calculator's inline fields.
  `.ahcf-tierbox{display:flex;flex-direction:column;gap:8px}`,
  `.ahcf-tierbox>*{margin:0}`,
  // Data notes in a full-width panel (the tier's billing, the prices' fine
  // print, a row's breakdown, the develop set's totals), not prose: they take
  // the panel's width rather than the kit's 72-character measure.
  `.ahcf-tierbox p,.ahcf-devset p,.ahcf .ah-detail p{max-width:none}`,
  `.ahcf-tierspec b{margin-right:4px;color:var(--ah-heading)}`,
  `.ahcf-rent label{display:inline-flex;align-items:center;gap:6px;margin:0}`,
  `.ahcf-rent input{width:72px;margin:0}`,
  `.ahcf-renttable{margin:0}`,
  // One dot per tier; the selected tier's ringed.
  `.ahcf-dots{display:inline-flex;gap:4px}`,
  `.ahcf-dots .ahcf-sel{outline:1px solid var(--ah-text-secondary);outline-offset:2px}`,
  // The table scrolls inside the panel both ways.
  `.ahcf-scroll{overflow:auto;max-height:640px}`,
  `.ahcf table{white-space:nowrap}`,
  // A dense table, as the Analytics tiles draw theirs (the kit has no dense
  // variant): the kit's small type and 8 px cells, the outer columns flush
  // with the panel's content edge.
  `.ahcf table{font-size:var(--ah-text-xs)}`,
  `.ahcf th,.ahcf td{padding:6px 8px}`,
  `.ahcf th:first-child,.ahcf td:first-child{padding-left:0}`,
  `.ahcf th:last-child,.ahcf td:last-child{padding-right:0}`,
  // The breakdown under an expanded row: figures in a four-column grid.
  `.ahcf .ah-detail dl{display:grid;grid-template-columns:repeat(4,max-content);column-gap:16px;row-gap:2px;margin:0 0 8px}`,
  `.ahcf .ah-detail dd{margin:0}`,
  `.ahcf .ah-detail p{margin:0 0 4px}`,
  // The develop set: siblings in a grid (name, overlap bar, what it adds, its parts).
  `.ahcf-devset{display:flex;flex-direction:column;gap:6px;margin:8px 0}`,
  `.ahcf-devset>*{margin:0}`,
  `.ahcf-sibs{display:grid;grid-template-columns:max-content minmax(96px,192px) max-content 1fr;align-items:center;gap:4px 12px;margin:0;padding:0;list-style:none}`,
  `.ahcf-sibs li{display:contents}`,
  `.ahcf-sibs .ah-stacked-bar{margin:0}`,
  // A sibling's checkbox: a button (the plugin holds the state, `aria-checked`).
  `.ahcf-check{justify-content:flex-start;height:auto;padding:0;border:0;background:none;font-family:var(--ah-font-mono)}`,
  `.ahcf-check:not(:disabled):hover{background:none;color:var(--ah-brand)}`,
  `.ahcf-box{display:inline-block;width:12px;height:12px;border:1px solid var(--ah-border);border-radius:var(--ah-radius-sm);text-align:center;line-height:12px}`,
  `.ahcf-check[aria-checked="true"] .ahcf-box{border-color:var(--ah-brand);background:var(--ah-brand-light)}`,
  `.ahcf-key{display:inline-flex;align-items:center;gap:4px;margin-right:12px}`,
  // A panel narrower than the WebUI's `md` breakpoint (48rem): the pinned
  // repository column narrows to a truncated name with an edge the other
  // columns scroll under; the grids take fewer columns.
  `@container ah-panel (max-width: 48rem){` +
    `.ahcf table th:first-child,.ahcf table td:first-child{border-right:1px solid var(--ah-border-quiet)}` +
    `.ahcf table td:first-child{max-width:128px;overflow:hidden;text-overflow:ellipsis}` +
    `.ahcf .ah-detail dl{grid-template-columns:max-content max-content}` +
    `.ahcf-sibs{grid-template-columns:max-content 1fr max-content}` +
    `.ahcf-sibs .ahcf-sibnote{grid-column:1 / -1}` +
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

const DASH = '<span class="ah-muted">—</span>';

/** @param {string} tone */
const dot = tone => `<span class="ah-dot ah-tone-${tone}" aria-hidden="true"></span>`;

/** @param {number | null} n */
const bytesCell = n => (n === null ? DASH : escapeHtml(formatBytes(n)));

/** @param {string} tone @param {string} role @param {string} text already escaped */
const banner = (tone, role, text) =>
  `<p class="ah-callout ah-tone-${tone} ahcf-banner" role="${role}"><span class="ah-dot" aria-hidden="true"></span>${text}</p>`;

/** A size in GiB with one decimal (the need-of-capacity cell). @param {number} n */
const gib = n => `${(n / GIB).toFixed(1)}`;

// ---- parts -------------------------------------------------------------------------

/** @param {PanelState} state */
function metaHtml(state) {
  const parts = [];
  const at = formatUtc(state.refreshedAt);
  parts.push(
    at
      ? `<span class="ah-nowrap">refreshed <time datetime="${escapeHtml(state.refreshedAt)}">${escapeHtml(at)}</time></span>`
      : 'not refreshed yet',
  );
  const next = formatUtc(state.nextRefreshAt);
  if (next) {
    parts.push(
      `<span class="ah-nowrap" data-ah-next-refresh>next <time datetime="${escapeHtml(state.nextRefreshAt)}">${escapeHtml(next.slice(11))}</time></span>`,
    );
  }
  if (state.ingest) {
    const i = state.ingest;
    parts.push(
      `<span class="ah-nowrap" data-ah-ingest title="${escapeHtml(`last ingest ${formatUtc(i.at) ?? ''}`)}">ingested ${escapeHtml(i.records)} records from ${escapeHtml(i.files)} files${i.rejected ? `, ${escapeHtml(i.rejected)} rejected` : ''}</span>`,
    );
  }
  return `<span class="ah-panel-meta">${parts.join(' · ')}</span>`;
}

/** @param {PanelState} state */
function bannersHtml(state) {
  if (state.status === 'loading') return banner('active', 'status', escapeHtml(state.message ?? 'Reading the measurements…'));
  if (state.status === 'error') return banner('error', 'alert', escapeHtml(state.message ?? 'Reading the measurements failed.'));
  return state.message ? banner('neutral', 'status', escapeHtml(state.message)) : '';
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
    `<div class="ah-stack">` +
    `<p class="ahcf-figure"><b>${escapeHtml(over)}</b><span>do not fit ${escapeHtml(tier?.name ?? '')}</span>` +
    `<span class="ahcf-second">of ${escapeHtml(state.rows.length)} repositories` +
    (need > 0 ? ` · ${escapeHtml(need)} need a measurement` : '') +
    `</span></p>` +
    `<div class="ah-stacked-bar" role="img" aria-label="${escapeHtml(`${tier?.name ?? ''}: ${label}`)}">` +
    counts
      .map(
        c =>
          `<span class="ah-tone-${verdictTone(c.key)}" style="flex-grow:${escapeHtml(c.count)}" title="${escapeHtml(`${c.key} ${c.count}`)}"></span>`,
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
    `<button type="button" class="ah-chip" data-ah-action="${escapeHtml(action)}" aria-pressed="${on}"` +
    (title ? ` title="${escapeHtml(title)}"` : '') +
    `>${label}${n === undefined ? '' : ` <span class="ah-muted">${escapeHtml(n)}</span>`}</button>`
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
    return `<tr data-provider="${provider}"><th scope="row">${provider}</th><td colspan="3" class="ah-muted">no listed server is large enough</td></tr>`;
  return (
    `<tr data-provider="${provider}"><th scope="row">${provider}</th><td>${escapeHtml(server)}</td>` +
    `<td class="num" data-rent="monthly">${money(est.monthly, cur)}/mo</td>` +
    `<td class="num ah-muted" data-rent="hourly">${money(est.hourly, cur)}/h${vms > 1 ? ' per VM' : ''}</td></tr>`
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
    `<label>${label} <input type="number" data-ah-model="${model}" min="${r.min}" max="${r.max}" step="1" value="${value}" aria-label="${label}"></label>`;
  return (
    `<section class="ah-card ahcf-tierbox" data-tier="${escapeHtml(tier.id)}" aria-label="Selected tier" aria-live="polite">` +
    `<p class="ahcf-tierspec ah-mono ahcf-second"><b>${escapeHtml(tier.name)}</b> ${escapeHtml(tierSpecs(tier))}</p>` +
    (tier.billing
      ? `<p class="ahcf-billing ahcf-second"><span class="ah-muted">LLM provider</span> ${escapeHtml(tier.billing)}</p>`
      : '') +
    `<div class="ah-toolbar ahcf-rent"><span class="ah-muted">Renting a similar server</span>` +
    num(RENT_HOURS_MODEL, state.rentHours, RENT_HOURS, 'hours a day') +
    num(RENT_VMS_MODEL, state.rentVms, RENT_VMS, 'concurrent VMs') +
    `</div><table class="ah-table ahcf-renttable"><tbody>` +
    rentRow('Hetzner', hzServer, est.hetzner, 'EUR', est.vms) +
    rentRow('AWS', awsServer, est.aws, 'USD', est.vms) +
    `</tbody></table>` +
    `<p class="ah-muted">Prices of ${PRICED_ON}, excl. VAT: Hetzner Cloud cost-optimized, EU (EUR; servers listed as unavailable that day; volumes ${money(HETZNER_VOLUME_EUR_GB_MONTH, 'EUR')}/GB-mo from secondary sources) and AWS EC2 on-demand Linux, us-east-1 (USD; gp3 ${money(AWS_GP3_USD_GB_MONTH, 'USD')}/GB-mo). ` +
    `${Math.round(est.hours)} h of use a month per VM: Hetzner bills a server until it is deleted, AWS a stopped instance's volume; storage counts the whole month.</p>` +
    `</section>`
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
    `<div class="ah-stack">` +
    `<nav class="ah-toolbar" aria-label="Cloud tier"><span class="ah-muted">tier</span>${tiers}</nav>` +
    tierBoxHtml(state) +
    `<nav class="ah-toolbar" aria-label="Filter by verdict"><span class="ah-muted">verdict</span>${verdicts}</nav>` +
    `<nav class="ah-toolbar" aria-label="Filter by freshness"><span class="ah-muted">data</span>${fresh}` +
    `<input type="search" data-ah-model="${SEARCH_MODEL}" value="${escapeHtml(state.search)}" placeholder="search repositories" aria-label="Search repositories"></nav>` +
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
        ? ` <span class="ah-muted">${escapeHtml(f.behind)} behind</span>`
        : ' <span class="ah-muted">tip not read</span>';
  return `<span class="ahcf-verdict ah-mono ahcf-second" title="${escapeHtml(title)}">${dot(FRESH_TONE[f.state])}${escapeHtml(f.state)}</span>${extra}`;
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
      .map(({ t, v }) => `<i class="ah-dot ah-tone-${verdictTone(v)}${t.id === state.tier ? ' ahcf-sel' : ''}"></i>`)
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
    `<span class="ahcf-verdict ah-mono ahcf-second" data-verdict="${escapeHtml(v)}" title="${escapeHtml(VERDICT_HINT[v])}">${dot(verdictTone(v))}${escapeHtml(v)}</span>` +
    (parts.length ? ` <span class="ah-muted">${escapeHtml(parts.join(' · '))} GiB</span>` : '')
  );
}

/** @param {Row} row @param {PanelState} state */
function bottleneckCell(row, state) {
  const b = fitOf(row, state.tier)?.bottleneck;
  if (!b) return DASH;
  return `<span class="ahcf-second">${escapeHtml(b.label)} ${escapeHtml(formatBytes(b.bytes))}</span> <span class="ah-muted">${escapeHtml(b.dimension)}</span>`;
}

/** @param {Row} row */
function bundleCell(row) {
  const b = bundleSize(row);
  if (b.unpacked === null && b.compressed === null) return DASH;
  return `${bytesCell(b.unpacked)} <span class="ah-muted">/ ${escapeHtml(formatBytes(b.compressed))}</span>`;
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
  return `${bytesCell(m.build)} <span class="ah-muted">/</span> ${bytesCell(m.test)}`;
}

/** The repository cell: its name as the expand toggle, and a link when the URL is https. @param {Row} row @param {PanelState} state */
function repoCell(row, state) {
  const open = state.expanded === row.key;
  const name =
    `<button type="button" data-ah-action="${escapeHtml(`${ACTIONS.expand}:${row.key}`)}" aria-expanded="${open}">` +
    `${escapeHtml(row.repo)}</button>`;
  const scope = row.scope ? ` <span class="ah-muted">${escapeHtml(row.scope)}</span>` : '';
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
  const open = `<section class="ah-card ahcf-devset" data-devset="${escapeHtml(row.key)}" aria-label="Develop set and dependency overlap">`;
  if (!ds) {
    return (
      open +
      head +
      `<p class="ah-muted" data-devset-missing>No dev shell closure is recorded for ${escapeHtml(row.repo)}, so what its siblings would add is not known. ` +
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
          `<span class="ah-stacked-bar" aria-hidden="true"></span><span class="ahcf-num ah-muted">—</span>` +
          `<span class="ah-muted ahcf-sibnote">no dev shell closure recorded</span></li>`
        );
      }
      const pct = (/** @type {number} */ n) => (s.shellBytes > 0 ? ((100 * n) / s.shellBytes).toFixed(1) : '0');
      const seg = (/** @type {number} */ n, /** @type {string} */ tone, /** @type {string} */ what) =>
        n > 0
          ? `<span class="ah-tone-${tone}" style="flex-grow:${pct(n)}" title="${escapeHtml(`${what} ${formatBytes(n)}`)}"></span>`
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
        `<span class="ah-stacked-bar" aria-hidden="true">` +
        seg(s.shared, 'success', 'shared') +
        seg(s.drift, 'warning', 'pin drift') +
        seg(s.unique, 'error', 'new') +
        `</span>` +
        `<span class="ahcf-num" data-overlap="delta" title="${s.checked ? 'unchecking it removes this' : 'checking it adds this'}">${escapeHtml(plus(s.delta))}</span>` +
        `<span class="ah-muted ahcf-sibnote" data-overlap="parts">${escapeHtml(parts.join(' · ') + top)}</span></li>`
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
      `<span class="ahcf-verdict ah-mono ahcf-second" title="${escapeHtml(VERDICT_HINT[fit.verdict])}">${dot(verdictTone(fit.verdict))}${escapeHtml(fit.verdict)}</span>` +
      (need === null
        ? ''
        : ` <span class="ah-muted">disk ${fit.disk.need === null ? '≥ ' : ''}${escapeHtml(formatBytes(need))} of ${escapeHtml(formatBytes(fit.disk.capacity))}, ` +
          `${left !== null && left >= 0 ? `${escapeHtml(formatBytes(left))} left` : `${escapeHtml(formatBytes(-(left ?? 0)))} over`}</span>`) +
      `</p>`;
  }
  const legend =
    `<p class="ah-muted"><span class="ahcf-key">${dot('success')}shared: already in the set, adds 0 B</span>` +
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
      : `<p class="ah-muted">No direct sibling dependency is recorded for ${escapeHtml(row.repo)}.</p>`) +
    `</section>`
  );
}

/** The breakdown under an expanded row. @param {Row} row @param {PanelState} state @param {number} span */
function detailHtml(row, state, span) {
  const figures = Object.entries(row.figures)
    .map(
      ([k, p]) =>
        `<dt>${escapeHtml(figureLabel(k))}</dt><dd class="ahcf-num">${escapeHtml(formatBytes(p.value))}</dd>` +
        `<dd class="ah-muted">${escapeHtml(p.provenance)} @ <code>${escapeHtml(shortCommit(p.commit))}</code></dd>` +
        `<dd class="ah-muted">${escapeHtml(formatUtc(p.measuredAt) ?? '')}</dd>`,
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
  notes.push(`<span class="ah-muted">${tierLines}</span>`);
  return (
    `<tr class="ah-detail" data-detail="${escapeHtml(row.key)}"><td colspan="${span}">` +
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
    // The kit draws the arrow from `aria-sort` (`ah-table` sortable header).
    return `<th scope="col"${num ? ' class="num"' : ''} aria-sort="${on ? (state.sort.dir === 'asc' ? 'ascending' : 'descending') : 'none'}"><button type="button" data-ah-action="${ACTIONS.sort}:${key}">${label}</button></th>`;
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
        // An expandable row (`ah-table`): the kit draws the toggle's chevron
        // from `aria-expanded`.
        `<tr data-repo="${escapeHtml(r.key)}" data-verdict="${escapeHtml(verdictOf(r, state))}" data-fresh="${escapeHtml(r.freshness.state)}" aria-expanded="${state.expanded === r.key}">` +
        `<td class="ah-mono" title="${escapeHtml(r.key)}">${repoCell(r, state)}</td>` +
        `<td>${freshnessCell(r)}</td>` +
        `<td class="num">${bundleCell(r)}</td>` +
        `<td class="num">${diskCell(r)}</td>` +
        `<td class="num">${memoryCell(r)}</td>` +
        `<td>${dotsCell(r, state)}</td>` +
        `<td>${selectedCell(r, state)}</td>` +
        `<td>${bottleneckCell(r, state)}</td>` +
        `</tr>`;
      return state.expanded === r.key ? tr + detailHtml(r, state, span) : tr;
    })
    .join('');
  const more =
    all.length > rows.length
      ? ` <button type="button" class="ah-chip" data-ah-action="${ACTIONS.more}:all">Show ${escapeHtml(Math.min(PAGE_ROWS, all.length - rows.length))} more</button>`
      : '';
  const shown =
    rows.length < state.rows.length
      ? `<p class="ah-muted">Showing ${escapeHtml(rows.length)} of ${escapeHtml(state.rows.length)}.${more}</p>`
      : '';
  if (rows.length === 0) return `<p class="ah-empty">No repository matches the filters.</p>`;
  return (
    `<div class="ah-scroll-x ahcf-scroll"><table class="ah-table"><thead><tr>${head}</tr></thead>` +
    `<tbody>${body}</tbody></table></div>${shown}`
  );
}

/** @param {PanelState} state */
function bodyHtml(state) {
  if (state.rows.length > 0) return tableHtml(state);
  if (state.status !== 'ready' || state.message) return '';
  return (
    `<p class="ah-empty">No measurements yet. Measure a repository with ` +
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
    `<section class="ah-kit ah-panel ahcf" data-ah-panel="${PANEL_ID}" data-ah-status="${escapeHtml(state.status)}">` +
    `<style>${STYLE}</style>` +
    `<header class="ah-panel-head"><h3>Cloud fit</h3>${metaHtml(state)}</header>` +
    bannersHtml(state) +
    summaryHtml(state) +
    controlsHtml(state) +
    bodyHtml(state) +
    `</section>`
  );
}

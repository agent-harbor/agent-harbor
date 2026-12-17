// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The cloud-fit panel's TUI rendering: one ANSI frame for a box of `cols` x
 * `rows` cells, composited by the TUI into its Analytics band, laid out for
 * the box the host reports (PF-AREQ3).
 *
 * Wide box (at least {@link WIDE_MIN_COLS} columns): a title line (count,
 * selected tier, last refresh), the verdict counts for the selected tier and
 * how many need a measurement, the selected tier's hardware and what renting
 * a similar server costs when space permits, then the most constrained repositories one per line, and a last
 * line saying how many did not fit. Narrow box: the title, the counts
 * (wrapped) and the tier's hardware when a line is left. specs/Workspace-Cloud-Fit-Monitor.md § Panel.
 *
 * Colours are the 16 standard SGR colours (ECMA-48 § 8.3.117), never
 * truecolour, so the terminal's palette decides the shades. Every text from a
 * record is stripped of control characters before it is placed, so a name
 * cannot inject an escape sequence. Lines are CRLF-separated and never wider
 * than the box.
 *
 * Pure: `renderTui(state, box)` returns a string and reads nothing else.
 */

import { formatBytes, tierSpecParts } from './fit.mjs';
import { PRICED_ON, estimate, money, rentalFor } from './pricing.mjs';
import {
  developSetOf,
  FRESH_TONE,
  bundleSize,
  diskOf,
  formatUtc,
  memoryOf,
  needingMeasurement,
  selectedTier,
  verdictCounts,
  verdictOf,
  verdictTone,
  visibleRows,
} from './panel-state.mjs';

/** @typedef {import('./panel-state.mjs').PanelState} PanelState */
/** @typedef {import('./panel-state.mjs').Row} Row */
/** @typedef {{ cols: number, rows: number }} TuiBox */
/** @typedef {{ text: string, sgr?: string }} Segment */

/** Below this many columns a repository line does not fit; only counts are drawn. */
export const WIDE_MIN_COLS = 60;

/** The box when none is passed: an 80-column terminal's Analytics band. */
export const DEFAULT_TUI_BOX = Object.freeze({ cols: 78, rows: 6 });

const ESC = '\u001b';

const TONE_SGR = Object.freeze({
  error: '31',
  warning: '33',
  success: '32',
  active: '36',
  plain: '39',
  quiet: '90',
});

/** @param {string} tone */
const sgrOf = tone => TONE_SGR[/** @type {keyof typeof TONE_SGR} */ (tone)] ?? '39';

/** Short verdict names for the narrow columns. */
const VERDICT_SHORT = Object.freeze({
  'does-not-fit': 'NO-FIT',
  'fits-with-tuning': 'TIGHT',
  incomplete: 'PARTIAL',
  fits: 'FITS',
  unmeasured: 'NONE',
});

/**
 * Drop control characters (ESC included) from text placed in the frame.
 *
 * @param {unknown} s
 */
export function stripControls(s) {
  // eslint-disable-next-line no-control-regex
  return String(s).replace(/[\u0000-\u001f\u007f-\u009f]/g, '');
}

/**
 * Lay segments out on one line of at most `cols` cells, cutting the last one
 * that does not fit with an ellipsis; each coloured segment is reset at its
 * end. Widths are counted in code points (names and this module's ASCII).
 *
 * @param {Segment[]} segments
 * @param {number} cols
 */
export function fitLine(segments, cols) {
  let used = 0;
  let out = '';
  for (const seg of segments) {
    const chars = [...stripControls(seg.text)];
    if (chars.length === 0) continue;
    let text = chars.join('');
    let cut = false;
    if (used + chars.length > cols) {
      const room = cols - used;
      if (room <= 0) break;
      text = `${chars.slice(0, room - 1).join('')}…`;
      cut = true;
    }
    out += seg.sgr ? `${ESC}[${seg.sgr}m${text}${ESC}[0m` : text;
    used += [...text].length;
    if (cut) break;
  }
  return out;
}

/** @param {Segment[]} segs */
const widthOf = segs => segs.reduce((w, s) => w + [...stripControls(s.text)].length, 0);

/** @param {PanelState} state @param {number} cols @returns {Segment[]} */
function titleLine(state, cols) {
  const tier = selectedTier(state)?.name ?? '';
  const at = formatUtc(state.refreshedAt);
  const n = state.rows.length;
  const forms = at
    ? [
        [`${n} repos`, tier, `refreshed ${at}`],
        [`${n} repos`, tier, at.slice(11)],
        [String(n), tier, at.slice(11)],
      ]
    : [[`${n} repos`, tier, 'not refreshed yet']];
  const line = (/** @type {string[]} */ meta) => [
    { text: 'Cloud fit', sgr: '1' },
    { text: `  ${meta.join(' · ')}`, sgr: '90' },
  ];
  return forms.map(line).find(s => widthOf(s) <= cols) ?? line(/** @type {string[]} */ (forms[forms.length - 1]));
}

/**
 * The selected tier's hardware envelope on one line: the whole envelope when
 * it fits, else without the note, else cut with an ellipsis.
 *
 * @param {PanelState} state @param {number} cols @returns {Segment[] | null}
 */
function tierSpecLine(state, cols) {
  const tier = selectedTier(state);
  if (!tier) return null;
  const parts = tierSpecParts(tier);
  const forms = [parts, parts.slice(0, 3)].map(p => [{ text: p.join(' · '), sgr: '36' }]);
  return forms.find(s => widthOf(s) <= cols) ?? /** @type {Segment[]} */ (forms[0]);
}

/**
 * What renting a similar server costs a month, at the viewer's hours a day
 * and VMs: with the plans when that fits, else without them, else cut.
 *
 * @param {PanelState} state @param {number} cols @returns {Segment[] | null}
 */
function rentLine(state, cols) {
  const tier = selectedTier(state);
  if (!tier) return null;
  const rental = rentalFor(tier);
  const est = estimate(rental, state.rentHours, state.rentVms);
  const use = `${est.hoursPerDay} h/day × ${est.vms}`;
  const hz = est.hetzner ? money(est.hetzner.monthly, 'EUR') : '—';
  const aws = est.aws ? money(est.aws.monthly, 'USD') : '—';
  const hzPlan = rental.hetzner ? ` ${rental.hetzner.plan.name}` : '';
  const awsPlan = rental.aws ? ` ${rental.aws.instance.name}` : '';
  const forms = [
    `rent ${use}: Hetzner${hzPlan} ${hz}/mo · AWS${awsPlan} ${aws}/mo (${PRICED_ON})`,
    `rent ${use}: Hetzner ${hz}/mo · AWS ${aws}/mo`,
  ].map(t => [{ text: t, sgr: '90' }]);
  return forms.find(f => widthOf(f) <= cols) ?? /** @type {Segment[]} */ (forms[1]);
}

/**
 * The expanded repository's develop set, once the viewer has checked a
 * sibling in the web panel: its size, what the siblings add, and the
 * selected tier's verdict with it; without the names when narrow.
 *
 * @param {PanelState} state @param {number} cols @returns {Segment[] | null}
 */
function developSetLine(state, cols) {
  const row = state.expanded ? state.rows.find(r => r.key === state.expanded) : undefined;
  const ds = row ? developSetOf(state, row) : null;
  if (!row || !ds || ds.overlap.checked.length === 0) return null;
  const { overlap: o, fit } = ds;
  const names = o.siblings.filter(s => s.checked).map(s => s.repo).join(' ');
  const size = `${formatBytes(o.total.bytes)} (+${formatBytes(o.added.bytes)})`;
  /** @type {Segment[]} */
  const verdict = fit
    ? [{ text: ' → ' }, { text: VERDICT_SHORT[fit.verdict] ?? fit.verdict, sgr: sgrOf(verdictTone(fit.verdict)) }]
    : [];
  const name = stripControls(row.repo);
  const forms = [
    [{ text: `dev set ${name} + ${stripControls(names)}: ${size}`, sgr: '90' }, ...verdict],
    [{ text: `dev set ${name} +${o.checked.length}: ${size}`, sgr: '90' }, ...verdict],
  ];
  return forms.find(f => widthOf(f) <= cols) ?? /** @type {Segment[]} */ (forms[1]);
}

/** @param {PanelState} state @returns {Segment[][]} */
function bannerLines(state) {
  if (state.status === 'loading') return [[{ text: state.message ?? 'Reading the measurements…', sgr: TONE_SGR.active }]];
  if (state.status === 'error') return [[{ text: state.message ?? 'Reading the measurements failed.', sgr: TONE_SGR.error }]];
  return state.message ? [[{ text: state.message, sgr: TONE_SGR.quiet }]] : [];
}

/** @param {PanelState} state @returns {Segment[][]} */
function countGroups(state) {
  const groups = verdictCounts(state).map(({ key, count }) => [
    { text: VERDICT_SHORT[/** @type {keyof typeof VERDICT_SHORT} */ (key)] ?? key, sgr: sgrOf(verdictTone(key)) },
    { text: ` ${count}` },
  ]);
  const need = needingMeasurement(state).length;
  if (need > 0) groups.push([{ text: 'measure', sgr: TONE_SGR.warning }, { text: ` ${need}` }]);
  return groups;
}

/**
 * Pack segment groups onto at most `maxLines` lines of `cols` cells, never
 * splitting a group; the last line ends in an ellipsis when some were left.
 *
 * @param {Segment[][]} groups
 * @param {number} cols
 * @param {number} maxLines
 */
function packGroups(groups, cols, maxLines) {
  /** @type {Segment[][]} */
  const lines = [];
  /** @type {Segment[]} */
  let line = [];
  let width = 0;
  for (const g of groups) {
    const w = widthOf(g);
    if (line.length > 0 && width + 2 + w > cols) {
      lines.push(line);
      line = [];
      width = 0;
    }
    if (line.length > 0) {
      line.push({ text: '  ' });
      width += 2;
    }
    line.push(...g);
    width += w;
  }
  if (line.length > 0) lines.push(line);
  if (lines.length > maxLines) {
    const kept = lines.slice(0, maxLines);
    kept[maxLines - 1]?.push({ text: ' …' });
    return kept;
  }
  return lines;
}

/** @param {Row} row @param {PanelState} state @param {number} nameWidth @returns {Segment[]} */
function rowLine(row, state, nameWidth) {
  const v = verdictOf(row, state);
  const name = stripControls(row.repo);
  const b = bundleSize(row).unpacked;
  const d = diskOf(row);
  const m = memoryOf(row).peak;
  const f = row.freshness;
  return [
    { text: (VERDICT_SHORT[/** @type {keyof typeof VERDICT_SHORT} */ (v)] ?? v).padEnd(8), sgr: sgrOf(verdictTone(v)) },
    { text: ` ${name.padEnd(nameWidth)}` },
    { text: ` ${f.state === 'fresh' ? 'fresh' : f.state === 'stale' ? 'STALE' : 'none '}`, sgr: sgrOf(FRESH_TONE[f.state]) },
    { text: `  bundle ${formatBytes(b).padStart(9)}`, sgr: '90' },
    { text: `  disk ${(d.bytes === null ? '—' : `${d.known ? '' : '≥'}${formatBytes(d.bytes)}`).padStart(10)}`, sgr: '90' },
    { text: `  ram ${formatBytes(m).padStart(9)}`, sgr: '90' },
  ];
}

/**
 * The panel's TUI frame for a state and a box size.
 *
 * @param {PanelState} state
 * @param {TuiBox} [box]
 */
export function renderTui(state, box = DEFAULT_TUI_BOX) {
  const cols = Math.max(1, Math.floor(box.cols));
  const height = Math.max(1, Math.floor(box.rows));
  /** @type {Segment[][]} */
  const lines = [titleLine(state, cols), ...bannerLines(state)].slice(0, height);
  const left = () => height - lines.length;
  const groups = countGroups(state);
  // The tier's hardware goes below the counts when space permits: in a wide
  // box only while two lines stay for the repositories, in a narrow one when
  // a line is left after the counts. The rental summary follows it on the
  // same terms, keeping three lines for the repositories in a wide box.
  const spec = state.rows.length > 0 ? tierSpecLine(state, cols) : null;
  const rent = spec ? rentLine(state, cols) : null;
  // The develop set of the expanded repository, once a sibling is checked,
  // on the rental summary's terms.
  const devset = developSetLine(state, cols);
  if (cols < WIDE_MIN_COLS) {
    if (left() > 0) lines.push(...packGroups(groups, cols, Math.max(1, left() - (spec ? 1 : 0))));
    if (spec && left() > 0) lines.push(spec);
    if (rent && left() > 0) lines.push(rent);
    if (devset && left() > 0) lines.push(devset);
  } else {
    if (left() > 0 && groups.length > 0) lines.push(...packGroups(groups, cols, 1));
    if (spec && left() >= 3) lines.push(spec);
    if (rent && spec && left() >= 4) lines.push(rent);
    if (devset && left() >= 4) lines.push(devset);
    const rows = visibleRows(state);
    if (left() > 0 && rows.length > 0) {
      const fits = rows.length <= left() ? rows.length : left() - 1;
      const shown = rows.slice(0, fits);
      const nameWidth = Math.min(24, Math.max(0, ...shown.map(r => [...stripControls(r.repo)].length)));
      for (const r of shown) lines.push(rowLine(r, state, nameWidth));
      if (fits < rows.length) {
        lines.push([{ text: `+${rows.length - fits} more; the web panel lists every repository`, sgr: '90' }]);
      }
    } else if (left() > 0 && state.rows.length === 0 && state.status === 'ready' && !state.message) {
      lines.push([{ text: 'No measurements yet: ah-cloud-fit measure --checkout <path>', sgr: '90' }]);
    }
  }
  return lines.map(l => fitLine(l, cols)).join('\r\n');
}

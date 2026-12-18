// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion panel's TUI rendering: one ANSI frame for a box of `cols` x
 * `rows` cells, composited by the TUI into the Analytics screen's plugin band
 * (`crates/ah-tui/src/view/analytics_view.rs`: a 7-row band whose first row is
 * the container's tab strip, so a panel gets 6 rows and the band's width).
 *
 * Wide box: a title line (repositories, last refresh), the count per phase on
 * one line, then the most urgent repositories one per line, and a last line
 * saying how many did not fit. Narrow box (fewer than {@link WIDE_MIN_COLS}
 * columns): the title and the counts per phase, wrapped over the remaining
 * lines.
 *
 * Drawn with `ah-tui-kit` (specs/Design-System/UI-Kit.md § "`ah-tui-kit`: the
 * TUI side"): every segment takes one of the kit's tones (the phase tones of
 * `panel-state.mjs` are kit states, as on the web), which the kit writes as
 * the 16-colour SGR indices the TUI's compositor maps to its theme, so the
 * frame follows the TUI's theme and colour fallbacks. The kit strips control
 * characters from every text it places, so a repository or branch name cannot
 * inject an escape sequence, and cuts each line to the box's width by display
 * width. Lines are CRLF-separated and never wider than the box.
 *
 * Pure: `renderTui(state, box)` returns a string and reads nothing else.
 */

import { line as fitLine, seg, segmentsWidth, stripControls } from '../../src/tui-kit.ts';
import {
  PHASE_SHORT,
  toneOf,
  checksVerdict,
  formatAge,
  formatUtc,
  phaseCounts,
  phaseKey,
  stabilisationAgeHours,
  visibleRows,
} from './panel-state.mjs';

/** @typedef {import('./panel-state.mjs').PanelState} PanelState */
/** @typedef {import('./panel-state.mjs').Row} Row */
/** @typedef {{ cols: number, rows: number }} TuiBox */
/** @typedef {import('../../src/tui-kit.ts').Segment} Segment */
/** @typedef {import('../../src/tui-kit.ts').TuiTone} TuiTone */

/** Below this many columns a repository line does not fit; only counts are drawn. */
export const WIDE_MIN_COLS = 60;

/**
 * The box {@link renderTui} lays out for when its caller passes none: the
 * Analytics band of an 80-column terminal (the screen's border takes 2
 * columns, the tab strip 1 of the band's 7 rows). The plugin itself always
 * passes a box: the one the host last reported (PF-AREQ3), else its `minSize`
 * (`index.mjs`); the StoryBook stories pass the band sizes they show.
 */
export const DEFAULT_TUI_BOX = Object.freeze({ cols: 78, rows: 6 });

/** The tone of a phase key (a kit state, see `PHASE_TONE`). @param {string} key */
const phaseTone = key => /** @type {TuiTone} */ (toneOf(key));

/**
 * The title line: the repository count, the last refresh and the filter. The
 * last refresh must stay readable in a narrow box (PMON-M2: "the last refresh
 * time shown"), so the line takes the first of these forms that fits `cols`,
 * shortening the words around the time before the time itself: the full
 * `refreshed YYYY-MM-DD HH:MM UTC` followed by the next read's
 * `next HH:MM UTC` when the panel polls, the same without the next read, then `refreshed HH:MM UTC`, then
 * `HH:MM UTC` with the count as a bare number; the last form is cut if even it
 * does not fit.
 *
 * @param {PanelState} state
 * @param {number} cols
 * @returns {Segment[]}
 */
function titleLine(state, cols) {
  const at = formatUtc(state.refreshedAt);
  const next = formatUtc(state.nextRefreshAt);
  const n = state.rows.length;
  const filter = state.filter !== null ? [`filter ${state.filter}`] : [];
  /** @type {string[][]} */
  const forms = at
    ? [
        ...(next ? [[`${n} repos`, `refreshed ${at}`, `next ${next.slice(11)}`, ...filter]] : []),
        [`${n} repos`, `refreshed ${at}`, ...filter],
        [`${n} repos`, `refreshed ${at.slice(11)}`, ...filter],
        [`${n} repos`, at.slice(11), ...filter],
        [String(n), at.slice(11), ...filter],
      ]
    : [[`${n} repos`, 'not refreshed yet', ...filter]];
  const line = (/** @type {string[]} */ meta) => [
    seg('Promotions', 'heading'),
    seg(`  ${meta.join(' · ')}`, 'muted'),
  ];
  const fitting = forms.map(line).find(segs => segmentsWidth(segs) <= cols);
  return fitting ?? line(/** @type {string[]} */ (forms[forms.length - 1]));
}

/**
 * One line per thing the panel must say before its rows.
 *
 * @param {PanelState} state
 * @returns {Segment[][]}
 */
function bannerLines(state) {
  const out = [];
  if (state.status === 'loading') {
    out.push([seg(state.message ?? 'Reading GitHub and the hub…', 'active')]);
  } else if (state.status === 'forge-error') {
    out.push([seg(state.message ?? 'Reading GitHub failed.', 'error')]);
  } else if (state.message) {
    out.push([seg(state.message, 'muted')]);
  }
  if (state.hub === 'unreachable') {
    out.push([seg(`Hub${state.hubName ? ` ${state.hubName}` : ''} unreachable: sessions unknown`, 'warning')]);
  }
  return out;
}

/**
 * The counts per phase as segments `label N`, two spaces apart.
 *
 * @param {PanelState} state
 * @returns {Segment[][]} one segment group per phase
 */
function countGroups(state) {
  return phaseCounts(state.rows).map(({ key, count }) => [
    seg(PHASE_SHORT[/** @type {keyof typeof PHASE_SHORT} */ (key)] ?? key, phaseTone(key)),
    seg(` ${count}`),
  ]);
}

/**
 * Pack segment groups onto lines of `cols` cells, never splitting a group
 * across lines; returns at most `maxLines` lines, the last one ending in an
 * ellipsis when groups were left over.
 *
 * @param {Segment[][]} groups
 * @param {number} cols
 * @param {number} maxLines
 * @returns {Segment[][]}
 */
function packGroups(groups, cols, maxLines) {
  /** @type {Segment[][]} */
  const lines = [];
  /** @type {Segment[]} */
  let line = [];
  let width = 0;
  for (const g of groups) {
    const w = segmentsWidth(g);
    const sep = line.length > 0 ? 2 : 0;
    if (line.length > 0 && width + sep + w > cols) {
      lines.push(line);
      line = [];
      width = 0;
    }
    if (line.length > 0) {
      line.push(seg('  '));
      width += 2;
    }
    line.push(...g);
    width += w;
  }
  if (line.length > 0) lines.push(line);
  if (lines.length > maxLines) {
    const kept = lines.slice(0, maxLines);
    kept[maxLines - 1]?.push(seg(' …'));
    return kept;
  }
  return lines;
}

/**
 * A repository line: phase, name, ahead counts, the pull request and its
 * checks (or the stabilisation branch's age), and the owning session.
 *
 * @param {Row} row
 * @param {number} repoWidth
 * @returns {Segment[]}
 */
function rowLine(row, repoWidth) {
  const key = phaseKey(row);
  /** @type {Segment[]} */
  const segs = [
    seg(key.padEnd(20), phaseTone(key)),
    seg(` ${stripControls(row.repo).padEnd(repoWidth)}`),
  ];
  if (typeof row.agentsAhead === 'number') {
    segs.push(seg(` ahead ${String(row.agentsAhead).padStart(3)} dev ${String(row.devAhead ?? 0).padStart(2)}`, 'muted'));
  }
  if (row.pr) {
    const v = checksVerdict(row.pr.checks);
    segs.push(seg(`  #${row.pr.number}`));
    segs.push(seg(` ${row.pr.state === 'OPEN' ? v.label : String(row.pr.state).toLowerCase()}`, /** @type {TuiTone} */ (v.tone)));
  } else {
    const age = stabilisationAgeHours(row);
    if (age !== null) segs.push(seg(`  branch ${formatAge(age)}`, 'muted'));
  }
  const s = row.session;
  if (s) {
    segs.push(seg(`  ${s.window}`));
    // The kit's `waiting` tone: the warning colour in bold, a state that asks for the reader.
    if (s.awaitingInput) segs.push(seg(' AWAITING INPUT', 'waiting'));
  }
  return segs;
}

/**
 * The panel's TUI frame for a state and a box size.
 *
 * @param {PanelState} state
 * @param {TuiBox} [box]
 * @returns {string}
 */
export function renderTui(state, box = DEFAULT_TUI_BOX) {
  const cols = Math.max(1, Math.floor(box.cols));
  const height = Math.max(1, Math.floor(box.rows));
  /** @type {Segment[][]} */
  const lines = [titleLine(state, cols), ...bannerLines(state)].slice(0, height);

  const left = () => height - lines.length;
  const groups = countGroups(state);
  if (cols < WIDE_MIN_COLS) {
    if (left() > 0) lines.push(...packGroups(groups, cols, left()));
  } else {
    if (left() > 0 && groups.length > 0) lines.push(...packGroups(groups, cols, 1));
    const rows = visibleRows(state);
    if (left() > 0 && rows.length > 0) {
      const fits = rows.length <= left() ? rows.length : left() - 1;
      const shown = rows.slice(0, fits);
      const repoWidth = Math.min(28, Math.max(0, ...shown.map(r => [...stripControls(r.repo)].length)));
      for (const r of shown) lines.push(rowLine(r, repoWidth));
      if (fits < rows.length) {
        lines.push([seg(`+${rows.length - fits} more; the web panel lists every repository`, 'muted')]);
      }
    }
  }
  return lines.map(l => fitLine(l, cols)).join('\r\n');
}

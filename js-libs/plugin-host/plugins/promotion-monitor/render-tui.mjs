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
 * Colours are the standard 16-colour SGR indices (ECMA-48 § 8.3.117), never
 * truecolour, so the terminal's own palette (and the TUI's theme) decides the
 * shades. Every text taken from the state is stripped of control characters
 * before it is placed, so a repository or branch name cannot inject an escape
 * sequence. Lines are CRLF-separated and never wider than the box.
 *
 * Pure: `renderTui(state, box)` returns a string and reads nothing else.
 */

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
/** @typedef {{ text: string, sgr?: string }} Segment */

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

const ESC = '\u001b';

/** Each tone as an SGR foreground parameter (30-37 normal, 90 bright black). */
const TONE_SGR = Object.freeze({
  error: '31',
  attention: '35',
  warning: '33',
  active: '36',
  progress: '34',
  success: '32',
  plain: '39',
  quiet: '90',
});

/** @param {string} key */
function toneSgr(key) {
  const tone = toneOf(key);
  return TONE_SGR[/** @type {keyof typeof TONE_SGR} */ (tone)];
}

/**
 * Drop control characters (ESC included) from text placed in the frame.
 *
 * @param {unknown} s
 * @returns {string}
 */
export function stripControls(s) {
  // eslint-disable-next-line no-control-regex
  return String(s).replace(/[\u0000-\u001f\u007f-\u009f]/g, '');
}

/**
 * Lay segments out on one line of at most `cols` cells, cutting the last one
 * that does not fit and marking the cut with an ellipsis. Each coloured
 * segment is reset at its end, so no colour leaks into the next line.
 *
 * Widths are counted in code points: the texts are repository, branch, host
 * and window names plus this module's own ASCII, all one cell wide.
 *
 * @param {Segment[]} segments
 * @param {number} cols
 * @returns {string}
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
    { text: 'Promotions', sgr: '1' },
    { text: `  ${meta.join(' · ')}`, sgr: '90' },
  ];
  const width = (/** @type {Segment[]} */ segs) => segs.reduce((w, x) => w + [...x.text].length, 0);
  const fitting = forms.map(line).find(segs => width(segs) <= cols);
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
    out.push([{ text: state.message ?? 'Reading GitHub and the hub…', sgr: TONE_SGR.active }]);
  } else if (state.status === 'forge-error') {
    out.push([{ text: state.message ?? 'Reading GitHub failed.', sgr: TONE_SGR.error }]);
  } else if (state.message) {
    out.push([{ text: state.message, sgr: TONE_SGR.quiet }]);
  }
  if (state.hub === 'unreachable') {
    out.push([
      {
        text: `Hub${state.hubName ? ` ${state.hubName}` : ''} unreachable: sessions unknown`,
        sgr: TONE_SGR.warning,
      },
    ]);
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
    { text: PHASE_SHORT[/** @type {keyof typeof PHASE_SHORT} */ (key)] ?? key, sgr: toneSgr(key) },
    { text: ` ${count}` },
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
  const widthOf = (/** @type {Segment[]} */ g) => g.reduce((n, s) => n + [...s.text].length, 0);
  for (const g of groups) {
    const w = widthOf(g);
    const sep = line.length > 0 ? 2 : 0;
    if (line.length > 0 && width + sep + w > cols) {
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
    { text: key.padEnd(20), sgr: toneSgr(key) },
    { text: ` ${stripControls(row.repo).padEnd(repoWidth)}` },
  ];
  if (typeof row.agentsAhead === 'number') {
    segs.push({ text: ` ahead ${String(row.agentsAhead).padStart(3)} dev ${String(row.devAhead ?? 0).padStart(2)}`, sgr: '90' });
  }
  if (row.pr) {
    const v = checksVerdict(row.pr.checks);
    segs.push({ text: `  #${row.pr.number}` });
    segs.push({ text: ` ${row.pr.state === 'OPEN' ? v.label : String(row.pr.state).toLowerCase()}`, sgr: TONE_SGR[/** @type {keyof typeof TONE_SGR} */ (v.tone)] });
  } else {
    const age = stabilisationAgeHours(row);
    if (age !== null) segs.push({ text: `  branch ${formatAge(age)}`, sgr: '90' });
  }
  const s = row.session;
  if (s) {
    segs.push({ text: `  ${s.window}` });
    if (s.awaitingInput) segs.push({ text: ' AWAITING INPUT', sgr: `1;${TONE_SGR.error}` });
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
        lines.push([{ text: `+${rows.length - fits} more; the web panel lists every repository`, sgr: '90' }]);
      }
    }
  }
  return lines.map(l => fitLine(l, cols)).join('\r\n');
}

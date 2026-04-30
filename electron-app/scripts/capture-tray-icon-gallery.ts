/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Render every variant of the animated tray icon (state × phase × agent
 * count) into a single PNG sprite-sheet for visual review.
 *
 * Output:
 *   electron-app/screenshots/tray-icon-gallery.svg   (source, vector)
 *   electron-app/screenshots/tray-icon-gallery.png   (rasterized via ImageMagick)
 *
 * Approach: build one composite SVG containing all variants (icons rendered
 * inline at native and 4× zoom, on both a light and dark background strip)
 * and rasterize with `magick convert`. Avoids needing a browser runtime.
 *
 * Usage:
 *   cd electron-app
 *   npx tsx scripts/capture-tray-icon-gallery.ts
 */

import sharp from 'sharp';
import { mkdirSync, writeFileSync } from 'fs';
import { resolve, dirname } from 'path';
import { fileURLToPath } from 'url';
import {
  ACTIVITY_COLORS,
  ACTIVITY_PERIOD_MS,
  IDLE_CALM_MS,
  IDLE_FRESH_MS,
  buildActivitySvg,
  classifyActivity,
  formatTooltip,
  type ActivityState,
  type TrayActivity,
} from '../src/main/tray-activity.js';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const STATES: ActivityState[] = [
  'idleFresh',
  'idleSettling',
  'idleCalm',
  'stalled',
  'low',
  'belowTarget',
  'nearTarget',
  'aboveTarget',
];

// Fixed wall-clock used to evaluate fixtures so idle buckets fall out
// deterministically.
const NOW_MS = 1_700_000_000_000;

const STATE_FIXTURES: Record<ActivityState, TrayActivity> = {
  idleFresh: {
    activeAgents: 0,
    tokensPerSec: 0,
    targetTokensPerSec: 100,
    idleSinceMs: NOW_MS - 30_000,
  },
  idleSettling: {
    activeAgents: 0,
    tokensPerSec: 0,
    targetTokensPerSec: 100,
    idleSinceMs: NOW_MS - (IDLE_FRESH_MS + 60_000),
  },
  idleCalm: {
    activeAgents: 0,
    tokensPerSec: 0,
    targetTokensPerSec: 100,
    idleSinceMs: NOW_MS - (IDLE_CALM_MS + 60_000),
  },
  stalled: { activeAgents: 2, tokensPerSec: 0, targetTokensPerSec: 100 },
  low: { activeAgents: 1, tokensPerSec: 15, targetTokensPerSec: 100 },
  belowTarget: { activeAgents: 3, tokensPerSec: 50, targetTokensPerSec: 100 },
  nearTarget: {
    activeAgents: 4,
    tokensPerSec: 100,
    targetTokensPerSec: 100,
    // Last ~30s of token rate, gently oscillating around target — produces a
    // recognisable mid-row fill level in the implicit plot.
    rateHistory: [92, 95, 98, 102, 105, 107, 106, 103, 100, 97, 96, 99, 102, 105, 104, 101],
  },
  aboveTarget: { activeAgents: 5, tokensPerSec: 160, targetTokensPerSec: 100 },
};

const PHASES = [0, 0.25, 0.5, 0.75];
const BADGE_COUNTS = [1, 3, 9, 12];
const NATIVE_SIZE = 22;
const ZOOM_SIZE = 88; // 4× zoom

function escapeXml(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

/** Strip the outer <svg> wrapper from an icon SVG so it can be embedded in a <g>. */
function unwrap(iconSvg: string): string {
  const open = iconSvg.indexOf('>') + 1;
  const close = iconSvg.lastIndexOf('</svg>');
  return iconSvg.slice(open, close);
}

/** Place an icon at (x, y) at the given size, rendered against the icon's own viewBox. */
function placeIcon(
  activity: TrayActivity,
  state: ActivityState,
  phase: number,
  size: number,
  x: number,
  y: number,
): string {
  const svg = buildActivitySvg(activity, state, { size, phase });
  return (
    `<g transform="translate(${x},${y})">${unwrap(svg).replace(/^<svg[^>]*>/, '')}</g>`
      // unwrap() already removed the outer tag; the replace is a safety net.
      .replace(/^<g[^>]*><\/g>/, '')
  );
}

// Sparkline variants (all at nearTarget) so the review can judge the graph
// shape across a few representative trajectories.
const SPARKLINE_VARIANTS: Array<{ label: string; history: number[] }> = [
  // 0.7× target — fill stays low, only bottom row lit, top dims toward floor.
  { label: '~70% target (low fill)', history: [70, 71, 70, 69, 71, 72, 70, 70] },
  // ~target — fill rises to the middle row of the constellation.
  { label: '~100% target (mid)', history: [98, 100, 102, 99, 101, 100, 99, 101] },
  // 1.3× target — fill peaks, every row at full brightness.
  { label: '~130% target (high)', history: [128, 130, 132, 129, 130, 131, 130, 130] },
  // No history → graceful fallback: every dot at full brightness.
  { label: 'no history (fallback)', history: [] },
];

function buildCompositeSvg(): string {
  const margin = { top: 60, left: 240, right: 24, bottom: 24 };
  const colWidth = 240; // each phase column
  const rowHeight = 130;
  const labelHeaderH = 28;

  const numPhaseCols = PHASES.length;
  const tableLeft = margin.left;
  const tableTop = margin.top;
  const tableWidth = numPhaseCols * colWidth;
  const statesTableHeight = labelHeaderH + STATES.length * rowHeight;

  const badgeRowTop = tableTop + statesTableHeight + 60;
  const numBadgeCols = BADGE_COUNTS.length;
  const badgeTableHeight = labelHeaderH + rowHeight;

  const sparklineRowTop = badgeRowTop + badgeTableHeight + 60;
  const sparklineTableHeight = labelHeaderH + rowHeight;
  const numSparklineCols = SPARKLINE_VARIANTS.length;

  // macOS monochrome row at the bottom — dot color overridden to black on a
  // light bg and white on a dark bg, mirroring how the Electron app renders
  // the icon on macOS where the menu-bar convention is grayscale.
  const macRowTop = sparklineRowTop + sparklineTableHeight + 60;
  const macTableHeight = labelHeaderH + rowHeight;
  const macStates: ActivityState[] = ['idleCalm', 'belowTarget', 'nearTarget', 'aboveTarget'];

  const totalWidth = margin.left + tableWidth + margin.right;
  const totalHeight = macRowTop + macTableHeight + margin.bottom;

  // Background: split vertically — left half light, right half dark — so we
  // can see the icons against both menu-bar / taskbar contexts at once.
  const splitX = totalWidth / 2;

  const fontFamily = 'Helvetica, Arial, sans-serif';

  const titleSvg =
    `<text x="${margin.left}" y="32" font-family="${fontFamily}" font-size="20" font-weight="700" fill="#0f172a">` +
    `Tray icon — activity states</text>` +
    `<text x="${margin.left}" y="50" font-family="${fontFamily}" font-size="12" fill="#475569">` +
    `Each row is one ActivityState. Columns sweep the animation phase. Native size (22px) + 4× zoom shown side-by-side.</text>`;

  // Phase header row
  const phaseHeader = PHASES.map((p, i) => {
    const cx = tableLeft + i * colWidth + colWidth / 2;
    return `<text x="${cx}" y="${tableTop + 18}" font-family="${fontFamily}" font-size="12" font-weight="600" fill="#0f172a" text-anchor="middle">phase ${p}</text>`;
  }).join('');

  // State rows
  const stateRows = STATES.map((state, rowIdx) => {
    const activity = STATE_FIXTURES[state];
    const period = ACTIVITY_PERIOD_MS[state];
    const periodLabel = period === null ? 'static (calm)' : `${period}ms`;
    const tooltip = formatTooltip(activity, state); // state is already pre-classified
    const rowTop = tableTop + labelHeaderH + rowIdx * rowHeight;

    // Left label column (in the right-half / dark text colour for contrast on both bgs)
    const labelText =
      `<text x="${margin.left - 10}" y="${rowTop + 30}" font-family="${fontFamily}" font-size="14" font-weight="700" fill="#0f172a" text-anchor="end">${state}</text>` +
      `<circle cx="${margin.left - 130}" cy="${rowTop + 26}" r="6" fill="${ACTIVITY_COLORS[state]}" stroke="#475569" stroke-width="0.5"/>` +
      `<text x="${margin.left - 118}" y="${rowTop + 30}" font-family="${fontFamily}" font-size="11" fill="#475569" text-anchor="start">${periodLabel}</text>` +
      `<text x="${margin.left - 10}" y="${rowTop + 50}" font-family="${fontFamily}" font-size="10" fill="#64748b" text-anchor="end">${escapeXml(tooltip)}</text>`;

    const cells = PHASES.map((phase, colIdx) => {
      const cellLeft = tableLeft + colIdx * colWidth;
      const nativeX = cellLeft + 30;
      const zoomX = cellLeft + 80;
      const iconY = rowTop + 20;
      const nativeIcon = `<g transform="translate(${nativeX},${iconY + (ZOOM_SIZE - NATIVE_SIZE) / 2})">${unwrap(buildActivitySvg(activity, state, { size: NATIVE_SIZE, phase }))}</g>`;
      const zoomIcon = `<g transform="translate(${zoomX},${iconY})">${unwrap(buildActivitySvg(activity, state, { size: ZOOM_SIZE, phase }))}</g>`;
      return nativeIcon + zoomIcon;
    }).join('');

    // Subtle row separator
    const sep = `<line x1="${tableLeft}" y1="${rowTop + rowHeight - 1}" x2="${tableLeft + tableWidth}" y2="${rowTop + rowHeight - 1}" stroke="#cbd5e1" stroke-width="0.5"/>`;

    return labelText + cells + sep;
  }).join('');

  // Badge variants section
  const badgeHeader =
    `<text x="${margin.left}" y="${badgeRowTop - 24}" font-family="${fontFamily}" font-size="14" font-weight="700" fill="#0f172a">Agent count badge</text>` +
    `<text x="${margin.left}" y="${badgeRowTop - 8}" font-family="${fontFamily}" font-size="11" fill="#475569">nearTarget colour (calm) — focus on number legibility at native size</text>`;
  const badgeColumnHeaders = BADGE_COUNTS.map((count, i) => {
    const cx = tableLeft + i * (tableWidth / numBadgeCols) + tableWidth / numBadgeCols / 2;
    return `<text x="${cx}" y="${badgeRowTop + 18}" font-family="${fontFamily}" font-size="12" font-weight="600" fill="#0f172a" text-anchor="middle">${count} agents</text>`;
  }).join('');

  const badgeCells = BADGE_COUNTS.map((count, i) => {
    const activity: TrayActivity = {
      activeAgents: count,
      tokensPerSec: 100,
      targetTokensPerSec: 100,
    };
    const state = classifyActivity(activity, NOW_MS);
    const cellLeft = tableLeft + i * (tableWidth / numBadgeCols);
    const nativeX = cellLeft + 30;
    const zoomX = cellLeft + 80;
    const iconY = badgeRowTop + labelHeaderH + 5;
    const native = `<g transform="translate(${nativeX},${iconY + (ZOOM_SIZE - NATIVE_SIZE) / 2})">${unwrap(buildActivitySvg(activity, state, { size: NATIVE_SIZE, phase: 0 }))}</g>`;
    const zoom = `<g transform="translate(${zoomX},${iconY})">${unwrap(buildActivitySvg(activity, state, { size: ZOOM_SIZE, phase: 0 }))}</g>`;
    return native + zoom;
  }).join('');

  // Sparkline-variants section: nearTarget body across different recent
  // rate trajectories, so the review can judge the graph shape.
  const sparklineHeader =
    `<text x="${margin.left}" y="${sparklineRowTop - 24}" font-family="${fontFamily}" font-size="14" font-weight="700" fill="#0f172a">nearTarget — implicit fill-level plot</text>` +
    `<text x="${margin.left}" y="${sparklineRowTop - 8}" font-family="${fontFamily}" font-size="11" fill="#475569">Same nearTarget green constellation. Recent rate maps to a "fill level" rising through the rows — top dots dim until the rate climbs.</text>`;
  const sparklineColumnHeaders = SPARKLINE_VARIANTS.map((v, i) => {
    const cx = tableLeft + i * (tableWidth / numSparklineCols) + tableWidth / numSparklineCols / 2;
    return `<text x="${cx}" y="${sparklineRowTop + 18}" font-family="${fontFamily}" font-size="12" font-weight="600" fill="#0f172a" text-anchor="middle">${v.label}</text>`;
  }).join('');
  const sparklineCells = SPARKLINE_VARIANTS.map((v, i) => {
    const activity: TrayActivity = {
      activeAgents: 4,
      tokensPerSec: v.history.length ? v.history[v.history.length - 1] : 100,
      targetTokensPerSec: 100,
      rateHistory: v.history.length ? v.history : undefined,
    };
    const state = classifyActivity(activity, NOW_MS);
    const cellLeft = tableLeft + i * (tableWidth / numSparklineCols);
    const nativeX = cellLeft + 30;
    const zoomX = cellLeft + 80;
    const iconY = sparklineRowTop + labelHeaderH + 5;
    const native = `<g transform="translate(${nativeX},${iconY + (ZOOM_SIZE - NATIVE_SIZE) / 2})">${unwrap(buildActivitySvg(activity, state, { size: NATIVE_SIZE, phase: 0 }))}</g>`;
    const zoom = `<g transform="translate(${zoomX},${iconY})">${unwrap(buildActivitySvg(activity, state, { size: ZOOM_SIZE, phase: 0 }))}</g>`;
    return native + zoom;
  }).join('');

  // macOS monochrome row — same fixtures as the main state table but rendered
  // with `monochromeColor` set to mirror the Electron tray's macOS path
  // (black on light appearance, white on dark).
  const macHeader =
    `<text x="${margin.left}" y="${macRowTop - 24}" font-family="${fontFamily}" font-size="14" font-weight="700" fill="#0f172a">macOS monochrome rendering</text>` +
    `<text x="${margin.left}" y="${macRowTop - 8}" font-family="${fontFamily}" font-size="11" fill="#475569">macOS menu bars conventionally use grayscale icons. The constellation renders in #000 on light bg and #fff on dark bg; state info is conveyed by fill level + pulse cadence + the colored badge alone.</text>`;
  const macColumnHeaders = macStates
    .map((s, i) => {
      const cx =
        tableLeft + i * (tableWidth / macStates.length) + tableWidth / macStates.length / 2;
      return `<text x="${cx}" y="${macRowTop + 18}" font-family="${fontFamily}" font-size="12" font-weight="600" fill="#0f172a" text-anchor="middle">${s}</text>`;
    })
    .join('');
  const macCells = macStates
    .map((s, i) => {
      const activity = STATE_FIXTURES[s];
      const cellLeft = tableLeft + i * (tableWidth / macStates.length);
      const nativeX = cellLeft + 30;
      const zoomX = cellLeft + 80;
      const iconY = macRowTop + labelHeaderH + 5;
      // Light half of the canvas → black; dark half → white. We render BOTH
      // here for direct comparison.
      const lightSvg = buildActivitySvg(activity, s, {
        size: NATIVE_SIZE,
        phase: 0,
        monochromeColor: '#000000',
      });
      const lightZoom = buildActivitySvg(activity, s, {
        size: ZOOM_SIZE,
        phase: 0,
        monochromeColor: '#000000',
      });
      const darkSvg = buildActivitySvg(activity, s, {
        size: NATIVE_SIZE,
        phase: 0,
        monochromeColor: '#ffffff',
      });
      const darkZoom = buildActivitySvg(activity, s, {
        size: ZOOM_SIZE,
        phase: 0,
        monochromeColor: '#ffffff',
      });
      // Cell is split visually too: native+zoom black on left half, white on right
      // half. The whole gallery's split background means each side already shows
      // the icon against its own bg.
      const splitMid = splitX;
      const isLeft = nativeX + ZOOM_SIZE < splitMid;
      const isRight = nativeX > splitMid;
      const useDark = isRight && !isLeft;
      const native = `<g transform="translate(${nativeX},${iconY + (ZOOM_SIZE - NATIVE_SIZE) / 2})">${unwrap(useDark ? darkSvg : lightSvg)}</g>`;
      const zoom = `<g transform="translate(${zoomX},${iconY})">${unwrap(useDark ? darkZoom : lightZoom)}</g>`;
      return native + zoom;
    })
    .join('');

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${totalWidth}" height="${totalHeight}" viewBox="0 0 ${totalWidth} ${totalHeight}">
  <!-- Split background: left light, right dark -->
  <rect x="0" y="0" width="${splitX}" height="${totalHeight}" fill="#f8fafc"/>
  <rect x="${splitX}" y="0" width="${totalWidth - splitX}" height="${totalHeight}" fill="#0f172a"/>
  ${titleSvg}
  ${phaseHeader}
  ${stateRows}
  ${badgeHeader}
  ${badgeColumnHeaders}
  ${badgeCells}
  ${sparklineHeader}
  ${sparklineColumnHeaders}
  ${sparklineCells}
  ${macHeader}
  ${macColumnHeaders}
  ${macCells}
</svg>`;
}

async function rasterize(svg: string, pngPath: string, scale = 2): Promise<void> {
  // sharp's SVG loader uses librsvg (via libvips). The `density` option
  // controls the SVG → raster DPI; 96 × scale gives `scale`× crispness.
  await sharp(Buffer.from(svg), { density: 96 * scale })
    .png()
    .toFile(pngPath);
}

async function main(): Promise<void> {
  const outDir = resolve(__dirname, '../screenshots');
  mkdirSync(outDir, { recursive: true });

  const svg = buildCompositeSvg();
  const svgPath = resolve(outDir, 'tray-icon-gallery.svg');
  const pngPath = resolve(outDir, 'tray-icon-gallery.png');
  writeFileSync(svgPath, svg, 'utf8');
  console.log(`[tray-gallery] Wrote ${svgPath}`);

  await rasterize(svg, pngPath, 2);
  console.log(`[tray-gallery] Wrote ${pngPath}`);
}

main().catch(err => {
  console.error(err);
  process.exit(1);
});

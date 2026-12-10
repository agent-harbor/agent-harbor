/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * leaf_names_come_from_one_table, the WebUI half
 * (milestones/Session-Analytics.milestones.org, M7 Verification;
 * `specs/Prevented-Halts-Metric.md` § "Leaf counters and their names": the
 * names "are defined once, in one table in code … and every surface reads
 * them from there (a UI that cannot link Rust receives them over the API)").
 * The code-table half is `crates/ah-analytics/tests/prevented_halt_leaves.rs`;
 * the TUI half is `crates/ah-tui/tests/halts_popup.rs`.
 *
 * - **No name in TypeScript.** No TypeScript source of the WebUI app or the
 *   shared WebUI package spells a leaf's name, a group's name or the "Stuck
 *   commands" note as a string literal. The names are read from the leaf
 *   table the server serves, recorded by the Rust side in the generated
 *   cross-surface fixture (`crates/ah-tui/tests/fixtures/halts_popup_cross_surface.json`,
 *   outside the scanned trees), never written here. A group name that is one
 *   word ("Manager") is also an ordinary UI word elsewhere (the Manager
 *   role's label), so a scan cannot tell its uses apart: the next check
 *   covers it.
 * - **Every name from the served table.** The popup and the analytics view,
 *   given a table whose every name, group name and note is changed, show
 *   exactly the changed text: a name kept anywhere in TypeScript would show
 *   through.
 *
 * No mocks: the sources on disk and the production view-model functions.
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

import type { AnalyticsRollup, PreventedHaltLeafTable } from '@agent-harbor/rest-client';
import { buildAnalyticsView } from '@agent-harbor/webui-shared/viewmodel/analytics-view-vm';
import { haltsPopupRows } from '@agent-harbor/webui-shared/viewmodel/halts-popup-vm';

import { HALTS_POPUP_FIXTURE } from '../stand-ins/halts-popup';

const SRC = join(__dirname, '..');
const SHARED_SRC = resolve(SRC, '../../shared/src');

function sources(dir: string): string[] {
  const out: string[] = [];
  if (!existsSync(dir)) return out;
  for (const name of readdirSync(dir)) {
    if (name === 'node_modules' || name === 'dist') continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...sources(path));
    else if (/\.(ts|tsx|js|jsx|mjs)$/.test(name)) out.push(path);
  }
  return out;
}

/** The literals of `texts` that `source` spells, quoted in any of the three ways. */
function spelled(source: string, texts: readonly string[]): string[] {
  return texts.filter(text =>
    ["'", '"', '`'].some(quote => source.includes(`${quote}${text}${quote}`)),
  );
}

const table = HALTS_POPUP_FIXTURE.leafTable;
const leafNames = table.leaves.map(leaf => leaf.name);
const notes = table.groups.flatMap(group => (group.note ? [group.note] : []));
const groupNames = table.groups.map(group => group.name);
// One-word group names are ordinary UI words elsewhere; see the module comment.
const scanned = [...leafNames, ...notes, ...groupNames.filter(name => name.includes(' '))];

describe('leaf_names_come_from_one_table (WebUI)', () => {
  it('no WebUI TypeScript source spells a leaf name, a group name or the note', () => {
    // Vacuity guards: the table has every leaf and a note to look for, and
    // the scan reads both trees.
    expect(leafNames.length).toBeGreaterThanOrEqual(16);
    expect(notes.length).toBeGreaterThanOrEqual(1);
    expect(scanned.length).toBeGreaterThanOrEqual(leafNames.length + notes.length + 3);
    const files = [...sources(SRC), ...sources(SHARED_SRC)];
    expect(files.filter(path => path.startsWith(SHARED_SRC)).length).toBeGreaterThan(100);
    expect(files.length).toBeGreaterThan(1000);
    // Negative control: the same check finds a spelled name.
    expect(spelled(`const name = '${leafNames[0]}';`, scanned)).toEqual([leafNames[0]]);

    const found = files.flatMap(path =>
      spelled(readFileSync(path, 'utf8'), scanned).map(text => `${path}: ${text}`),
    );
    expect(found).toEqual([]);
  });

  it('the popup and the analytics view show the served table’s text and no other', () => {
    const renamed: PreventedHaltLeafTable = {
      leaves: table.leaves.map(leaf => ({ ...leaf, name: `served:${leaf.name}` })),
      groups: table.groups.map(group => ({
        ...group,
        name: `served:${group.name}`,
        ...(group.note ? { note: `served:${group.note}` } : {}),
      })),
    };
    const every = table.leaves.map(leaf => ({ leaf: leaf.key, count: 2 }));
    const rows = haltsPopupRows(every, renamed);
    const named = rows.filter(row => row.kind !== 'openAnalytics');
    // A group is headed when two or more of its leaves are non-zero: here,
    // every group with two leaves or more in the table.
    const headedGroups = table.groups.filter(
      group => table.leaves.filter(leaf => leaf.group === group.key).length >= 2,
    );
    expect(headedGroups.length).toBeGreaterThanOrEqual(3);
    expect(named.length).toBeGreaterThanOrEqual(table.leaves.length + headedGroups.length);
    for (const row of named) {
      const text = row.kind === 'leaf' ? row.text.replace(/^2 × /, '') : row.text;
      expect(text, `${row.kind} row`).toMatch(/^served:/);
    }
    // Every leaf, every group heading and every note is there.
    expect(named.filter(row => row.kind === 'leaf')).toHaveLength(table.leaves.length);
    expect(named.filter(row => row.kind === 'heading')).toHaveLength(headedGroups.length);
    expect(named.filter(row => row.kind === 'note')).toHaveLength(notes.length);

    const rollup: AnalyticsRollup = {
      scope: 'session',
      scopeId: 's',
      counters: table.leaves.map(leaf => ({
        metric: 'prevented_halt',
        bucket: `leaf=${leaf.key}`,
        value: 1,
      })),
      samples: [],
      snapshotFootprint: {
        snapshotCount: 0,
        totalNominalBytes: 0,
        totalReclaimableBytes: 0,
        reclaimableReportable: true,
      },
    };
    const labels = buildAnalyticsView(rollup, undefined, renamed).preventedHalts.byLeaf.map(
      row => row.label,
    );
    expect(labels).toEqual(renamed.leaves.map(leaf => leaf.name));
  });
});

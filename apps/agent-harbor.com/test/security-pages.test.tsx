/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Render tests for the Sandboxing & Security landing page (`/security`), the
 * "Secure Autonomy for AI Agents" solution brief (`/security/secure-autonomy`)
 * and the comparison components they are built from. Same harness as the other
 * tests of this site: `node --import tsx --test` and `renderToStaticMarkup`, so
 * the real components render with no browser and no mocks.
 *
 * What these tests hold the pages to:
 * - the comparison matrix covers the three capabilities the page leads with
 *   (copy-on-write snapshots, interactive permission gating, cgroups v2
 *   limits), with one cell per compared approach;
 * - every Agent Harbor cell says whether it ships today or is planned, and a
 *   planned capability is labelled as planned wherever it renders;
 * - the copy carries no legacy terminology and none of the claims the shipped
 *   product does not back;
 * - a public page never links to internal specs, plans or repositories, and
 *   every internal link it renders resolves to a page of this site.
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, writeFileSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';

import HomePage from '../app/page';
import SupportPage from '../app/support/page';
import SecurityPage from '../app/security/page';
import SecureAutonomyPage from '../app/security/secure-autonomy/page';
import Navbar from '../app/components/layout/Navbar';
import Footer from '../app/components/layout/Footer';
import ComparisonMatrix from '../app/components/security/ComparisonMatrix';
import AvailabilityBadge from '../app/components/security/AvailabilityBadge';
import SecurityPillars from '../app/components/security/SecurityPillars';
import ArchitectureLayers from '../app/components/security/ArchitectureLayers';
import {
  comparisonColumns,
  comparisonRows,
  highlightOrder,
  type Highlight,
} from '../app/components/security/comparison-data';
import {
  legacyTerms,
  unbackedClaims,
  findForbiddenPhrases,
  internalLinkTargets,
  routeExists,
} from '../scripts/site-checks';

const appDir = new URL('../app/', import.meta.url);
const publicDir = new URL('../public/', import.meta.url);

/**
 * Every test writes its full output to its own log file and prints only the
 * path on failure (AGENTS.md § Test writing guidelines).
 */
const logDir = mkdtempSync(join(tmpdir(), 'agent-harbor-com-security-'));
function logged(name: string, body: string): string {
  const path = join(logDir, `${name}.log`);
  writeFileSync(path, body);
  return path;
}

const landing = () => renderToStaticMarkup(<SecurityPage />);
const brief = () => renderToStaticMarkup(<SecureAutonomyPage />);

test('the matrix compares the same four approaches in every row', () => {
  const ids = comparisonColumns.map(c => c.id);
  assert.deepEqual(ids, ['host', 'bubblewrap', 'docker', 'agent-harbor']);
  for (const row of comparisonRows) {
    assert.deepEqual(
      Object.keys(row.cells).sort(),
      [...ids].sort(),
      `row ${row.id} must have exactly one cell per approach`,
    );
    for (const id of ids) {
      const cell = row.cells[id as keyof typeof row.cells];
      assert.ok(['yes', 'partial', 'no'].includes(cell.support), `${row.id}/${id}`);
      assert.ok(cell.text.trim().length > 0, `${row.id}/${id} needs an explanation`);
    }
  }
  assert.equal(new Set(comparisonRows.map(r => r.id)).size, comparisonRows.length);
});

test('the matrix leads with snapshots, permission gating and cgroups v2 limits', () => {
  assert.deepEqual(highlightOrder.slice(0, 3), ['snapshots', 'gating', 'limits']);
  const byHighlight = (h: Highlight) => comparisonRows.filter(r => r.highlight === h);
  assert.ok(byHighlight('snapshots').length >= 2, 'copy-on-write snapshot rows');
  assert.ok(byHighlight('gating').length >= 2, 'permission gating rows');
  assert.ok(byHighlight('limits').length >= 3, 'process, memory and CPU limit rows');

  const limits = byHighlight('limits')
    .map(r => r.cells['agent-harbor'].text)
    .join(' ');
  assert.match(limits, /pids\.max/);
  assert.match(limits, /memory\.max/);
  assert.match(limits, /cpu\.max/);
});

test('every Agent Harbor cell says whether it ships today or is planned', () => {
  for (const row of comparisonRows) {
    const ours = row.cells['agent-harbor'];
    assert.ok(
      ours.availability === 'shipped' || ours.availability === 'planned',
      `${row.id} must carry an availability`,
    );
    for (const id of ['host', 'bubblewrap', 'docker'] as const) {
      assert.equal(row.cells[id].availability, undefined, `${row.id}/${id}`);
    }
  }
});

/**
 * The Linux sandbox's seccomp user-notification engine exists, but the
 * supervisor that would ask the developer and inject the opened descriptor is
 * not wired into a launch path yet, so pausing a file access for approval is
 * not something a user can do today. The page must say so.
 */
test('interactive file-access approval is presented as planned, not shipped', () => {
  const row = comparisonRows.find(r => r.id === 'file-access-approval');
  assert.ok(row, 'the matrix has a file-access approval row');
  assert.equal(row.highlight, 'gating');
  assert.equal(row.cells['agent-harbor'].availability, 'planned');
  assert.notEqual(row.cells['agent-harbor'].support, 'yes');

  const domains = comparisonRows.find(r => r.id === 'domain-approval');
  assert.ok(domains, 'the matrix has a runtime domain approval row');
  assert.equal(domains.cells['agent-harbor'].availability, 'shipped');

  const matrix = renderToStaticMarkup(<ComparisonMatrix />);
  const rowMarkup = matrix.match(/<tr[^>]*data-row="file-access-approval"[\s\S]*?<\/tr>/)?.[0];
  assert.ok(rowMarkup, 'the file-access approval row renders');
  assert.match(rowMarkup, /data-availability="planned"/);
  assert.match(rowMarkup, />Planned</);

  for (const [name, markup] of [
    ['landing', landing()],
    ['brief', brief()],
  ] as const) {
    assert.match(markup, /data-availability="planned"/, `${name} shows the planned label`);
  }
});

test('the availability badge names both states in words, not color alone', () => {
  const shipped = renderToStaticMarkup(<AvailabilityBadge availability="shipped" />);
  const planned = renderToStaticMarkup(<AvailabilityBadge availability="planned" />);
  assert.match(shipped, /data-availability="shipped"/);
  assert.match(shipped, />Available</);
  assert.match(planned, /data-availability="planned"/);
  assert.match(planned, />Planned</);
});

test('the matrix renders every row and column with a text label for each support level', () => {
  const markup = renderToStaticMarkup(<ComparisonMatrix />);
  const log = logged('matrix-all', markup);
  assert.match(markup, /data-comparison-matrix/, log);
  assert.match(markup, /data-active-highlight="all"/, log);
  for (const column of comparisonColumns) {
    assert.ok(markup.includes(`data-column="${column.id}"`), `${column.id}; see ${log}`);
  }
  for (const row of comparisonRows) {
    assert.ok(markup.includes(`data-row="${row.id}"`), `${row.id}; see ${log}`);
  }
  // Support is spelled out for screen readers, not carried by an icon alone.
  assert.match(markup, /<span class="sr-only">Yes<\/span>/, log);
  assert.match(markup, /<span class="sr-only">Partly<\/span>/, log);
  assert.match(markup, /<span class="sr-only">No<\/span>/, log);
  // A table a screen reader can navigate: headers scoped to their axis.
  assert.match(markup, /<th scope="col"/, log);
  assert.match(markup, /<th scope="row"/, log);
});

test('a highlight filter narrows the matrix to that capability', () => {
  for (const highlight of ['snapshots', 'gating', 'limits'] as const) {
    const markup = renderToStaticMarkup(<ComparisonMatrix initialHighlight={highlight} />);
    const log = logged(`matrix-${highlight}`, markup);
    assert.ok(markup.includes(`data-active-highlight="${highlight}"`), log);
    for (const row of comparisonRows) {
      const shown = markup.includes(`data-row="${row.id}"`);
      assert.equal(shown, row.highlight === highlight, `${highlight}: ${row.id}; see ${log}`);
    }
    // The filter is a set of toggle buttons that say which one is pressed.
    assert.match(markup, new RegExp(`data-filter="${highlight}"[^>]*aria-pressed="true"`), log);
    assert.match(markup, /data-filter="all"[^>]*aria-pressed="false"/, log);
  }
});

test('the three pillars explain the highlighted capabilities', () => {
  const markup = renderToStaticMarkup(<SecurityPillars />);
  const log = logged('pillars', markup);
  for (const pillar of ['snapshots', 'gating', 'limits']) {
    assert.ok(markup.includes(`data-pillar="${pillar}"`), `${pillar}; see ${log}`);
  }
  assert.match(markup, /AgentHarborFS/, log);
  assert.match(markup, /cgroup v2/, log);
  assert.match(markup, /--allow-dynamic-domains/, log);
});

test('the architecture overview names each layer and each platform', () => {
  const markup = renderToStaticMarkup(<ArchitectureLayers />);
  const log = logged('architecture', markup);
  for (const layer of [
    'launcher',
    'namespaces',
    'filesystem',
    'syscalls',
    'resources',
    'network',
  ]) {
    assert.ok(markup.includes(`data-layer="${layer}"`), `${layer}; see ${log}`);
  }
  for (const platform of ['linux', 'macos', 'windows']) {
    assert.ok(markup.includes(`data-platform="${platform}"`), `${platform}; see ${log}`);
  }
});

test('the landing page leads to the matrix, the brief and the docs', () => {
  const markup = landing();
  const log = logged('landing', markup);
  assert.match(markup, /<h1[^>]*>[^<]*Sandboxing &amp; Security|Sandboxing &amp; Security/, log);
  assert.match(markup, /data-comparison-matrix/, log);
  assert.match(markup, /href="\/security\/secure-autonomy"/, log);
  assert.match(markup, /href="https:\/\/docs\.agent-harbor\.com\/features\/sandboxing"/, log);
  assert.match(markup, /id="comparison"/, log);
  assert.match(markup, /id="boundary"/, log);
});

test('the solution brief is titled Secure Autonomy for AI Agents and has an architecture overview', () => {
  const markup = brief();
  const log = logged('brief', markup);
  assert.match(markup, /<h1[^>]*>Secure Autonomy for AI Agents<\/h1>/, log);
  assert.match(markup, /id="architecture"/, log);
  assert.match(markup, /id="threat-model"/, log);
  assert.match(markup, /data-architecture-layers/, log);
  assert.match(markup, /href="\/security"/, log);
});

test('the navigation links to the security page', () => {
  assert.match(renderToStaticMarkup(<Navbar />), /href="\/security"/);
  assert.match(renderToStaticMarkup(<Footer />), /href="\/security"/);
});

test('the forbidden-phrase lists catch what they are meant to catch', () => {
  // Negative controls: each list must fire on a sample of what it bans, so an
  // empty or mistyped list cannot make the copy checks below pass vacuously.
  assert.ok(legacyTerms.length > 0 && unbackedClaims.length > 0);
  for (const sample of [
    'mount it with AgentFS',
    'run `ah agent start --sandbox-type local`',
    'our Bubblewrap-based sandbox',
    'Secure-Dynamic Mode',
  ]) {
    assert.ok(findForbiddenPhrases(sample).length > 0, sample);
  }
  for (const sample of [
    'the first execution environment engineered for agents',
    'zero security compromises',
    'every change is cryptographically auditable',
    'snapshots in < 10 ms',
    'microsecond copy-on-write workspaces',
    'the host is completely protected',
  ]) {
    assert.ok(findForbiddenPhrases(sample).length > 0, sample);
  }
  // A comparison may still name Bubblewrap as the thing compared against.
  assert.deepEqual(findForbiddenPhrases('Bubblewrap has no cgroup management'), []);
});

test('the site pages and LLM guides carry no legacy terminology or unbacked claims', () => {
  const sources: [string, string][] = [
    ['home', renderToStaticMarkup(<HomePage />)],
    ['support', renderToStaticMarkup(<SupportPage />)],
    ['landing', landing()],
    ['brief', brief()],
    ['llms.txt', readFileSync(new URL('llms.txt', publicDir), 'utf8')],
    ['llms-full.txt', readFileSync(new URL('llms-full.txt', publicDir), 'utf8')],
  ];
  for (const [name, text] of sources) {
    const found = findForbiddenPhrases(text);
    assert.deepEqual(
      found,
      [],
      `${name}: ${found.join(', ')}; see ${logged(`copy-${name}`, text)}`,
    );
  }
});

test('public pages never point at internal specs, plans or repositories', () => {
  for (const [name, markup] of [
    ['landing', landing()],
    ['brief', brief()],
  ] as const) {
    const log = logged(`internal-${name}`, markup);
    assert.doesNotMatch(markup, /specs\//, log);
    assert.doesNotMatch(markup, /milestones/i, log);
    assert.doesNotMatch(markup, /\.milestones\.org|\.status\.md/, log);
    assert.doesNotMatch(
      markup,
      /github\.com\/agent-harbor\/(agent-harbor|agent-harbor-pm|platform)\b/,
      log,
    );
    // Requirement and plan identifiers (`XYZ-AREQ1`, `XYZ-M3`) are internal.
    assert.doesNotMatch(markup, /\b[A-Z]{2,6}-(?:AREQ|M)\d+\b/, log);
  }
});

test('every internal link on the new pages resolves to a page of this site', () => {
  for (const [name, markup] of [
    ['landing', landing()],
    ['brief', brief()],
    ['navbar', renderToStaticMarkup(<Navbar />)],
    ['footer', renderToStaticMarkup(<Footer />)],
  ] as const) {
    const log = logged(`links-${name}`, markup);
    for (const target of internalLinkTargets(markup)) {
      // `/_next/...` is generated by Next.js at build time (here, next/image's
      // optimizer URL, which a static export replaces with the file itself);
      // `yarn verify:site` checks those against the real export.
      if (target.startsWith('/_next/')) continue;
      if (target.startsWith('#')) {
        // A same-page anchor must name an element of the same markup. The
        // shared navbar and footer link to other pages' anchors as
        // `/<page>#<id>`, so they work from every page.
        assert.ok(markup.includes(`id="${target.slice(1)}"`), `${name}: ${target}; see ${log}`);
        continue;
      }
      assert.ok(routeExists(target, appDir, publicDir), `${name}: ${target}; see ${log}`);
    }
  }
});

test('the route check tells existing pages from missing ones', () => {
  assert.ok(routeExists('/', appDir, publicDir));
  assert.ok(routeExists('/support', appDir, publicDir));
  assert.ok(routeExists('/support/', appDir, publicDir));
  assert.ok(routeExists('/logo.png', appDir, publicDir));
  assert.ok(!routeExists('/no-such-page', appDir, publicDir));
  assert.ok(!routeExists('/components', appDir, publicDir), 'a folder without page.tsx');
  assert.ok(existsSync(new URL('security/page.tsx', appDir)));
});

/**
 * The matrix scrolls sideways inside its own container on narrow screens. Its
 * screen-reader labels (`sr-only`) are absolutely positioned, so the scroll
 * container must be their containing block (`relative`); without it they are
 * placed beside the 56rem table, outside the container, and widen the whole
 * page on a phone (342 px of horizontal scroll at 390 px wide).
 */
test('the matrix scroll container contains its screen-reader labels', () => {
  const markup = renderToStaticMarkup(<ComparisonMatrix />);
  const log = logged('matrix-scroll', markup);
  const wrapper = markup.match(/<div class="([^"]*overflow-x-auto[^"]*)"><table/)?.[1];
  assert.ok(wrapper, `the table sits directly in a scroll container; see ${log}`);
  assert.match(wrapper, /(^|\s)relative(\s|$)/, `scroll container classes: ${wrapper}`);
  assert.match(markup, /min-w-\[56rem\]/, log);
});

/**
 * The body font joins `--` into a dash, so a flag in running text reads
 * `–unshare-net`. Flags, paths and commands in the matrix and on the pages are
 * set in monospace instead (`<code>`), where they render as typed.
 */
test('flags and commands render as code, not as running text', () => {
  const matrix = renderToStaticMarkup(<ComparisonMatrix />);
  for (const literal of [
    '--unshare-net',
    '--pids-limit',
    '--pids-max',
    'pids.max',
    'ah snapshot',
  ]) {
    assert.ok(
      matrix.includes(`<code class="font-mono`) && matrix.includes(`>${literal}</code>`),
      literal,
    );
  }
  assert.doesNotMatch(matrix, /`/, 'no stray backticks reach the markup');
  for (const [name, markup] of [
    ['landing', landing()],
    ['brief', brief()],
  ] as const) {
    // Every `--flag` on a page is inside a <code> element.
    const prose = markup.replace(/<code[^>]*>[\s\S]*?<\/code>/g, '');
    assert.doesNotMatch(prose, /(^|[\s(>])--[a-z]/, `${name}: ${logged(`flags-${name}`, prose)}`);
  }
});

test('the navbar marks the page it is on as current', () => {
  const home = renderToStaticMarkup(<Navbar />);
  const security = renderToStaticMarkup(<Navbar current="security" />);
  assert.match(home, /<a href="\/"[^>]*aria-current="page"/);
  assert.doesNotMatch(home, /href="\/security"[^>]*aria-current/);
  assert.match(security, /<a href="\/security"[^>]*aria-current="page"/);
  assert.doesNotMatch(security, /<a href="\/"[^>]*aria-current/);
  assert.match(landing(), /<a href="\/security"[^>]*aria-current="page"/);
  assert.match(brief(), /<a href="\/security"[^>]*aria-current="page"/);
});

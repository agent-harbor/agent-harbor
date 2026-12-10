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
  // Not shipped means not supported today: a No mark plus the Planned label,
  // never a Partly that a screen reader would announce as partial support.
  assert.equal(row.cells['agent-harbor'].support, 'no');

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
    'privileges',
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
    'register the access point',
    'an enrolled agent',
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
    'no publicly known escapes',
    'boot-up 10x faster',
    '>100x less disk usage',
    // Windows sets no resource limit: the session Job Object is created with
    // JobObjectConfig::default(). The three phrasings the pages once used:
    'Windows applies the same limits through Job Objects',
    'and Windows applies limits through Job Objects;',
    'Job Objects for process, memory and CPU limits',
    // AppContainer mode cannot be selected (`--sandbox-mode` is `--mode`).
    'AppContainer isolation as an opt-in hardened mode',
    // Windows isolates with user-mode hooks, so not every sandbox is
    // kernel-enforced; nor is "kernel/VM sandboxing" what a local launch does.
    'kernel-enforced local OS sandbox',
    'Copy-on-Write Branches · Kernel Sandboxed',
    'Kernel sandboxes (`local`, `devcontainer`, `vm`)',
    'enforces kernel/VM sandboxing and Outbound Secret Shielding',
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
    ['home', renderToStaticMarkup(<HomePage />)],
    ['support', renderToStaticMarkup(<SupportPage />)],
    ['llms.txt', readFileSync(new URL('llms.txt', publicDir), 'utf8')],
    ['llms-full.txt', readFileSync(new URL('llms-full.txt', publicDir), 'utf8')],
  ] as const) {
    const log = logged(`internal-${name}`, markup);
    assert.doesNotMatch(markup, /specs\//, log);
    // "milestones" alone is product vocabulary (`ah plan` writes milestone
    // files, and the home page lists them among a session's artifacts); a
    // path into a milestones directory is a pointer at the internal plans.
    assert.doesNotMatch(markup, /\bmilestones\//i, log);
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

/**
 * The macOS and Windows launch paths refuse an egress allowlist and brokered
 * egress, and rootless Podman inside the sandbox is a Linux feature: a cell
 * that describes one of them must say it is Linux only, in the data and on
 * the rendered matrix.
 */
test('Linux-only capabilities are labelled Linux only', () => {
  const linuxOnly = [
    'domain-approval',
    'egress-allowlist',
    'nested-containers',
    'process-isolation',
    'credentials-hidden',
    'process-limit',
    'memory-limit',
    'cpu-limit',
  ];
  for (const id of linuxOnly) {
    const row = comparisonRows.find(r => r.id === id);
    assert.ok(row, id);
    assert.equal(row.cells['agent-harbor'].platforms, 'linux', id);
  }
  const matrix = renderToStaticMarkup(<ComparisonMatrix />);
  for (const id of linuxOnly) {
    const rowMarkup =
      matrix.match(new RegExp(`<tr[^>]*data-row="${id}"[\\s\\S]*?</tr>`))?.[0] ?? '';
    assert.match(rowMarkup, /data-platforms="linux"[^>]*>Linux only</, id);
  }
  // The pillar and the brief qualify the egress broker the same way.
  const pillars = renderToStaticMarkup(<SecurityPillars />);
  assert.match(pillars, /On Linux, with <code[^>]*>--allow-dynamic-domains<\/code>/);
  assert.match(brief(), /Runtime approval of network domains \(egress broker\), on Linux/);
});

/**
 * Claims the review of this page found unbacked on this base, pinned so they
 * do not come back: copy-on-write branches need the privileged snapshots
 * daemon on Linux and macOS, so the page cannot promise "no root daemon"; the
 * Git fallback is a worktree, not a copy-on-write branch; Windows isolates
 * with user-mode Detours hooks (AppContainer mode cannot be selected), so
 * not every sandbox is kernel-enforced; and an agent always reaches its own model
 * endpoint, so the network is never simply "off".
 */
test('the pages make none of the claims found unbacked in review', () => {
  assert.equal(
    comparisonRows.find(r => r.id === 'no-privileged-daemon'),
    undefined,
  );
  const pages = [landing(), brief(), renderToStaticMarkup(<HomePage />)].join('\n');
  const log = logged('review-claims', pages);
  for (const pattern of [
    /nothing to install as root/i,
    /no setuid helper/i,
    /kernel-enforced sandbox/i,
    /enforced by the kernel/i,
    /Network off\b/,
    /Loopback only by default/i,
    /no egress by default/i,
    /Git fallback(?:[^<]{0,40})copies nothing/i,
    /Copy-on-write workspaces: [^<]*Git/i,
    /all or nothing, so/i,
    // macOS has no resource limits, and only Linux has network allowlists.
    /the same filesystem,\s*network and resource boundaries/i,
  ]) {
    assert.doesNotMatch(pages, pattern, `${pattern}; see ${log}`);
  }
  // cgroup ceilings are a Linux mechanism; the brief's threat model says so.
  assert.match(brief(), /On Linux, process and memory ceilings/);
  // The model endpoint is named wherever the default network is described.
  assert.match(landing(), /model endpoint/);
  assert.match(brief(), /model endpoint/);
  // Windows: Detours hooks, and no AppContainer mode to choose.
  const arch = renderToStaticMarkup(<ArchitectureLayers />);
  assert.match(arch, /Detours/);
  assert.doesNotMatch(arch, /AppContainer/);
});

/**
 * Claims the landing review of this page found unbacked on the agents tip it
 * reviewed (2026-12-10), pinned so they do not come back:
 * - No seccomp filter runs on any normal launch path: ah-cli's filter block
 *   sits behind a `seccomp` feature the crate does not define, and delegated
 *   sessions have no runtime wired (ah-rest-server dependencies.rs).
 * - Credential hiding is Linux's six directories (sandbox-core
 *   `hide_sensitive_paths`); macOS agent launches deny only the Keychains and
 *   Agent Harbor's state, and Windows agent launches turn the file hooks off.
 * - Windows isolates with Detours hooks inside the sandboxed processes, which
 *   code making system calls directly can bypass; its network default is the
 *   host's loopback, not the model endpoint; its Job Object sets no limit.
 * - Agent launches hide /dev/fuse, so rootless Podman runs under
 *   `ah sandbox --allow-containers` only.
 * - cpu.weight is never written, so there is no CPU fair share to claim.
 */
test('the pages make none of the claims found unbacked in the landing review', () => {
  const matrix = renderToStaticMarkup(<ComparisonMatrix />);
  const pillars = renderToStaticMarkup(<SecurityPillars />);
  const arch = renderToStaticMarkup(<ArchitectureLayers />);
  const pages = [landing(), brief(), renderToStaticMarkup(<HomePage />)].join('\n');
  const log = logged('landing-review-claims', pages);
  for (const pattern of [
    /seccomp/i,
    /hidden from every sandbox/i,
    /the files never appear/i,
    /credentials that never enter/i,
    /fair share/i,
    /Rootless Podman works inside the sandbox\./i,
    /Limits it cannot exceed/i,
    /its hidden paths or its network rules/i,
    /AppContainer/,
  ]) {
    assert.doesNotMatch(pages, pattern, `${pattern}; see ${log}`);
  }
  assert.doesNotMatch(arch, /seccomp/i);

  // Windows is described as a guard against mistakes, on both pages.
  for (const markup of [landing(), brief()]) {
    assert.match(markup, /guard against mistakes, not a boundary against hostile code/, log);
  }
  // The brief scopes its boundary claim and its profile claim.
  assert.match(
    brief(),
    /[Oo]n Linux and macOS, a\s+boundary that does not depend on the agent’s cooperation/,
  );
  assert.match(
    brief(),
    /across Linux, macOS and Windows, and on Linux, resource limits and network allowlists set\s+once in a profile/,
  );
  // The default network is qualified for Windows wherever it is described.
  const network = comparisonRows.find(r => r.id === 'network-default');
  assert.ok(network);
  assert.match(network.cells['agent-harbor'].text, /Windows/);
  assert.match(brief(), /on Windows, only the host’s loopback/);
  assert.match(landing(), /On Windows[^<]*loopback/);
  // The six covered directories are named, not "credentials" in general.
  for (const dir of ['ssh', 'gnupg', 'aws', 'config/gcloud', 'kube', 'docker']) {
    assert.ok(landing().includes(`~/.${dir}`), dir);
  }
  assert.match(pillars, /On Linux, /);
  // Rootless Podman is placed under `ah sandbox`; agent launches hide /dev/fuse.
  for (const markup of [landing(), matrix]) {
    assert.match(markup, /agent launches hide <code[^>]*>\/dev\/fuse<\/code>/);
  }
});

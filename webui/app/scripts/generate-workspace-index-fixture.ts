/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Generates the workspace index stand-in data for Storybook and the vitests
 * (`src/stories/fixtures/workspace-index.generated.json`, typed by
 * `workspace-index.ts` beside it) from real checkouts:
 * this repository and its `platform` submodule, each as one workspace.
 *
 * It is also the reference implementation of the two status rules of
 * `specs/Workspace-Index.md` until the REST server computes them:
 *
 * - WSIX-AREQ5, the issue status: the first token of `:status:`, normalized,
 *   in the Issue-Files vocabulary or `nonconforming`;
 * - WSIX-AREQ6, the AREQ status: the ledger's card rule (`### <NS>-AREQ<n>`),
 *   its status tags, its milestone citations (introduction, `*** Spec
 *   Changes`, `*** Requirements`), and evidence from `git grep` at HEAD.
 *
 * The counts are over the whole checkout. The lists are a sample, every
 * status represented (the newest issues, AREQs spread over the namespaces,
 * and this feature's own WSIX cards), each item with its detail, its text
 * capped, to keep the file small.
 *
 * Usage (from webui/app): node scripts/generate-workspace-index-fixture.ts
 */

import { execFileSync } from 'node:child_process';
import { existsSync, lstatSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import type {
  WorkspaceAreqDetail,
  WorkspaceAreqEvidence,
  WorkspaceAreqMilestone,
  WorkspaceAreqStatus,
  WorkspaceIndexSummary,
  WorkspaceIssueDetail,
  WorkspaceIssueStatus,
} from '../../../js-libs/rest-client/src/types.ts';

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(scriptDir, '..');
const repoRoot = path.resolve(appRoot, '../..');
const OUTPUT = 'src/stories/fixtures/workspace-index.generated.json';
const outputPath = path.resolve(appRoot, OUTPUT);
/** The fixture names AREQ ids as data; it is never evidence. */
const OUTPUT_FROM_ROOT = path.relative(repoRoot, outputPath);

const COMPUTED_AT = '2026-11-23T10:00:00Z';
const ISSUE_SAMPLE = 60;
const AREQ_SAMPLE = 80;
const DETAIL_CHARS = 2500;
const SECTION_LINES = 24;

// -----------------------------------------------------------------------------
// Issues (WSIX-AREQ5)
// -----------------------------------------------------------------------------

const VOCABULARY: readonly WorkspaceIssueStatus[] = ['filed', 'provisional', 'open', 'in_progress'];

export function issueStatus(statusText: string | null): WorkspaceIssueStatus {
  if (!statusText) return 'nonconforming';
  const first = (statusText.trim().split(/\s+/)[0] ?? '').toLowerCase().replace(/[:;,.]+$/, '');
  const token = first === 'in-progress' ? 'in_progress' : first;
  return (VOCABULARY as readonly string[]).includes(token)
    ? (token as WorkspaceIssueStatus)
    : 'nonconforming';
}

function drawerValue(text: string, name: string): string | null {
  const match = new RegExp(`^[ \\t]*:${name}:[ \\t]*(.*)$`, 'm').exec(text);
  const value = match?.[1]?.trim();
  return value ? value : null;
}

function readIssues(root: string): { issues: WorkspaceIssueDetail[]; legacyMarkdown: number } {
  const dir = path.join(root, 'issues');
  if (!existsSync(dir)) return { issues: [], legacyMarkdown: 0 };
  const files = readdirSync(dir).sort();
  const issues = files
    .filter(f => f.endsWith('.org'))
    .map(file => {
      const text = readFileSync(path.join(dir, file), 'utf8');
      const name = file.replace(/\.org$/, '');
      const statusText = drawerValue(text, 'status');
      return {
        name,
        path: `issues/${file}`,
        title: /^#\+TITLE:\s*(.*)$/im.exec(text)?.[1]?.trim() || name,
        status: issueStatus(statusText),
        statusText,
        area: drawerValue(text, 'area'),
        recorded: drawerValue(text, 'recorded') ?? /^(\d{4}-\d{2}-\d{2})/.exec(name)?.[1] ?? null,
        observedIn: drawerValue(text, 'observed_in'),
        text: text.length > DETAIL_CHARS ? text.slice(0, DETAIL_CHARS) : text,
        truncated: text.length > DETAIL_CHARS,
      } satisfies WorkspaceIssueDetail;
    });
  return { issues, legacyMarkdown: files.filter(f => f.endsWith('.md')).length };
}

// -----------------------------------------------------------------------------
// AREQs (WSIX-AREQ6), mirroring crates/ah-areq-ledger (card.rs, milestones.rs)
// -----------------------------------------------------------------------------

const ID = /^([A-Z0-9]+)-AREQ(\d+)$/;
const CITED = /(?<![A-Za-z0-9-])([A-Z0-9]+)-AREQ(\d+)/g;

interface Card
  extends Omit<WorkspaceAreqDetail, 'status' | 'outstanding' | 'milestones' | 'evidence'> {
  tag: 'proposed' | 'approved' | 'rejected' | 'withdrawn' | 'superseded' | null;
}

/** Tracked regular files under `dir` (no symlinks: `specs/Public` loops). */
function walk(root: string, dir: string, accept: (p: string) => boolean): string[] {
  const listed = execFileSync('git', ['ls-files', '-z', '--', dir], {
    cwd: root,
    encoding: 'utf8',
  });
  return listed
    .split('\0')
    .filter(rel => rel && accept(rel))
    .map(rel => path.join(root, rel))
    .filter(full => existsSync(full) && lstatSync(full).isFile())
    .sort();
}

function parseTag(heading: string): { rest: string; raw: string | null; tag: Card['tag'] } {
  const start = heading.indexOf('[status:');
  const end = start < 0 ? -1 : heading.indexOf(']', start);
  if (start < 0 || end < 0) return { rest: heading, raw: null, tag: null };
  const inner = heading.slice(start + '[status:'.length, end).trim();
  const tag: Card['tag'] =
    inner === 'proposed' || inner === 'approved' || inner === 'rejected' || inner === 'withdrawn'
      ? inner
      : inner.startsWith('superseded')
        ? 'superseded'
        : null;
  return { rest: heading.slice(0, start) + heading.slice(end + 1), raw: inner, tag };
}

function headingLevel(line: string): number {
  return /^(#+)\s/.exec(line)?.[1]?.length ?? 0;
}

function readCards(root: string): { cards: Card[]; uncarded: number } {
  const files = walk(root, 'specs', p => p.endsWith('.md'));
  const cards: Card[] = [];
  const seen = new Set<string>();
  let uncarded = 0;
  for (const file of files) {
    const specPath = path.relative(root, file);
    const lines = readFileSync(file, 'utf8').split('\n');
    let fence = false;
    const headings: { index: number; level: number }[] = [];
    lines.forEach((line, index) => {
      if (line.trimStart().startsWith('```')) fence = !fence;
      if (!fence && line.startsWith('#')) headings.push({ index, level: headingLevel(line) });
    });
    headings.forEach((h, hi) => {
      const line = lines[h.index]!;
      const rest = line.replace(/^#+\s+/, '');
      const token = rest.split(/[:\s]/)[0] ?? '';
      const id = ID.exec(token);
      if (!id) return;
      if (h.level !== 3) {
        uncarded += 1;
        return;
      }
      if (seen.has(token)) return;
      seen.add(token);
      const next = headings[hi + 1]?.index ?? lines.length;
      const body = lines
        .slice(h.index + 1, next)
        .join('\n')
        .replace(/^\s*\n|\n\s*$/g, '');
      const { rest: titled, raw, tag } = parseTag(rest.slice(token.length));
      const title = titled
        .replace(/`\s*`/g, '')
        .trim()
        .replace(/^[:\-—–]+/, '')
        .trim();
      // The enclosing section: the nearest heading above at a level above ###.
      let sectionAt = -1;
      for (let j = hi - 1; j >= 0; j--) {
        if (headings[j]!.level < 3) {
          sectionAt = j;
          break;
        }
      }
      const sectionStart = sectionAt >= 0 ? headings[sectionAt]!.index : 0;
      const sectionLevel = sectionAt >= 0 ? headings[sectionAt]!.level : 0;
      const sectionEnd =
        headings.slice(sectionAt + 1).find(x => x.index > h.index && x.level <= sectionLevel)
          ?.index ?? lines.length;
      const sectionLines = lines.slice(sectionStart, sectionEnd);
      cards.push({
        id: token,
        namespace: id[1]!,
        number: Number(id[2]),
        title,
        specPath,
        line: h.index + 1,
        statusTag: raw,
        tag,
        text: body.length > DETAIL_CHARS ? body.slice(0, DETAIL_CHARS) : body,
        section: {
          heading: sectionAt >= 0 ? lines[sectionStart]!.replace(/^#+\s+/, '') : specPath,
          startLine: sectionStart + 1,
          text: sectionLines.slice(0, SECTION_LINES).join('\n'),
          truncated: sectionLines.length > SECTION_LINES,
        },
      });
    });
  }
  return { cards, uncarded };
}

interface Milestone extends WorkspaceAreqMilestone {
  cites: Set<string>;
}

function readMilestones(root: string): Milestone[] {
  const out: Milestone[] = [];
  for (const file of walk(root, 'milestones', p => p.endsWith('.milestones.org'))) {
    const rel = path.relative(root, file);
    const content = readFileSync(file, 'utf8');
    const lines = content.split('\n');
    const hasSection = lines.some(l => l.trimEnd() === '* Milestones');
    let inSection = !hasSection;
    let open: { m: Milestone; cited: string } | null = null;
    let part: 'intro' | 'planning' | 'other' = 'other';
    const close = () => {
      if (open) {
        for (const match of open.cited.matchAll(CITED))
          open.m.cites.add(`${match[1]}-AREQ${match[2]}`);
        out.push(open.m);
      }
      open = null;
    };
    for (const line of lines) {
      if (line.startsWith('* ')) {
        close();
        if (hasSection) inSection = line.slice(2).trim() === 'Milestones';
        continue;
      }
      if (line.startsWith('** ')) {
        close();
        const heading = line.slice(3);
        const colon = heading.indexOf(':');
        const id = colon > 0 ? heading.slice(0, colon).trim() : '';
        if (inSection && /^[A-Za-z][A-Za-z0-9.-]*$/.test(id)) {
          open = {
            m: {
              file: rel,
              id,
              title: heading.slice(colon + 1).trim(),
              status: 'unknown',
              cites: new Set(),
            },
            cited: '',
          };
          part = 'intro';
        }
        continue;
      }
      const current = open as { m: Milestone; cited: string } | null;
      if (!current) continue;
      if (line.startsWith('*** ')) {
        part = ['Spec Changes', 'Requirements'].includes(line.slice(4).trim())
          ? 'planning'
          : 'other';
        continue;
      }
      const status = /^\s*:status:(.*)$/.exec(line);
      if (status) {
        if (part === 'intro' && current.m.status === 'unknown')
          current.m.status = status[1]!.trim();
        continue;
      }
      if (part !== 'other') current.cited += `${line}\n`;
    }
    close();
  }
  return out;
}

/** The Derivation rules' path category, for evidence: test or implementation. */
const SOURCE = /\.(rs|ts|tsx|js|mjs|cjs|py|sh|bash|nix|go|swift|kt|c|h|cc|cpp|m|mm|java|rb|ps1)$/;
export function evidenceKind(p: string): WorkspaceAreqEvidence['kind'] | null {
  if (/(^|\/)(specs|milestones|issues|docs)\//.test(p)) return null;
  if (/(^|\/)(tests|test|__tests__|e2e-tests)\//.test(p) || /(_test\.|\.test\.|\.spec\.)/.test(p)) {
    return 'test';
  }
  return SOURCE.test(p) ? 'implementation' : null;
}

function readEvidence(root: string): Map<string, WorkspaceAreqEvidence[]> {
  const evidence = new Map<string, WorkspaceAreqEvidence[]>();
  let output = '';
  try {
    output = execFileSync(
      'git',
      ['grep', '-o', '-I', '-E', '[A-Z0-9]+-AREQ[0-9]+', 'HEAD', '--', '.'],
      { cwd: root, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024, timeout: 10_000 },
    );
  } catch (error) {
    // `git grep` exits 1 when nothing matches.
    output = (error as { stdout?: string }).stdout ?? '';
  }
  const seen = new Set<string>();
  for (const line of output.split('\n')) {
    const match = /^HEAD:(.*):(?:.*?)([A-Z0-9]+-AREQ[0-9]+)$/.exec(line);
    if (!match) continue;
    const [, file, id] = match as unknown as [string, string, string];
    if (file === OUTPUT_FROM_ROOT) continue;
    const kind = evidenceKind(file);
    if (!kind || seen.has(`${id} ${file}`)) continue;
    seen.add(`${id} ${file}`);
    const list = evidence.get(id) ?? [];
    list.push({ path: file, kind });
    evidence.set(id, list);
  }
  return evidence;
}

function areqStatus(card: Card, cites: Milestone[]): WorkspaceAreqStatus {
  if (card.tag && card.tag !== 'approved') return card.tag;
  if (cites.length === 0) return 'approved';
  return cites.every(m => m.status === 'completed') ? 'implemented' : 'planned';
}

const OUTSTANDING: readonly WorkspaceAreqStatus[] = ['proposed', 'approved', 'planned'];

// -----------------------------------------------------------------------------
// One workspace
// -----------------------------------------------------------------------------

function countBy<T extends string>(keys: readonly T[], values: T[]): Record<T, number> {
  const counts = Object.fromEntries(keys.map(k => [k, 0])) as Record<T, number>;
  for (const v of values) counts[v] += 1;
  return counts;
}

function indexWorkspace(workspaceId: string, root: string) {
  const { issues, legacyMarkdown } = readIssues(root);
  issues.sort(
    (a, b) => (b.recorded ?? '').localeCompare(a.recorded ?? '') || a.name.localeCompare(b.name),
  );
  const { cards, uncarded } = readCards(root);
  const milestones = readMilestones(root);
  const evidence = readEvidence(root);
  const areqs: WorkspaceAreqDetail[] = cards
    .map(card => {
      const cites = milestones.filter(m => m.cites.has(card.id));
      const status = areqStatus(card, cites);
      const { tag: _tag, ...rest } = card;
      return {
        ...rest,
        status,
        outstanding: OUTSTANDING.includes(status),
        milestones: cites.map(({ cites: _c, ...m }) => m),
        evidence: (evidence.get(card.id) ?? []).slice(0, 8),
      };
    })
    .sort((a, b) => a.namespace.localeCompare(b.namespace) || a.number - b.number);

  const issueStatuses = issues.map(i => i.status);
  const areqStatuses = areqs.map(a => a.status);
  const revision = execFileSync('git', ['rev-parse', '--short=12', 'HEAD'], {
    cwd: root,
    encoding: 'utf8',
  }).trim();
  const summary: WorkspaceIndexSummary = {
    workspaceId,
    revision,
    computedAt: COMPUTED_AT,
    issues: {
      live: issueStatuses.filter(s => s !== 'nonconforming').length,
      total: issues.length,
      byStatus: countBy([...VOCABULARY, 'nonconforming'], issueStatuses),
      legacyMarkdown,
    },
    areqs: {
      outstanding: areqs.filter(a => a.outstanding).length,
      total: areqs.length,
      byStatus: countBy(
        ['proposed', 'approved', 'planned', 'implemented', 'rejected', 'superseded', 'withdrawn'],
        areqStatuses,
      ),
      citedOutstanding: areqs.filter(a => a.outstanding && a.evidence.length > 0).length,
      uncarded,
      evidenceComplete: true,
    },
  };
  return { summary, issues, areqs };
}

/** A sample that keeps every status: round-robin over the statuses, each in `order`. */
function sample<T>(
  items: T[],
  key: (item: T) => string,
  size: number,
  order?: (a: T, b: T) => number,
): T[] {
  const groups = new Map<string, T[]>();
  for (const item of items) groups.set(key(item), [...(groups.get(key(item)) ?? []), item]);
  if (order) for (const group of groups.values()) group.sort(order);
  const picked = new Set<T>();
  while (picked.size < Math.min(size, items.length)) {
    for (const group of groups.values()) {
      const next = group.shift();
      if (next !== undefined && picked.size < size) picked.add(next);
    }
  }
  return items.filter(i => picked.has(i));
}

/** A stable scatter over the ids, so the sample is not the alphabet's first namespaces. */
const scatter = (id: string) => [...id].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 7);

const workspaces = [
  { id: 'ws-agent-harbor', root: repoRoot },
  { id: 'ws-platform', root: path.join(repoRoot, 'platform') },
].filter(w => existsSync(path.join(w.root, '.git')));

const generated = workspaces.map(w => {
  const index = indexWorkspace(w.id, w.root);
  const own = index.areqs.filter(a => a.namespace === 'WSIX');
  const rest = index.areqs.filter(a => a.namespace !== 'WSIX');
  const picked = new Set([
    ...own,
    ...sample(
      rest,
      a => (a.evidence.length > 0 ? `${a.status}+` : a.status),
      AREQ_SAMPLE - own.length,
      (a, b) => scatter(a.id) - scatter(b.id),
    ),
  ]);
  return {
    id: w.id,
    summary: index.summary,
    issues: sample(index.issues, i => i.status, ISSUE_SAMPLE),
    areqs: index.areqs.filter(a => picked.has(a)),
  };
});

writeFileSync(outputPath, `${JSON.stringify(generated, null, 1)}\n`);
for (const g of generated) {
  console.log(`${g.id}: ${JSON.stringify({ issues: g.summary.issues, areqs: g.summary.areqs })}`);
}
console.log(`wrote ${path.relative(repoRoot, outputPath)}`);

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Tests and Implementation Details tabs' data (Task-Details-Review-Sidebar.md
 * RS-AREQ5, RS-AREQ6): each milestone's `*** Verification` entries,
 * `*** Implementation Details` and `*** Key Source Files`, read from the
 * milestones files a scope's branches change. The server's milestones route
 * (`GET /api/v1/tasks/{id}/milestones`) sends counts only, so the text is read
 * with the session file route and parsed here; the parse is pure.
 */

import type {
  BranchChanges,
  ChangesApi,
  MilestoneReview,
  VerificationEntry,
  VerificationStatus,
} from './changes-api';

const MILESTONE_HEADING =
  /^\*\*\s+(?:(?:TODO|DONE|DOING|WAITING)\s+)?([A-Za-z][\w.-]*\d[\w.-]*):\s*(.*)$/;

function verificationStatus(value: string): VerificationStatus | undefined {
  const v = value.trim().toLowerCase();
  if (v === 'passing' || v === 'pass' || v === 'passed') return 'passing';
  if (v === 'failing' || v === 'fail' || v === 'failed') return 'failing';
  if (v === 'pending' || v === 'todo' || v === 'planned') return 'pending';
  return undefined;
}

/**
 * The milestones of one `.milestones.org` file. A Verification entry is a
 * list item (`- name: …` or `- [ ] text`), with indented `status:`,
 * `description:` and `file:` lines; an item without a status is pending.
 */
export function parseMilestoneReviews(file: string, content: string): MilestoneReview[] {
  const out: MilestoneReview[] = [];
  let current: MilestoneReview | undefined;
  let section = '';
  let entry: VerificationEntry | undefined;
  const details: string[] = [];
  const flush = () => {
    if (!current) return;
    current.implementationDetails = details.join('\n').trim();
    details.length = 0;
    out.push(current);
    current = undefined;
  };
  for (const raw of content.replace(/\r\n?/g, '\n').split('\n')) {
    const line = raw.trimEnd();
    const heading = MILESTONE_HEADING.exec(line);
    if (heading && !line.startsWith('***')) {
      flush();
      current = {
        file,
        id: heading[1]!,
        title: heading[2]!.replace(/\s+:[\w:]+:\s*$/, '').trim(),
        status: 'planned',
        verifications: [],
        implementationDetails: '',
        keySourceFiles: [],
      };
      section = '';
      entry = undefined;
      continue;
    }
    if (/^\*{1,2}\s/.test(line)) {
      // A level-1 or level-2 heading that is no milestone ends the milestone.
      flush();
      section = '';
      continue;
    }
    if (!current) continue;
    if (line.startsWith('***')) {
      section = line
        .replace(/^\*+\s*/, '')
        .trim()
        .toLowerCase();
      entry = undefined;
      continue;
    }
    const status = /^\s*:status:\s*(\S+)/.exec(line);
    if (status && section === '') {
      current.status = status[1]!;
      continue;
    }
    if (section === 'verification') {
      const item = /^\s*-\s+(?:\[([ xX])\]\s+)?(?:name:\s*)?(.+)$/.exec(line);
      const field = /^\s+(status|description|file):\s*(.+)$/.exec(line);
      if (field && entry) {
        const [, key, value] = field;
        if (key === 'status') entry.status = verificationStatus(value!) ?? entry.status;
        else if (key === 'description') entry.description = value!.trim();
        else entry.file = value!.trim().replace(/^\[\[(?:file:)?([^\]]+)\]\]$/, '$1');
      } else if (item) {
        entry = {
          name: item[2]!.trim(),
          status: item[1] && item[1] !== ' ' ? 'passing' : 'pending',
        };
        current.verifications.push(entry);
      }
    } else if (section === 'implementation details') {
      details.push(raw);
    } else if (section === 'key source files') {
      const item = /^\s*-\s+(?:\[\[(?:file:)?([^\]]+)\](?:\[[^\]]*\])?\]|`([^`]+)`|(\S+))/.exec(
        line,
      );
      const path = item?.[1] ?? item?.[2] ?? item?.[3];
      if (path) current.keySourceFiles.push(path.replace(/[,;:]$/, ''));
    }
  }
  flush();
  return out;
}

/** RS-AREQ5: failing first, then pending, then passing; the file's order within each. */
export function sortVerifications(entries: readonly VerificationEntry[]): VerificationEntry[] {
  const rank: Record<VerificationStatus, number> = { failing: 0, pending: 1, passing: 2 };
  return entries
    .map((e, i) => ({ e, i }))
    .sort((a, b) => rank[a.e.status] - rank[b.e.status] || a.i - b.i)
    .map(x => x.e);
}

export const isMilestonesFile = (path: string) => path.endsWith('.milestones.org');

/** How a page reads the files of a branch session (the session file route). */
export interface MilestoneFileReader {
  /** The milestones files of a session; the record's changed ones are always read too. */
  milestoneFiles?(sessionId: string): Promise<string[]>;
  read(sessionId: string, path: string): Promise<string>;
}

/**
 * The milestones of `branches`: every milestones file a branch changes (and
 * the session's own plans, when the reader lists them), read from the
 * branch's session and parsed. A test file the branch adds marks the entries
 * that name it as added. A file that cannot be read is left out.
 */
export async function readMilestoneReviews(
  branches: readonly BranchChanges[],
  reader: MilestoneFileReader,
): Promise<MilestoneReview[]> {
  const perBranch = await Promise.all(
    branches.map(async branch => {
      const sessionId = branch.sessionId ?? branch.sessionAlias;
      if (!sessionId) return [];
      const changed = branch.record.spec_files.map(f => f.path).filter(isMilestonesFile);
      const listed = (await reader.milestoneFiles?.(sessionId).catch(() => [])) ?? [];
      const files = [...new Set([...changed, ...listed])];
      const added = new Set(
        branch.record.test_files.filter(f => f.status === 'added').map(f => f.path),
      );
      const parsed = await Promise.all(
        files.map(path =>
          reader.read(sessionId, path).then(
            text => parseMilestoneReviews(path, text),
            () => [] as MilestoneReview[],
          ),
        ),
      );
      return parsed.flat().map(m => ({
        ...m,
        ...(branch.branch ? { branch: branch.branch } : {}),
        verifications: m.verifications.map(v =>
          v.file && added.has(v.file) ? { ...v, added: true } : v,
        ),
      }));
    }),
  );
  return perBranch.flat();
}

/** `api` with its milestone reviews read through `reader` (production). */
export function withMilestoneReviews(api: ChangesApi, reader: MilestoneFileReader): ChangesApi {
  return {
    ...api,
    milestoneReviews: branches => readMilestoneReviews(branches, reader),
    // The Specs tab's renderers read their documents through the same route.
    readFile: (sessionId, path) => reader.read(sessionId, path),
  };
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A milestones file (ah-lib/specs/Milestones-Files.md § Inline Document
 * Structure) as the Milestones renderer's input: the document's next steps
 * and current milestone, each milestone with its status, dependencies and
 * deliverable rows (the shared MilestoneTracker's model), and what the
 * session changed per milestone. Pure.
 */

import type { Milestone, MilestoneStatus } from '@agent-harbor/webui-shared/viewmodel/milestone-vm';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

import type { LoadedSpecDocument } from './spec-document';

const HEADING = /^\*\*\s+(?:(?:TODO|DONE|DOING|WAITING)\s+)?([A-Za-z][\w.-]*\d[\w.-]*):\s*(.*)$/;

export interface MilestonePlan {
  title?: string;
  nextSteps?: string;
  currentMilestone?: string;
  milestones: Milestone[];
  /** `:status:` as written (the tracker's four states fold `partially_completed` and `superseded`). */
  statusText: Map<string, string>;
}

/** The format's statuses on the tracker's four (Milestones-Files.md § Milestone Properties). */
export function trackerStatus(status: string): MilestoneStatus {
  switch (status.toLowerCase()) {
    case 'completed':
    case 'done':
    case 'superseded':
      return 'completed';
    case 'in_progress':
    case 'partially_completed':
      return 'in_progress';
    case 'blocked':
      return 'blocked';
    default:
      return 'planned';
  }
}

export function parseMilestonePlan(text: string): MilestonePlan {
  const plan: MilestonePlan = { milestones: [], statusText: new Map() };
  const title = /^#\+title:\s*(.*)$/im.exec(text)?.[1]?.trim();
  if (title) plan.title = title;
  const next = /^\s*:next_steps:\s*(.+)$/m.exec(text)?.[1]?.trim();
  if (next) plan.nextSteps = next;
  const current = /^\s*:current_milestone:\s*(\S+)/m.exec(text)?.[1];
  if (current) plan.currentMilestone = current;
  let m: Milestone | undefined;
  let section = '';
  for (const raw of text.replace(/\r\n?/g, '\n').split('\n')) {
    const line = raw.trimEnd();
    const h = HEADING.exec(line);
    if (h && !line.startsWith('***')) {
      m = {
        id: h[1]!,
        title: h[2]!.replace(/\s+:[\w:]+:\s*$/, '').trim(),
        status: 'planned',
        deliverables: [],
        dependsOn: [],
      };
      plan.milestones.push(m);
      section = '';
      continue;
    }
    if (/^\*{1,2}\s/.test(line)) {
      m = undefined;
      continue;
    }
    if (!m) continue;
    if (line.startsWith('***')) {
      section = line
        .replace(/^\*+\s*/, '')
        .trim()
        .toLowerCase();
      continue;
    }
    if (section === '') {
      const status = /^\s*:status:\s*(\S+)/.exec(line);
      if (status) {
        m.status = trackerStatus(status[1]!);
        plan.statusText.set(m.id, status[1]!);
      }
      const deps = /^\s*:depends_on:\s*(.*)$/.exec(line);
      if (deps) m.dependsOn = deps[1]!.split(/[\s,]+/).filter(Boolean);
      continue;
    }
    if (section === 'deliverables') {
      const row = /^\s*-\s+\[([ xX-])\]\s+(.+)$/.exec(line);
      if (row)
        m.deliverables.push({ text: row[2]!.trim(), done: row[1] === 'x' || row[1] === 'X' });
    }
  }
  return plan;
}

export type MilestoneChange =
  | { kind: 'added' }
  | { kind: 'removed'; title: string }
  | { kind: 'modified'; details: string[] };

/** Per milestone id: added, removed, or what moved (status, deliverables ticked or added). */
export function diffMilestonePlans(
  before: MilestonePlan | undefined,
  after: MilestonePlan,
): Map<string, MilestoneChange> {
  const out = new Map<string, MilestoneChange>();
  if (!before) return out;
  const old = new Map(before.milestones.map(m => [m.id, m]));
  for (const m of after.milestones) {
    const b = old.get(m.id);
    if (!b) {
      out.set(m.id, { kind: 'added' });
      continue;
    }
    const details: string[] = [];
    const bs = before.statusText.get(m.id) ?? b.status;
    const as = after.statusText.get(m.id) ?? m.status;
    // The statuses as the file writes them (`:status:` values).
    if (bs !== as) details.push(`${bs.replace(/_/g, ' ')} → ${as.replace(/_/g, ' ')}`);
    const done = (x: Milestone) => new Set(x.deliverables.filter(d => d.done).map(d => d.text));
    const ticked = [...done(m)].filter(text => !done(b).has(text)).length;
    if (ticked) {
      const count = ticked;
      details.push(
        format(tn('{$count} deliverable done', '{$count} deliverables done', { count })),
      );
    }
    const texts = new Set(b.deliverables.map(d => d.text));
    const added = m.deliverables.filter(d => !texts.has(d.text)).length;
    if (added) {
      const count = added;
      details.push(
        format(tn('{$count} deliverable added', '{$count} deliverables added', { count })),
      );
    }
    if (b.title !== m.title) details.push(format(t({ ctx: 'milestone change' })`renamed`));

    if (details.length) out.set(m.id, { kind: 'modified', details });
  }
  for (const b of before.milestones) {
    if (!after.milestones.some(m => m.id === b.id))
      out.set(b.id, { kind: 'removed', title: b.title });
  }
  return out;
}

export interface MilestonesInput {
  path: string;
  plan: MilestonePlan;
  changes: Map<string, MilestoneChange>;
}

export function milestonesInput(loaded: LoadedSpecDocument): MilestonesInput | undefined {
  const file = loaded.files[0];
  if (!file) return undefined;
  const text = file.head ?? file.base;
  if (text === undefined) return undefined;
  const plan = parseMilestonePlan(text);
  const before =
    file.status === 'added'
      ? { milestones: [], statusText: new Map<string, string>() }
      : file.baseKnown && file.base !== undefined
        ? parseMilestonePlan(file.base)
        : undefined;
  return { path: file.path, plan, changes: diffMilestonePlans(before, plan) };
}

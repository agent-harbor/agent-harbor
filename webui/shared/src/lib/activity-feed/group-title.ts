/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Compact group row's title ladder (activity-feed-gui.md FST-B-48): the
 * candidate titles of a run of work calls, most detailed first, least
 * detailed last. The row shows the first candidate that fits its line
 * (`FitTitle` in ActivityFeedView.tsx); only the last one is ever cut with an ellipsis.
 *
 *  - files (reads, edits): `Read utils.rs` → `Read utils.rs, config.toml,
 *    lib.rs` → `Read utils.rs, config.toml, +1` → … → `Read 3 files`;
 *  - searches: the patterns, then `+N`, then `searched N patterns`;
 *  - commands: the full command lines (production's CommandLine) → one
 *    command at a time to its names (the longest plain command first,
 *    pipelines last) → command names only, a pipeline or chain as its names joined by its
 *    operators (`cargo, rg | sort | head`) → `+N` → `Ran N commands`;
 *  - other tools: their names → `+N` → `used N tools`;
 *  - a mixed run joins one segment per kind (`Read utils.rs, edited
 *    lib.rs, ran cargo test`) and steps down the segment that is currently
 *    the longest first, ending at `Read 3 files, edited 2 files, ran 5
 *    commands`.
 *
 * Pure: the same members give the same ladder.
 */

import { format, t, tn } from '../../l10n';
import { workKindOf, type WorkKind } from './gui-styles.js';
import { splitCommand, type FeedItem } from './feed-items.js';

/** A piece of a segment: plain text, or one call's full command line (rendered by CommandLine). */
export type TitlePart = { text: string; command?: FeedItem };

export interface TitleSegment {
  kind: WorkKind;
  /** Lower case (`read`, `edited`, `ran`); the first segment's is capitalized when drawn. */
  verb: string;
  /** Joined by `, `. */
  parts: TitlePart[];
}

export interface TitleCandidate {
  segments: TitleSegment[];
  /** The candidate as plain text (tests, tooltips, a measure of its length). */
  text: string;
}

/** At most this many names are listed before `+N` takes over. */
const MAX_NAMES = 6;
/** At most this many full command lines are listed (more go straight to names). */
const MAX_COMMANDS = 3;

/**
 * Each kind's verb, lower case, in the current locale. A title is the verbs
 * and their lists joined by `, ` (`Read a.rs, edited b.rs`), its first
 * letter capitalized.
 */
function verbOf(kind: WorkKind): string {
  switch (kind) {
    case 'read':
      return format(t({ ctx: 'run title verb, before the files read' })`read`);
    case 'edit':
      return format(t({ ctx: 'run title verb, before the files edited' })`edited`);
    case 'search':
      return format(t({ ctx: 'run title verb, before the patterns searched' })`searched`);
    case 'command':
      return format(t({ ctx: 'run title verb, before the commands run' })`ran`);
    case 'tool':
      return format(t({ ctx: 'run title verb, before the tools used' })`used`);
  }
}

const baseName = (path: string) => path.split('/').pop() || path;

/** The command a call ran, its first line (a multi-line command ends in ` …`). */
export function commandText(item: FeedItem): string {
  const command = (item.command ?? item.subject ?? item.title).trim();
  const lines = command.split('\n');
  return lines.length > 1 ? `${lines[0]!.trimEnd()} …` : command;
}

/** A stage's program name: its first word after any `VAR=value`, without a directory. */
function programOf(stage: string): string {
  const words = stage.trim().split(/\s+/);
  const word = words.find(w => !/^[A-Za-z_][A-Za-z0-9_]*=/.test(w)) ?? words[0] ?? '';
  return baseName(word.replace(/^['"(]+|['")]+$/g, '')) || stage.trim();
}

/** `cargo`, or a pipeline / chain as its names joined by its operators: `rg | sort | head`. */
export function commandNames(item: FeedItem): string {
  const command = item.command ?? item.subject ?? item.title;
  return splitCommand(command)
    .map((stage, i) => (i === 0 || !stage.op ? '' : ` ${stage.op} `) + programOf(stage.command))
    .join('');
}

/** A search's pattern (the call's `pattern` / `query` argument), else its subject. */
export function patternOf(item: FeedItem): string {
  for (const raw of item.rawEvents ?? []) {
    const args = (raw as { tool_args?: Record<string, unknown> })?.tool_args;
    const pattern = args?.['pattern'] ?? args?.['query'] ?? args?.['regex'];
    if (typeof pattern === 'string' && pattern) return pattern;
  }
  return item.subject || item.title;
}

const unique = (names: string[]) => [...new Set(names.filter(Boolean))];

/** `a, b, c` → `a, b, +1` → `a, +2` (each a list of parts), then the count. */
function nameLadder(names: string[], kind: WorkKind, calls: number): TitlePart[][] {
  const out: TitlePart[][] = [];
  const n = names.length;
  for (let k = Math.min(n, MAX_NAMES); k >= 1; k--) {
    const parts: TitlePart[] = names.slice(0, k).map(text => ({ text }));
    if (k < n) parts.push({ text: `+${n - k}` });
    out.push(parts);
  }
  out.push([{ text: countText(kind, calls) }]);
  return out;
}

/** A kind's count, as it follows its verb (`3 files`, `2 commands`). */
function countText(kind: WorkKind, n: number): string {
  const count = n;
  switch (kind) {
    case 'read':
      return format(tn('{$count} file', '{$count} files', { count }, { ctx: 'after "read"' }));
    case 'edit':
      return format(tn('{$count} file', '{$count} files', { count }, { ctx: 'after "edited"' }));
    case 'search':
      return format(
        tn('{$count} pattern', '{$count} patterns', { count }, { ctx: 'after "searched"' }),
      );
    case 'command':
      return format(tn('{$count} command', '{$count} commands', { count }, { ctx: 'after "ran"' }));
    case 'tool':
      return format(tn('{$count} tool', '{$count} tools', { count }, { ctx: 'after "used"' }));
  }
}

/** One kind's segments, most detailed first. */
function kindLadder(kind: WorkKind, calls: FeedItem[]): TitleSegment[] {
  const verb = verbOf(kind);
  const seg = (parts: TitlePart[]): TitleSegment => ({ kind, verb, parts });
  switch (kind) {
    case 'read':
    case 'edit': {
      const names = unique(calls.map(c => baseName(c.diff?.path || c.fullPath || c.subject)));
      return nameLadder(names, kind, calls.length).map(seg);
    }
    case 'search':
      return nameLadder(unique(calls.map(patternOf)), kind, calls.length).map(seg);
    case 'command': {
      // Every full line, then one command at a time to its names — the
      // longest plain command first, pipes last (their line carries the
      // stage results and the pipe bytes, FST-B-53) — then the names alone.
      const full: TitleSegment[] = [];
      if (calls.length <= MAX_COMMANDS) {
        const reduced = new Set<FeedItem>();
        const piped = (c: FeedItem) =>
          Number(c.pipeline?.stages.some(st => st.op === '|') ?? false);
        const order = [...calls].sort(
          (a, b) => piped(a) - piped(b) || commandText(b).length - commandText(a).length,
        );
        for (const next of [...order, undefined]) {
          if (reduced.size === calls.length) break;
          full.push(
            seg(
              calls.map(c =>
                reduced.has(c) ? { text: commandNames(c) } : { text: commandText(c), command: c },
              ),
            ),
          );
          if (next) reduced.add(next);
        }
      }
      const names = unique(calls.map(commandNames));
      return [...full, ...nameLadder(names, kind, calls.length).map(seg)];
    }
    default:
      return nameLadder(unique(calls.map(c => c.verb || c.title)), kind, calls.length).map(seg);
  }
}

const segmentText = (segment: TitleSegment) =>
  `${segment.verb} ${segment.parts.map(p => p.text).join(', ')}`;

/** A candidate's plain text: `Read a.rs, edited b.rs, ran cargo test`. */
export function candidateText(segments: readonly TitleSegment[]): string {
  const text = segments.map(segmentText).join(', ');
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** The run's title ladder: most detailed first; the last is the counts (`Read 3 files, ran 2 commands`). */
export function groupTitleLadder(members: readonly FeedItem[]): TitleCandidate[] {
  const byKind = new Map<WorkKind, FeedItem[]>();
  for (const member of members) {
    const kind = workKindOf(member);
    if (!kind) continue;
    byKind.set(kind, [...(byKind.get(kind) ?? []), member]);
  }
  const ladders = [...byKind].map(([kind, calls]) => kindLadder(kind, calls));
  if (ladders.length === 0) return [];
  const at = ladders.map(() => 0);
  const current = () => ladders.map((ladder, i) => ladder[at[i]!]!);
  const out: TitleCandidate[] = [];
  const emit = () => {
    const segments = current();
    out.push({ segments, text: candidateText(segments) });
  };
  emit();
  for (;;) {
    // Step down the longest segment that can still shrink.
    let pick = -1;
    let longest = -1;
    for (const [i, ladder] of ladders.entries()) {
      if (at[i]! >= ladder.length - 1) continue;
      const length = segmentText(ladder[at[i]!]!).length;
      if (length > longest) {
        longest = length;
        pick = i;
      }
    }
    if (pick < 0) break;
    at[pick] = at[pick]! + 1;
    emit();
  }
  return out;
}

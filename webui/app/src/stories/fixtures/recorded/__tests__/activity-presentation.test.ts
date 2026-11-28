/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AFP-AREQ6: the presentation rules over the recorded sessions the stand-ins
 * replay. For each recording and each level, a snapshot of the rows; and
 * AFP-AREQ1's completeness: expanding everything reaches every event.
 *
 * The snapshot leaves out what changes between two recordings of one
 * scenario (times, event indices, the number of the recorder's own
 * observations, the order in which parallel or concurrent calls finish): it
 * is the rows as a reader sees them.
 */

import { describe, expect, it } from 'vitest';

import {
  expandableRowIds,
  flattenRows,
  presentActivity,
  rowEvents,
  type ActivityRow,
  type Verbosity,
} from '@agent-harbor/webui-shared/lib/activity-presentation';
import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';

import { RECORDED_FIXTURES, recordedEventsWithFileEdits } from '../index';

const LEVELS: Verbosity[] = [0, 1, 2, 3];

/** Without the ids and names an agent makes up per run. */
function stable(text: string): string {
  return text
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, '<id>')
    .replace(/"nickname":"[^"]*"/g, '"nickname":"<name>"');
}

/** A sub-agent's `Done (… · 10s)` without its time: how long it ran is the run's own. */
function withoutDuration(detail: string): string {
  return detail.replace(/\d[\d.]*(?:ms|s|m|h)(?: \d[\d.]*(?:ms|s|m|h))*\)$/, '<time>)');
}

/** A command row that succeeded: a call, or a group of them ("Ran 3 commands", "Used 2 tools"). */
function ranCommand(row: ActivityRow): boolean {
  return (
    row.category === 'command' && (row.kind === 'event' || row.kind === 'group') && row.failed === 0
  );
}

/**
 * Commands that succeeded, as one block: their count and the calls, sorted.
 * Calls the agent made in parallel finish in any order, so which neighbours
 * fall into one "Ran N commands" group (a failure landing between them splits
 * it) is the run's own; that they ran, and how many, is the rules'. The count
 * is of the calls listed (the recorder's own rows are left out, as below); a
 * single call is its own row, as the rules show it.
 */
function describeCommands(rows: readonly ActivityRow[], depth: number): string[] {
  const calls = rows
    .flatMap(row => (row.kind === 'group' ? row.members : [row]))
    .filter(row => row.kind !== 'technical' && row.kind !== 'hidden');
  if (calls.length <= 1) return describeRows(calls, depth);
  const head = `${'  '.repeat(depth)}${'commands'.padEnd(10)}${'command'.padEnd(9)}${calls.length} calls, however grouped`;
  return [head, ...describeRows(calls, depth + 1).sort()];
}

function describeRows(rows: readonly ActivityRow[], depth = 0): string[] {
  const lines: string[] = [];
  rows.forEach((row, index) => {
    const pad = '  '.repeat(depth);
    // Where the recorder's own events fall varies between two recordings of
    // one scenario: the technical rows are left out (level 3 shows them; the
    // completeness check below counts them), and of the hidden runs only the
    // session's first (the initial metadata) is listed.
    if (row.kind === 'technical') return;
    if (row.kind === 'hidden') {
      if (depth === 0 && index === 0) lines.push(`${pad}· hidden ·`);
      return;
    }
    // A run's or a turn's rows: calls the agent made in parallel finish in
    // any order, so the members are listed sorted and a group's subjects
    // (which name its first call) are left out.
    if (row.kind === 'summary' || row.kind === 'group') {
      const head =
        row.kind === 'summary'
          ? `${pad}summary   Worked · ${row.detail}`
          : `${pad}${row.kind.padEnd(10)}${row.category.padEnd(9)}${row.title}`;
      // A summary's commands are one block (describeCommands).
      const commands = row.kind === 'summary' ? row.members.filter(ranCommand) : [];
      const others = row.members.filter(member => !commands.includes(member));
      const members = [
        ...describeRows(others, depth + 1),
        ...(commands.length > 0 ? describeCommands(commands, depth + 1) : []),
      ];
      lines.push(head, ...members.sort());
      return;
    }
    const state = row.state === 'ok' ? '' : ` [${row.state}]`;
    const title = stable(row.title.split('\n')[0]!).slice(0, 90);
    // A search that succeeded is listed without its output's first line:
    // `grep -r` lists the files in the file system's order, not the rules'.
    const shown =
      row.category === 'search' && row.state === 'ok'
        ? ''
        : row.category === 'subagent'
          ? withoutDuration(row.detail)
          : row.detail;
    const detail = shown ? ` · ${stable(shown).slice(0, 70)}` : '';
    const line = `${pad}${row.kind.padEnd(10)}${row.category.padEnd(9)}${title}${detail}${state}`;
    lines.push(line, ...describeRows(row.members, depth + 1));
  });
  return lines;
}

/**
 * The rows as blocks (a row and its members), the blocks of each stretch of
 * work between two messages sorted: calls the agent made in parallel finish
 * in any order, so their place in a stretch is the run's own, not the rules'.
 * A stretch's commands that succeeded are one block (describeCommands).
 *
 * While a sub-agent runs, its calls and the parent's interleave by timing: a
 * child's command lands before or after a message of the parent's. So the
 * commands that start inside a sub-agent's span (up to its last event) are
 * one block, listed when the span ends, whatever stretch they fell in.
 */
function describeStable(rows: readonly ActivityRow[]): string {
  const out: string[] = [];
  let stretch: string[] = [];
  let commands: ActivityRow[] = [];
  let spanEnd = -1;
  let spanCommands: ActivityRow[] = [];
  const flush = () => {
    if (commands.length > 0) stretch.push(describeCommands(commands, 0).join('\n'));
    out.push(...stretch.sort());
    stretch = [];
    commands = [];
  };
  const endSpan = () => {
    flush();
    if (spanCommands.length > 0) out.push(describeCommands(spanCommands, 0).join('\n'));
    spanCommands = [];
    spanEnd = -1;
  };
  rows.forEach((row, index) => {
    const events = rowEvents(row);
    if (spanEnd >= 0 && events.length > 0 && Math.min(...events) > spanEnd) endSpan();
    const block = describeRows([row]).join('\n');
    if (index === 0 && row.kind === 'hidden') {
      out.push('· hidden ·');
      return;
    }
    if (!block || row.kind === 'hidden') return;
    if (ranCommand(row)) {
      (spanEnd >= 0 ? spanCommands : commands).push(row);
      return;
    }
    if (row.kind === 'event' && row.category === 'subagent') {
      spanEnd = Math.max(spanEnd, ...events);
    }
    const message =
      row.kind === 'event' &&
      (row.category === 'user' || row.category === 'message' || row.category === 'question');
    if (message) {
      flush();
      out.push(block);
    } else stretch.push(block);
  });
  endSpan();
  return out.join('\n');
}

describe('afp_areq6 the presentation of the recorded sessions', () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording);
    for (const level of LEVELS) {
      it(`${recording.meta.name} at level ${level}`, () => {
        const rows = presentActivity(events, level, { live: false });
        expect(describeStable(rows)).toMatchSnapshot();

        // AFP-AREQ1: every event in exactly one row, reachable by expanding.
        const covered = rows.flatMap(rowEvents).sort((a, b) => a - b);
        expect(covered).toEqual(events.map((_, index) => index));
        const flat = flattenRows(rows, expandableRowIds(rows));
        const shown = flat.flatMap(({ row }) => row.events).sort((a, b) => a - b);
        expect(shown).toEqual(events.map((_, index) => index));
      });
    }

    it(`${recording.meta.name}: the default level hides its technical events`, () => {
      const rows = presentActivity(events, 1, { live: false });
      expect(rows.some(row => row.kind === 'technical')).toBe(false);
      expect(rows.length).toBeLessThan(presentActivity(events, 3, { live: false }).length);
    });
  }
});

/** Every row at any depth of `rows`. */
function allRows(rows: readonly ActivityRow[]): ActivityRow[] {
  return rows.flatMap(row => [row, ...allRows(row.members)]);
}

describe('afp_areq5 the agent messages and thoughts of the recordings', () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording) as unknown as Array<
      Record<string, unknown>
    >;
    it(`${recording.meta.name}: a message names its model, and only reasoning is a thought`, () => {
      for (const level of LEVELS) {
        const rows = allRows(presentActivity(events, level, { live: false }));
        const messages = rows.filter(row => row.kind === 'event' && row.category === 'message');
        expect(messages.length).toBeGreaterThan(0);
        for (const row of messages) expect(modelDisplayName(row.model)).not.toBe('');
        for (const row of rows.filter(r => r.kind === 'event' && r.category === 'thought')) {
          expect(events[row.primary]?.['reasoning']).toBeTruthy();
        }
      }
    });
  }
});

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/;

describe('afp_areq3b a sub-agent of the recordings is one row', () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording) as unknown as Array<
      Record<string, unknown>
    >;
    const spawned = events.filter(
      event =>
        event['type'] === 'tool_use' &&
        /^(task|agent|spawn_agent)$/i.test(String(event['tool_name'])),
    ).length;
    if (spawned === 0) continue;
    it(`${recording.meta.name}: its call, prompt and report are one row, with no raw ids`, () => {
      for (const level of LEVELS) {
        const rows = allRows(presentActivity(events, level, { live: false }));
        const subagents = rows.filter(row => row.kind === 'event' && row.category === 'subagent');
        expect(subagents).toHaveLength(spawned);
        for (const row of subagents) {
          expect(row.title).toMatch(/^Agent\(.+\)$/);
          expect(row.detail).toMatch(/^Done \(.+\)$/);
          expect(row.text?.trim()).toBeTruthy();
          // The report is shown once: no message row repeats it.
          const report = row.text!.replace(/\s+/g, ' ').trim();
          const repeats = rows.filter(
            other =>
              other !== row &&
              other.kind === 'event' &&
              (other.text ?? '').replace(/\s+/g, ' ').trim().includes(report),
          );
          expect(repeats.map(r => r.title)).toEqual([]);
        }
        for (const row of rows.filter(r => r.kind !== 'technical' && r.kind !== 'hidden')) {
          const shown = `${row.title}\n${row.detail}\n${row.text ?? ''}`;
          expect(shown).not.toMatch(UUID);
          expect(shown).not.toMatch(/^Sub-agent \S+ completed:|<task-notification>/m);
          // The sub-agent's prompt is not the user's message.
          if (row.kind === 'event' && row.category === 'user') {
            expect(row.text).not.toMatch(
              /^You are a (disposable )?sub-agent|^Create comprehensive unit tests/,
            );
          }
        }
      }
    });
  }
});

describe('afp_areq2 the refused calls of the recordings are hidden', () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording) as unknown as Array<
      Record<string, unknown>
    >;
    const refused = events
      .map((event, index) => ({ event, index }))
      .filter(({ event }) => /^\s*unsupported call:/.test(String(event['tool_output'] ?? '')));
    if (refused.length === 0) continue;
    it(`${recording.meta.name}: "unsupported call: …" takes no row below level 3`, () => {
      for (const level of [0, 1, 2] as Verbosity[]) {
        const rows = presentActivity(events, level, { live: false });
        const visible = allRows(rows).filter(
          row => row.kind !== 'hidden' && row.kind !== 'technical',
        );
        for (const row of visible) {
          expect(`${row.title} ${row.detail} ${row.text ?? ''}`).not.toContain('unsupported call');
        }
        // Each is reachable: in a hidden run's members (AFP-AREQ1).
        const hidden = allRows(rows)
          .filter(row => row.kind === 'technical')
          .flatMap(row => row.events);
        for (const { index } of refused) expect(hidden).toContain(index);
      }
    });
  }
});

describe("the runner's keystrokes in the recordings are not questions", () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording) as unknown as Array<
      Record<string, unknown>
    >;
    const inputs = events
      .filter(event => event['type'] === 'user_input')
      .map(event => String(event['content']).replace(/\s+/g, ' ').trim());
    it(`${recording.meta.name}: neither a typed prompt nor \`/exit\` is an agent question`, () => {
      for (const event of events.filter(e => e['type'] === 'agent_question')) {
        const prompt = String(event['prompt'] ?? '');
        const options = (event['options'] as Array<{ label?: string }> | undefined) ?? [];
        const typed = options
          .map(option => option.label ?? '')
          .join(' ')
          .replace(/\s+/g, ' ')
          .trim();
        expect(prompt.trimStart()).not.toMatch(/^❯/);
        expect(options.map(option => option.label ?? '')).not.toContainEqual(
          expect.stringMatching(/^\/exit\b/),
        );
        expect(inputs.some(input => typed !== '' && input.startsWith(typed))).toBe(false);
      }
      for (const level of LEVELS) {
        for (const row of allRows(presentActivity(events, level, { live: false }))) {
          if (row.category !== 'question') continue;
          expect(row.title).not.toMatch(/^\s*❯|\/exit/);
        }
      }
    });
  }
});

describe("the recordings' harness nudges are not the user's messages", () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording) as unknown as Array<
      Record<string, unknown>
    >;
    it(`${recording.meta.name}: no user row is a "no visible output" nudge`, () => {
      for (const level of LEVELS) {
        for (const row of allRows(presentActivity(events, level, { live: false }))) {
          if (row.kind === 'event' && row.category === 'user') {
            expect(row.text).not.toMatch(/^\[Your previous response had no visible output/);
          }
        }
      }
    });
  }
});

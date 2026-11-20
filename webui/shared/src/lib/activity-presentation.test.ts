/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The presentation rules (specs/Activity-Feed-Presentation.md) over small
 * synthetic sessions, one rule each; the recordings' snapshots and the
 * completeness check over every level are in webui/app (AFP-AREQ6).
 */

import { describe, expect, it } from 'vitest';

import {
  classifyEvent,
  expandableRowIds,
  flattenRows,
  hiddenAfter,
  nextVerbosity,
  parseVerbosity,
  presentActivity,
  rowEvents,
  rowIndexAtTime,
  type ActivityRow,
  type Verbosity,
} from './activity-presentation.js';

let clock = 1_000_000;
const at = (step = 1000) => (clock += step);

const user = (content: string) => ({ type: 'user_input', content, timestamp: at() });
const message = (thought: string) => ({ type: 'thought', thought, timestamp: at() });
const thinking = (thought: string) => ({
  type: 'thought',
  thought,
  reasoning: 'session-file:thinking',
  timestamp: at(),
});
const log = () => ({ type: 'log', level: 'info', message: 'metadata', timestamp: at(10) });
function call(
  id: string,
  tool: string,
  args: Record<string, unknown>,
  output = 'ok',
  extra: Record<string, unknown> = {},
) {
  const start = at();
  return [
    { type: 'tool_use', tool_name: tool, tool_args: args, tool_execution_id: id, timestamp: start },
    {
      type: 'tool_result',
      tool_name: tool,
      tool_output: output,
      tool_execution_id: id,
      status: 'completed',
      timestamp: start + 50,
      ...extra,
    },
  ];
}
const read = (id: string, path: string) =>
  call(id, 'Read', { file_path: path }, '1\tline\n2\tline\n');
const bash = (id: string, command: string, output = 'done', extra = {}) =>
  call(id, 'Bash', { command }, output, extra);

function allEvents(rows: readonly ActivityRow[]): number[] {
  return rows.flatMap(rowEvents).sort((a, b) => a - b);
}

describe('afp_areq2 technical events are hidden', () => {
  it('take no row at the default level; one marker at the session start', () => {
    const events = [log(), log(), user('Go'), log(), message('Done.')];
    const rows = presentActivity(events, 1);
    expect(rows.map(row => row.kind)).toEqual(['hidden', 'event', 'hidden', 'event']);
    expect(rows[0]!.marker).toBe(true); // the initial metadata
    expect(rows[2]!.marker).toBe(false); // shown from level 2
    expect(presentActivity(events, 2)[2]!.marker).toBe(true);
    // "Show hidden events here (N)" on the user's row.
    expect(hiddenAfter(rows, 1)?.members).toHaveLength(1);
    // Level 3: inline as quiet rows.
    expect(presentActivity(events, 3).map(row => row.kind)).toEqual([
      'technical',
      'technical',
      'event',
      'technical',
      'event',
    ]);
  });
});

describe('afp_areq3 runs coalesce', () => {
  it('a run of reads is one row naming the count and the files', () => {
    const events = [
      user('Read'),
      ...read('a', '/w/src/auth.rs'),
      ...read('b', '/w/src/session.rs'),
      ...read('c', '/w/x.rs'),
      ...read('d', '/w/y.rs'),
    ];
    const rows = presentActivity(events, 1);
    expect(rows).toHaveLength(2);
    expect(rows[1]).toMatchObject({
      kind: 'group',
      title: 'Read 4 files',
      detail: 'auth.rs, session.rs, +2',
    });
    expect(rows[1]!.members).toHaveLength(4);
    // Level 2: every call on its own row.
    expect(presentActivity(events, 2)).toHaveLength(5);
  });

  it('mixed kinds read "Used N tools" with the tools in order', () => {
    const events = [
      ...read('a', 'a.rs'),
      ...read('b', 'b.rs'),
      ...call('g', 'Grep', { pattern: 'fn' }),
      ...bash('c', 'cargo build'),
    ];
    const [group] = presentActivity(events, 1);
    expect(group).toMatchObject({ title: 'Used 4 tools', detail: 'Read ×2, Grep, Bash' });
  });

  it('a failure breaks the run and is a row of its own', () => {
    const events = [
      ...bash('a', 'make a'),
      ...bash('b', 'make b'),
      ...bash('c', 'make c', 'Exit code 1', { status: 'failed' }),
      ...bash('d', 'make d'),
      ...bash('e', 'make e'),
    ];
    const rows = presentActivity(events, 1);
    expect(rows.map(row => [row.kind, row.title, row.state])).toEqual([
      ['group', 'Ran 2 commands', 'ok'],
      ['event', 'Bash(make c)', 'failed'],
      ['group', 'Ran 2 commands', 'ok'],
    ]);
    expect(rows[1]!.detail).toBe('Error: Exit code 1');
  });

  it('messages, questions, sub-agents and a long gap break a run; thoughts fold in', () => {
    const events = [
      ...bash('a', 'one'),
      thinking('Next, the second.'),
      ...bash('b', 'two'),
      message('Halfway.'),
      ...bash('c', 'three'),
      ...bash('d', 'four'),
    ];
    clock += 61_000;
    events.push(
      ...bash('e', 'five'),
      ...call('t', 'Task', { description: 'tests' }),
      ...bash('f', 'six'),
    );
    const rows = presentActivity(events, 1);
    expect(rows.map(row => row.title)).toEqual([
      'Ran 2 commands',
      'Halfway.',
      'Ran 2 commands',
      'Bash(five)',
      'Task(tests)',
      'Bash(six)',
    ]);
    expect(rows[0]!.members.map(row => row.category)).toEqual(['command', 'thought', 'command']);
  });

  it('a group keeps its running state', () => {
    const events = [
      ...bash('a', 'one'),
      {
        type: 'tool_use',
        tool_name: 'Bash',
        tool_args: { command: 'two' },
        tool_execution_id: 'b',
        timestamp: at(),
      },
    ];
    expect(presentActivity(events, 1)[0]!.state).toBe('running');
    expect(presentActivity(events, 1, { live: false })[0]!.state).toBe('ok');
  });
});

describe('afp_areq3b the same fact is shown once', () => {
  it('tool_use and tool_result are one row', () => {
    const rows = presentActivity(bash('a', 'ls'), 2);
    expect(rows).toHaveLength(1);
    expect(rows[0]!.events).toEqual([0, 1]);
  });

  it('the recorder observation of a command merges into the call', () => {
    const events = [
      ...bash('a', 'cargo test'),
      {
        type: 'tool_execution',
        tool_name: 'Bash',
        tool_args: { command: 'cargo test' },
        tool_output: 'ok',
        timestamp: at(10),
      },
    ];
    expect(presentActivity(events, 2)).toHaveLength(1);
  });

  it('a file_edit and the diff of the same file merge into the edit call', () => {
    const events = [
      ...call('w', 'Write', { file_path: '/w/src/utils.rs' }, 'File created'),
      {
        type: 'file_edit',
        file_path: 'src/utils.rs',
        lines_added: 20,
        lines_removed: 0,
        ts: new Date(at(10)).toISOString(),
      },
      { type: 'diff', path: 'src/utils.rs', ts: new Date(at(10)).toISOString() },
    ];
    const rows = presentActivity(events, 2);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ title: 'Write(/w/src/utils.rs)', detail: '+20 −0' });
    expect(presentActivity(events, 3)[0]!.sources).toEqual([
      'tool_use',
      'tool_result',
      'file_edit',
      'diff',
    ]);
  });

  it('an agent message that only repeats the command it ran', () => {
    const events = [message('cargo test'), ...bash('a', 'cargo test')];
    const rows = presentActivity(events, 2);
    expect(rows).toHaveLength(1);
    expect(rows[0]!.events).toEqual([0, 1, 2]);
  });
});

describe('afp_areq4 the verbosity knob', () => {
  const events = () => [
    log(),
    user('Build it'),
    thinking('Plan'),
    ...read('a', 'a.rs'),
    ...read('b', 'b.rs'),
    ...bash('c', 'cargo build'),
    message('Built.'),
  ];

  it('level 0 is the messages and one line per turn of work', () => {
    const rows = presentActivity(events(), 0);
    expect(rows.map(row => row.kind)).toEqual(['hidden', 'event', 'summary', 'event']);
    expect(rows[2]!.title).toMatch(/^Worked \d+s$/);
    expect(rows[2]!.detail).toBe('read 2 files · ran 1 command · 1 thought');
  });

  it('thoughts are a one-line stub at 1 and full at 2', () => {
    expect(presentActivity(events(), 1)[2]).toMatchObject({ title: 'Thinking', clampLines: 1 });
    expect(presentActivity(events(), 2)[2]!.clampLines).toBeNull();
  });

  it('cycles and parses', () => {
    expect([0, 1, 2, 3].map(level => nextVerbosity(level as Verbosity))).toEqual([1, 2, 3, 0]);
    expect(parseVerbosity('2')).toBe(2);
    expect(parseVerbosity('loud')).toBe(1);
  });
});

describe('afp_areq1 nothing is lost', () => {
  it('at every level, expanding everything reaches every event exactly once', () => {
    const events = [
      log(),
      user('x'),
      ...read('a', 'a'),
      ...read('b', 'b'),
      log(),
      ...bash('c', 'c'),
      message('m'),
    ];
    for (const level of [0, 1, 2, 3] as Verbosity[]) {
      const rows = presentActivity(events, level);
      expect(allEvents(rows)).toEqual(events.map((_, i) => i));
      const flat = flattenRows(rows, expandableRowIds(rows));
      expect(flat.flatMap(({ row }) => row.events).sort((a, b) => a - b)).toEqual(
        events.map((_, i) => i),
      );
    }
  });
});

describe('the classification and the time→row index', () => {
  it('classifies shell commands by what they do', () => {
    const exec = (cmd: string) => ({
      type: 'tool_use',
      tool_name: 'exec_command',
      tool_args: { cmd },
    });
    expect(classifyEvent(exec('cat "Cargo.toml"'))).toBe('read');
    expect(classifyEvent(exec('grep -rn x src'))).toBe('search');
    expect(classifyEvent(exec('cargo test'))).toBe('command');
    expect(classifyEvent({ type: 'llm_usage' })).toBe('technical');
  });

  it('finds the last row at or before a moment', () => {
    const rows = presentActivity([user('a'), message('b'), message('c')], 1);
    const flat = flattenRows(rows, new Set());
    expect(rowIndexAtTime(flat, rows[1]!.startMs + 1)).toBe(1);
    expect(rowIndexAtTime(flat, 0)).toBe(0);
  });
});

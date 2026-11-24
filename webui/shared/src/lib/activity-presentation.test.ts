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
      'Agent(tests)',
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

  it("titles a Codex shell call with Claude Code's verbs, never its raw tool name", () => {
    const exec = (id: string, cmd: string, output = 'ok') =>
      call(id, 'exec_command', { cmd }, output);
    const rows = presentActivity(
      [
        ...exec('c1', 'cat "Cargo.toml"', '[package]\nname = "x"\n'),
        message('next'),
        ...exec('c2', "sed -n '1,40p' src/lib.rs", 'mod a;\n'),
        message('then'),
        ...exec('c3', 'cargo test'),
      ],
      2,
    );
    const titles = rows.map(row => row.title);
    expect(titles).toContain('Read(Cargo.toml)');
    expect(titles).toContain('Read(src/lib.rs)');
    expect(titles).toContain('Bash(cargo test)');
    expect(titles.join(' ')).not.toContain('exec_command');
    expect(rows.find(row => row.title === 'Read(Cargo.toml)')!.detail).toBe('Read 2 lines');
  });

  it('finds the last row at or before a moment', () => {
    const rows = presentActivity([user('a'), message('b'), message('c')], 1);
    const flat = flattenRows(rows, new Set());
    expect(rowIndexAtTime(flat, rows[1]!.startMs + 1)).toBe(1);
    expect(rowIndexAtTime(flat, 0)).toBe(0);
  });
});

describe('afp_areq3b a sub-agent is one row', () => {
  it("Codex: the spawn, the sub-agent's prompt, its final message and the parent's completion", () => {
    const id = '01a1fa74-e541-7c01-b40f-0f7a83b61bba';
    const events = [
      user('Write the tests with a sub-agent.'),
      ...call(
        's',
        'spawn_agent',
        { task_name: 'validation_tests', message: 'You are a sub-agent.\nWrite tests.' },
        `{"agent_id":"${id}","nickname":"Heisenberg"}`,
      ),
      user('You are a sub-agent.\nWrite tests.'),
      ...bash('b', 'cargo test'),
      ...call('w', 'wait_agent', { timeout_ms: 30000 }, 'agent ids must be non-empty'),
      message('Created the tests.\nAll pass.'),
      message('Both are done.'),
      message(`Sub-agent ${id} completed:\nCreated the tests.\nAll pass.\n`),
    ];
    const rows = presentActivity(events, 2, { live: false });
    expect(rows.map(row => row.title)).toEqual([
      'Write the tests with a sub-agent.',
      'Agent(validation_tests)',
      'Bash(cargo test)',
      'Both are done.',
    ]);
    const agent = rows[1]!;
    expect(agent.category).toBe('subagent');
    expect(agent.text).toBe('Created the tests.\nAll pass.');
    expect(agent.detail).toMatch(/^Done \(\d+s\)$/);
    // The prompt, the wait, the sub-agent's own message and the completion are its events.
    expect(agent.events.map(i => (events[i] as { type: string }).type)).toEqual([
      'tool_use',
      'tool_result',
      'user_input',
      'tool_use',
      'tool_result',
      'thought',
      'thought',
    ]);
    expect(allEvents(rows)).toEqual(events.map((_, i) => i));
  });

  it('Claude Code: the Task call, the prompt and the <task-notification> with its usage', () => {
    const prompt = 'Create unit tests for src/utils.rs.\n';
    const events = [
      ...call(
        'claude-task-tests',
        'Task',
        { description: 'Create unit tests', prompt },
        'Async agent launched successfully.\nagentId: aadf89a49dc922f83 (internal ID)',
      ),
      user(prompt),
      user(
        '<task-notification>\n<tool-use-id>claude-task-tests</tool-use-id>\n<status>completed</status>\n' +
          '<result>Created 5 tests.</result>\n<usage><subagent_tokens>12345</subagent_tokens>' +
          '<tool_uses>4</tool_uses><duration_ms>62000</duration_ms></usage>\n</task-notification>',
      ),
      message('Created 5 tests.'),
    ];
    const rows = presentActivity(events, 1, { live: false });
    expect(rows).toHaveLength(1);
    expect(rows[0]!.title).toBe('Agent(Create unit tests)');
    expect(rows[0]!.detail).toBe('Done (4 tool uses · 12.3k tokens · 1m 2s)');
    expect(rows[0]!.text).toBe('Created 5 tests.');
    // FST-B-44: the prompt it was started with, as the call gave it.
    expect(rows[0]!.prompt).toBe('Create unit tests for src/utils.rs.');
  });

  it('a sub-agent with no report yet is running in a live session', () => {
    const events = call('t', 'Task', { description: 'tests', prompt: 'p' }, 'agentId: abc');
    expect(presentActivity(events, 1)[0]!.detail).toBe('Running…');
    expect(presentActivity(events, 1)[0]!.state).toBe('running');
    expect(presentActivity(events, 1, { live: false })[0]!.detail).toBe('Launched');
  });
});

describe('afp_areq2 a call the harness refused is technical', () => {
  it('`unsupported call: …` is hidden, reachable from the row before it', () => {
    const events = [
      user('Notify the parent.'),
      ...call(
        'n',
        'send_message',
        { target: '/root', message: 'done' },
        'unsupported call: send_message',
        {
          exit_code: 4294967295,
        },
      ),
      message('Done.'),
    ];
    const rows = presentActivity(events, 1);
    expect(rows.map(row => row.kind)).toEqual(['event', 'hidden', 'event']);
    expect(rows[1]!.marker).toBe(false);
    expect(hiddenAfter(rows, 0)?.members[0]!.title).toBe(
      'send_message · unsupported call: send_message',
    );
    expect(rows.some(row => row.state === 'failed')).toBe(false);
    // Level 3 shows it as a quiet row.
    const everything = presentActivity(events, 3);
    expect(everything[1]!.kind).toBe('technical');
    expect(allEvents(rows)).toEqual(events.map((_, i) => i));
  });
});

describe("afp_areq2 a nudge the agent's harness sends as the user is technical", () => {
  it('"[Your previous response had no visible output…]" is no user row', () => {
    const nudge = user(
      '[Your previous response had no visible output. Please continue and produce a user-visible response.]',
    );
    const events = [user('Go'), message('Working.'), nudge, message('Done.')];
    const rows = presentActivity(events, 1);
    expect(rows.map(row => `${row.kind}:${row.category}`)).toEqual([
      'event:user',
      'event:message',
      'hidden:technical',
      'event:message',
    ]);
    expect(presentActivity(events, 3)[2]!.title).toMatch(/^user_input · \[Your previous response/);
    // Level 0: it does not start a turn.
    expect(presentActivity(events, 0).filter(row => row.category === 'user')).toHaveLength(1);
  });
});

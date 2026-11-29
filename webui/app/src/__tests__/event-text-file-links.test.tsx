/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A file path in a tool's output, or in the command output `ah serve` turns
 * into log events, is a clickable link on the WebUI timeline
 * (`specs/Clickable-Identifiers.md` CLK-AREQ1, CLK-AREQ9; § "Source-map
 * format"). The marks come only from the recorder's annotation stage, as
 * event-text `identifier_spans` batches; the feed places them and recognizes
 * nothing, so a path the stage did not mark stays plain.
 *
 * No mocks: the real `ActivityFeed` renders production-shaped wire events
 * (the shapes `crates/ah-rest-api-contract` serializes).
 */

import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ActivityFeed } from '../components/task-details/ActivityFeed';
import type { SessionEvent } from '../lib/api';

afterEach(cleanup);

const START = Date.UTC(2026, 10, 28, 10, 0, 0);

/** An event-text batch as the stage writes it: one file mark over `[start, end)`. */
function identifierSpans(
  start: number,
  end: number,
  path: string,
  where: { eventTimestamp: number; lineText?: string },
): SessionEvent {
  return {
    type: 'identifier_spans',
    source: 0,
    timestamp: String(BigInt(where.eventTimestamp) * 1_000_000n + 7n),
    event_timestamp: where.eventTimestamp,
    line_text: where.lineText ?? '',
    retracted: [],
    spans: [
      {
        kind: 0,
        start,
        end,
        id_kind: 'file',
        targets: [
          { path, exists: true, is_dir: false, modified_in_session: false, key: `file:${path}` },
        ],
      },
    ],
  } as unknown as SessionEvent;
}

function feed(events: SessionEvent[]) {
  return render(() => (
    <div style={{ height: '800px' }}>
      <ActivityFeed
        sessionId="s-links"
        sessionStatus="completed"
        initialEvents={events}
        initialEventsOwnerSessionId="s-links"
        subscribeToSessionEvents={() => () => {}}
        verbosity={3}
      />
    </div>
  ));
}

/** Open every row that has a disclosure, so its output is drawn. */
async function openAll(container: HTMLElement) {
  for (const toggle of container.querySelectorAll<HTMLElement>('[data-af-disclosure]')) {
    if (toggle.getAttribute('aria-expanded') !== 'true') fireEvent.click(toggle);
  }
}

describe('file paths in event text are links on the WebUI timeline', () => {
  it('a path in a tool result is a link to its file', async () => {
    const output = 'compiling\nerror at src/parser.rs:3: unused\nsee also src/other.rs';
    const start = [...'compiling\nerror at '].length;
    const end = start + 'src/parser.rs:3'.length;
    const resultAt = START + 2000;
    const { container } = feed([
      { type: 'user_input', content: 'Build it', timestamp: START },
      {
        type: 'tool_use',
        tool_name: 'Bash',
        tool_args: { command: 'cargo build' },
        tool_execution_id: 'c1',
        timestamp: START + 1000,
      },
      {
        type: 'tool_result',
        tool_name: 'Bash',
        tool_output: output,
        tool_execution_id: 'c1',
        status: 'completed',
        timestamp: resultAt,
      },
      identifierSpans(start, end, 'src/parser.rs', { eventTimestamp: resultAt }),
    ] as unknown as SessionEvent[]);

    await waitFor(() => expect(container.textContent).toContain('cargo build'));
    await openAll(container);
    const link = await waitFor(() => {
      const found = container.querySelector<HTMLElement>(
        '[data-testid="activity-file-link"][data-file-path="src/parser.rs"]',
      );
      expect(found).toBeTruthy();
      return found!;
    });
    expect(link.textContent).toBe('src/parser.rs:3');
    // The stage marked nothing else: the other path stays plain text.
    expect(container.querySelector('[data-file-path="src/other.rs"]')).toBeNull();
  });

  it('a path in command output ah serve logged is a link, placed by the text the batch carries', async () => {
    // Two output chunks of one command logged in the same millisecond: the
    // batch's `event_timestamp` names both, so it is placed by its text.
    const at = START + 3000;
    const first = 'running tests';
    const second = 'failure in src/lib.rs line 9';
    const start = 'failure in '.length;
    const end = start + 'src/lib.rs'.length;
    const { container } = feed([
      { type: 'user_input', content: 'Test it', timestamp: START },
      { type: 'log', level: 'info', message: first, tool_execution_id: '7', timestamp: at },
      { type: 'log', level: 'info', message: second, tool_execution_id: '7', timestamp: at },
      identifierSpans(start, end, 'src/lib.rs', { eventTimestamp: at, lineText: second }),
    ] as unknown as SessionEvent[]);

    await waitFor(() => expect(container.textContent).toContain('Test it'));
    await openAll(container);
    const link = await waitFor(() => {
      const found = container.querySelector<HTMLElement>(
        '[data-testid="activity-file-link"][data-file-path="src/lib.rs"]',
      );
      expect(found).toBeTruthy();
      return found!;
    });
    expect(link.textContent).toBe('src/lib.rs');
  });
});

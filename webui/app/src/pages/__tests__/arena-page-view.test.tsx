/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena page as rendered: the production View over the production
 * ViewModel (WTA-AREQ3). A battle a side does not complete shows that side's
 * reason in its pane and offers New battle and Retry in place of the vote row;
 * a running battle can be cancelled (ARENA-7; ArenaMode.md § When an answer
 * does not complete).
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { createStandInArenaServices } from '../../stand-ins/arena';
import { ArenaPageView } from '../arena/ArenaPageView';
import { createArenaPageVM } from '../arena/arena-page-vm';
import type { ArenaBattleAnswers, ArenaServices } from '../arena/services';

afterEach(cleanup);

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, lines: string[]): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `arena-view-${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, `${lines.join('\n')}\n`);
  return `log: ${path}`;
}

function renderArena(startBattle: ArenaServices['startBattle']) {
  const services: ArenaServices = { startBattle, vote: createStandInArenaServices().vote };
  render(() => <ArenaPageView {...createArenaPageVM(services, { prompt: 'Which is faster?' })} />);
  fireEvent.click(screen.getByRole('button', { name: 'Battle!' }));
}

const pane = (label: string) => screen.getByRole('region', { name: label });
const voteButtons = () => screen.queryAllByRole('button', { name: /is better|Tie|Both bad/ });

describe('ArenaPageView: a battle that does not complete', () => {
  it('a failed side says why in its pane; New battle and Retry replace the vote row', async () => {
    renderArena(
      async (): Promise<ArenaBattleAnswers> => ({
        responseA: 'TCP is reliable.',
        responseB: '',
        failureB: { end: 'failed', reason: 'The provider answered 503' },
      }),
    );
    const ended = await screen.findByTestId('arena-ended');
    const log = writeTestLog('side-failed', [
      `pane A=${pane('Model A').textContent ?? ''}`,
      `pane B=${pane('Model B').textContent ?? ''}`,
      `row=${ended.textContent ?? ''}`,
    ]);
    expect(within(pane('Model B')).getByTestId('arena-side-end').textContent, log).toBe(
      'The provider answered 503',
    );
    expect(within(pane('Model B')).queryByText('Writing…'), log).toBeNull();
    expect(within(pane('Model A')).queryByTestId('arena-side-end'), log).toBeNull();
    expect(pane('Model A').textContent, log).toContain('TCP is reliable.');
    expect(voteButtons(), log).toEqual([]);
    expect(within(ended).getByRole('button', { name: 'Retry' }), log).toBeTruthy();
    expect(within(ended).getByRole('button', { name: 'New battle' }), log).toBeTruthy();

    // Retry asks again: the panes write again.
    fireEvent.click(within(ended).getByRole('button', { name: 'Retry' }));
    expect(screen.queryByTestId('arena-ended'), log).toBeNull();
  });

  it('a running battle can be cancelled: no vote and no Retry', () => {
    renderArena(() => new Promise(() => {}));
    const log = writeTestLog('cancelled', ['services=a start that never answers; Cancel battle']);
    // While the answers run the votes wait for both answers.
    expect(
      voteButtons().every(b => (b as HTMLButtonElement).disabled),
      log,
    ).toBe(true);
    expect(voteButtons()[0]?.getAttribute('title'), log).toBe('Waiting for both answers');
    fireEvent.click(screen.getByTestId('arena-cancel'));
    const ended = screen.getByTestId('arena-ended');
    expect(voteButtons(), log).toEqual([]);
    expect(within(ended).queryByRole('button', { name: 'Retry' }), log).toBeNull();
    expect(within(ended).getByRole('button', { name: 'New battle' }), log).toBeTruthy();
    expect(
      within(pane('Model A')).getByTestId('arena-side-end').getAttribute('data-end'),
      log,
    ).toBe('cancelled');
  });

  it('both answers complete: the vote row and no ended row (control)', async () => {
    renderArena(async () => ({ responseA: 'A', responseB: 'B' }));
    await screen.findByText('A');
    const log = writeTestLog('completed', [`votes=${voteButtons().length}`]);
    expect(voteButtons(), log).toHaveLength(4);
    expect(screen.queryByTestId('arena-ended'), log).toBeNull();
    expect(screen.queryAllByTestId('arena-side-end'), log).toEqual([]);
  });
});

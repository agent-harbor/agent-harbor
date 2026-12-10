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
    // The first start reports side B failed; the retry's start keeps writing.
    let starts = 0;
    renderArena(
      (): Promise<ArenaBattleAnswers> =>
        (starts += 1) === 1
          ? Promise.resolve({
              responseA: 'TCP is reliable.',
              responseB: '',
              failureB: { end: 'failed', reason: 'The provider answered 503' },
            })
          : new Promise(() => {}),
    );
    const ended = await screen.findByTestId('arena-ended');
    const log = writeTestLog('side-failed', [
      `pane A=${pane('Model A').textContent ?? ''}`,
      `pane B=${pane('Model B').textContent ?? ''}`,
      `row=${ended.textContent ?? ''}`,
      `status=${screen.getByTestId('arena-status').textContent ?? ''}`,
    ]);
    // The ended pane shows no skeleton: nothing is being written.
    expect(pane('Model B').querySelector('[data-skeleton]'), log).toBeNull();
    // The end is announced by the page's status region, which stays mounted.
    expect(screen.getByTestId('arena-status').getAttribute('role'), log).toBe('status');
    expect(screen.getByTestId('arena-status').textContent, log).toContain(
      'Model B: The provider answered 503',
    );
    expect(within(pane('Model B')).getByTestId('arena-side-end').textContent, log).toBe(
      'The provider answered 503',
    );
    expect(within(pane('Model B')).queryByText('Writing…'), log).toBeNull();
    expect(within(pane('Model A')).queryByTestId('arena-side-end'), log).toBeNull();
    expect(pane('Model A').textContent, log).toContain('TCP is reliable.');
    expect(voteButtons(), log).toEqual([]);
    expect(within(ended).getByRole('button', { name: 'Retry' }), log).toBeTruthy();
    expect(within(ended).getByRole('button', { name: 'New battle' }), log).toBeTruthy();

    // Retry asks again: the panes write again, and the focus is on Cancel battle.
    const retry = within(ended).getByRole('button', { name: 'Retry' });
    retry.focus();
    fireEvent.click(retry);
    expect(screen.queryByTestId('arena-ended'), log).toBeNull();
    expect(within(pane('Model B')).getByText('Writing…'), log).toBeTruthy();
    expect(pane('Model B').querySelector('[data-skeleton]'), log).not.toBeNull();
    await Promise.resolve();
    expect(document.activeElement, log).toBe(screen.getByTestId('arena-cancel'));
  });

  it('a running battle can be cancelled: no vote and no Retry', async () => {
    renderArena(() => new Promise(() => {}));
    const lines = ['services=a start that never answers; Cancel battle'];
    // While the answers run the votes wait for both answers.
    expect(voteButtons()).toHaveLength(4);
    expect(voteButtons().every(b => (b as HTMLButtonElement).disabled)).toBe(true);
    expect(voteButtons()[0]?.getAttribute('title')).toBe('Waiting for both answers');
    const cancel = screen.getByTestId('arena-cancel');
    cancel.focus();
    fireEvent.click(cancel);
    await Promise.resolve();
    const ended = screen.getByTestId('arena-ended');
    lines.push(
      `row=${ended.textContent ?? ''}`,
      `status=${screen.getByTestId('arena-status').textContent ?? ''}`,
      `focus=${document.activeElement?.textContent ?? ''}`,
    );
    const log = writeTestLog('cancelled', lines);
    // The focus does not fall to the page: New battle, the row's one action.
    expect(document.activeElement?.textContent, log).toBe('New battle');
    expect(screen.getByTestId('arena-status').textContent, log).toContain('Battle cancelled');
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

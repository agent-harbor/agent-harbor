/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ13 (specs/WebUI-Testing-Architecture.md): the stand-ins of the GUI,
 * TUI and RAW LLM views replay real recordings. Every recorded fixture names
 * the scenario file that produced it, and the stories of the three views load
 * only such fixtures, through stand-ins that serve the recording unchanged.
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

import { RECORDED_FIXTURES } from '..';
import { recordedTaskDetailsFixture } from '../../../pages/recorded-task-details';

const FIXTURES_DIR = resolve(__dirname, '..');
const REPO_ROOT = resolve(__dirname, '../../../../../../..');
const STORIES = resolve(__dirname, '../../../pages/TaskDetails.stories.tsx');

describe('wta_areq13 recorded fixtures', () => {
  const dirs = readdirSync(FIXTURES_DIR).filter(
    name => name !== '__tests__' && statSync(join(FIXTURES_DIR, name)).isDirectory(),
  );

  it('every fixture directory is a recording that names its scenario file', () => {
    expect(dirs.length).toBeGreaterThan(0);
    for (const dir of dirs) {
      const meta = JSON.parse(readFileSync(join(FIXTURES_DIR, dir, 'meta.json'), 'utf8')) as {
        name: string;
        scenario: string;
      };
      expect(meta.name).toBe(dir);
      expect(meta.scenario).toMatch(/\.ya?ml$/);
      expect(existsSync(join(REPO_ROOT, meta.scenario)), meta.scenario).toBe(true);
    }
    expect(RECORDED_FIXTURES.map(fixture => fixture.meta.name).sort()).toEqual([...dirs].sort());
  });

  it('the stories of the three views load only recorded fixtures', () => {
    const source = readFileSync(STORIES, 'utf8');
    const recordedImports = new Set(
      [
        ...(/import \{([^}]*)\} from '\.\.\/fixtures\/recorded';/.exec(source)?.[1] ?? '').split(
          ',',
        ),
      ]
        .map(name => name.trim())
        .filter(Boolean),
    );
    const views = ['Gui', 'Tui', 'RawLlm'] as const;
    const stories = [
      ...source.matchAll(/export const (\w+(?:Gui|Tui|RawLlm)): Story = \{([\s\S]*?)\n\};/g),
    ];
    for (const view of views) {
      expect(stories.filter(([, name]) => name!.endsWith(view)).length).toBe(
        RECORDED_FIXTURES.length,
      );
    }
    for (const [, name, body] of stories) {
      const call = /recordedTaskDetailsFixture\((\w+), '([\w-]+)'\)/.exec(body!);
      expect(call, name).not.toBeNull();
      expect(recordedImports.has(call![1]!), name).toBe(true);
    }
  });

  it('the stand-ins serve the recording unchanged', () => {
    for (const recorded of RECORDED_FIXTURES) {
      const gui = recordedTaskDetailsFixture(recorded, 'activity');
      expect(gui.events.slice(0, -1)).toEqual(recorded.wireEvents);
      expect(gui.events.at(-1)).toMatchObject({ type: 'status', status: 'completed' });
      const tui = recordedTaskDetailsFixture(recorded, 'terminal');
      expect(tui.ptyFrames).toBe(recorded.ptyFrames);
      expect(tui.session.status).toBe('completed');
      const rawLlm = recordedTaskDetailsFixture(recorded, 'raw-llm');
      expect(rawLlm.llmTraffic?.list).toBe(recorded.trafficList);
      expect(rawLlm.llmTraffic?.exchanges).toBe(recorded.trafficExchanges);
    }
  });
});

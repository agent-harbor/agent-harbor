/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one model-name mapping (assets/model-names.json) over every model id the
 * recordings and the scenario files name: each has a user-facing name that is
 * not the raw id. And the stand-in's session takes its agent and model from the
 * replayed recording, never from a fixture default.
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';

import { RECORDED_FIXTURES, recordedAgent, recordedModel } from '..';
import { recordedTaskDetailsFixture } from '../../../pages/recorded-task-details';
import { defaultTaskDetailsFixture } from '../../../pages/task-details-mock-services';

const REPO_ROOT = resolve(__dirname, '../../../../../../..');

/** The model ids a recording names: its meta, its LLM traffic and its wire requests. */
function recordingModels(): string[] {
  const ids = new Set<string>();
  for (const recorded of RECORDED_FIXTURES) {
    if (recorded.meta.model) ids.add(recorded.meta.model);
    for (const exchange of recorded.trafficList.exchanges) {
      if (exchange.model) ids.add(exchange.model);
    }
    for (const event of recorded.wireEvents) {
      if (event.type === 'llm_request' && event.model) ids.add(event.model);
    }
  }
  ids.delete('unknown');
  return [...ids];
}

function yamlFiles(dir: string, out: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) yamlFiles(path, out);
    else if (/\.ya?ml$/.test(name)) out.push(path);
  }
  return out;
}

/** The model ids the scenario files and the recorder name (`modelId:`, `model:`, `model=`). */
function scenarioModels(): string[] {
  const ids = new Set<string>();
  const files = [
    ...yamlFiles(join(REPO_ROOT, 'tests/scenarios')),
    ...yamlFiles(join(REPO_ROOT, 'tests/e2e-tests/acp-client-runs-scenario/scenarios')),
  ];
  for (const file of files) {
    for (const match of readFileSync(file, 'utf8').matchAll(
      /\b(?:modelId|model):\s*["']?([a-z][\w.:/@-]*)/g,
    )) {
      ids.add(match[1]!);
    }
  }
  const recorder = readFileSync(join(REPO_ROOT, 'scripts/record-webui-fixtures.sh'), 'utf8');
  for (const match of recorder.matchAll(/\bmodel=([a-z][\w.-]*)/g)) ids.add(match[1]!);
  return [...ids];
}

describe('the model-name mapping over the recordings and the scenarios', () => {
  const ids = [...new Set([...recordingModels(), ...scenarioModels()])];

  it('finds the models', () => {
    expect(ids).toEqual(expect.arrayContaining(['gpt-5.1-codex', 'claude-sonnet-4-5']));
  });

  it.each(ids.map(id => [id]))('%s has a name that is not its id', id => {
    const name = modelDisplayName(id);
    expect(name).not.toBe('');
    expect(name).not.toBe(id);
    expect(name).not.toMatch(/^(claude|gpt)-|-\d{8}$/);
  });
});

describe('the stand-in session is the recording’s', () => {
  it.each(RECORDED_FIXTURES.map(recorded => [recorded.meta.name, recorded] as const))(
    '%s: its agent and model come from the recording',
    (_name, recorded) => {
      const model = recordedModel(recorded);
      expect(model).toBeTruthy();
      expect(recordedAgent(recorded).settings?.['model']).toBe(model);
      for (const fixture of [
        defaultTaskDetailsFixture({}, recorded),
        recordedTaskDetailsFixture(recorded, 'activity'),
      ]) {
        expect(fixture.session.agent.settings?.['model']).toBe(model);
        expect(fixture.session.agent.type).toBe(recordedAgent(recorded).type);
      }
    },
  );

  it('no fixture default names claude-opus-4-7', () => {
    for (const recorded of RECORDED_FIXTURES) {
      expect(JSON.stringify(defaultTaskDetailsFixture({}, recorded).session.agent)).not.toContain(
        'opus-4-7',
      );
    }
  });
});

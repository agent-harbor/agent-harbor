/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Task Details default view and its remembered choice
 * (specs/WebUI-PRD.md, "View switch", amended 2026-11-04). Pure functions
 * over a fake `Storage`, so no mock is needed beyond the storage itself.
 */

import { describe, expect, it } from 'vitest';

import {
  CENTER_VIEW_STORAGE_KEY,
  centerViewFor,
  readCenterViewPreference,
  sessionHasTerminal,
  writeCenterViewPreference,
  type PreferenceStorage,
} from '../center-view-vm';

function memoryStorage(): PreferenceStorage & { values: Map<string, string> } {
  const values = new Map<string, string>();
  return {
    values,
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => {
      values.set(key, value);
    },
  };
}

describe('center view', () => {
  it('opens on the terminal for a session that has one, unless the viewer chose otherwise', () => {
    expect(centerViewFor({ hasTerminal: true, preference: null })).toBe('terminal');
    expect(centerViewFor({ hasTerminal: true, preference: 'activity' })).toBe('activity');
    expect(centerViewFor({ hasTerminal: true, preference: 'terminal' })).toBe('terminal');
  });

  it('opens on Activity for a session with no terminal, whatever the choice', () => {
    expect(centerViewFor({ hasTerminal: false, preference: 'terminal' })).toBe('activity');
    expect(centerViewFor({ hasTerminal: false, preference: null })).toBe('activity');
  });

  it('decides nothing before the session is known', () => {
    expect(sessionHasTerminal(undefined)).toBeUndefined();
    expect(centerViewFor({ hasTerminal: undefined, preference: 'terminal' })).toBeNull();
  });

  it('treats an ACP launch as having no terminal', () => {
    expect(sessionHasTerminal({ agent: {} })).toBe(true);
    expect(sessionHasTerminal({})).toBe(true);
    expect(
      sessionHasTerminal({ agent: { acpStdioLaunchCommand: { binary: 'x', args: [] } } }),
    ).toBe(false);
    expect(
      sessionHasTerminal({ agent: { acp_stdio_launch_command: { binary: 'x', args: [] } } }),
    ).toBe(false);
  });

  it('remembers the choice, and ignores what it did not write', () => {
    const storage = memoryStorage();
    expect(readCenterViewPreference(storage)).toBeNull();
    writeCenterViewPreference('activity', storage);
    expect(storage.values.get(CENTER_VIEW_STORAGE_KEY)).toBe('activity');
    expect(readCenterViewPreference(storage)).toBe('activity');
    storage.values.set(CENTER_VIEW_STORAGE_KEY, 'garbage');
    expect(readCenterViewPreference(storage)).toBeNull();
  });

  it('survives storage that throws', () => {
    const throwing: PreferenceStorage = {
      getItem: () => {
        throw new Error('blocked');
      },
      setItem: () => {
        throw new Error('quota');
      },
    };
    expect(readCenterViewPreference(throwing)).toBeNull();
    expect(() => writeCenterViewPreference('terminal', throwing)).not.toThrow();
    expect(readCenterViewPreference(undefined)).toBeNull();
  });

  it('RAW LLM is remembered and shown with or without a terminal (TDP-AREQ24)', () => {
    const storage = memoryStorage();
    writeCenterViewPreference('raw-llm', storage);
    expect(readCenterViewPreference(storage)).toBe('raw-llm');
    expect(centerViewFor({ hasTerminal: true, preference: 'raw-llm' })).toBe('raw-llm');
    expect(centerViewFor({ hasTerminal: false, preference: 'raw-llm' })).toBe('raw-llm');
    expect(centerViewFor({ hasTerminal: false, preference: 'terminal' })).toBe('activity');
  });
});

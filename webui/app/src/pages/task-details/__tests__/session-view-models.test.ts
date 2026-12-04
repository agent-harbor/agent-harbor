/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Where each session's LLM query and selection are kept on the task page
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ26; the LLM view, LTV-AREQ7): the
 * focused session's in the page URL, any other's in its own model, in memory.
 * When the focus moves to a session that is on the page (the Manager beside
 * its reframed question), its query and selection move into the URL, and back
 * into memory when the focus leaves it.
 *
 * The models are the production ones (`createSessionViewModels`). Two
 * stand-ins, justified:
 * - The page URL is a memory store with the URL store's interface: the
 *   handoff is the module's own logic, and the router adds nothing it reads.
 * - The LLM traffic services are an empty object: no view is opened here, so
 *   nothing reads traffic (a read would throw, which the test would show).
 */

import { createRoot, createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import type { LlmTrafficServices } from '../../../components/llm-traffic/llm-traffic-services';
import { createMemoryTrafficStateStore } from '../../../viewmodel/llm-traffic-page-vm';
import { createSessionViewModels } from '../session-view-models';

const ASKER = 'asker-session';
const MANAGER = 'manager-session';
const OTHER = 'other-session';

function page() {
  return createRoot(dispose => {
    const [focused, setFocused] = createSignal<string | undefined>(ASKER);
    const url = createMemoryTrafficStateStore();
    const views = createSessionViewModels({
      sessionIds: () => [focused(), MANAGER],
      focusedSessionId: focused,
      urlLlmState: url,
      ended: () => false,
      recorded: () => false,
      watchOnlyDefault: () => false,
      terminalWsUrl: () => '',
      recordingUrl: () => '',
      llmTraffic: {} as LlmTrafficServices,
    });
    return { views, url, setFocused, dispose };
  });
}

describe("a session's LLM query and selection follow the focus (TDP-AREQ26)", () => {
  it("move the Manager's from memory to the URL when it is focused, and back", () => {
    const { views, url, setFocused, dispose } = page();
    // The asker is focused: its state is the URL's.
    views.of(ASKER)!.llm.setQuery('asker query');
    views.of(ASKER)!.llm.select('asker-exchange');
    expect(url.read()).toEqual({ query: 'asker query', selected: 'asker-exchange' });
    // The Manager's is its own, in memory: the URL is untouched.
    const manager = views.of(MANAGER)!;
    manager.llm.setQuery('manager query');
    manager.llm.select('manager-exchange');
    expect(url.read()).toEqual({ query: 'asker query', selected: 'asker-exchange' });
    expect(manager.llm.query()).toBe('manager query');

    // Focus moves to the Manager: its query and selection are the URL's now.
    setFocused(MANAGER);
    expect(url.read()).toEqual({ query: 'manager query', selected: 'manager-exchange' });
    expect(views.of(MANAGER)).toBe(manager);
    expect(manager.llm.query()).toBe('manager query');
    expect(manager.llm.selectedId()).toBe('manager-exchange');
    // A change made while focused goes to the URL.
    manager.llm.setQuery('manager query, refined');
    expect(url.read().query).toBe('manager query, refined');

    // And back: the focus leaves the Manager, which keeps its state in memory.
    setFocused(OTHER);
    expect(manager.llm.query()).toBe('manager query, refined');
    expect(manager.llm.selectedId()).toBe('manager-exchange');
    // A session with no state of its own starts on its newest exchange, the
    // filters kept.
    expect(url.read()).toEqual({ query: 'manager query, refined', selected: undefined });
    views.of(OTHER)!.llm.setQuery('other query');
    expect(manager.llm.query()).toBe('manager query, refined');
    dispose();
  });
});

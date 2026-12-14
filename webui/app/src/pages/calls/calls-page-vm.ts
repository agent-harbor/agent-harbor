/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls`, the call history (specs/WebUI-PRD.md WCALL-AREQ7): the browse
 * page's shell ({@link createBrowseShellVM}) around the user's call records,
 * read once when the page opens. A "was this urgent?" mark is sent to the hub
 * and shown at once. One that fails says so and leaves the question, so the
 * user can answer again.
 */

import { createMemo, createSignal } from 'solid-js';

import type { VoiceCallRecord, VoiceUrgentMark } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  createBrowseShellVM,
  type BrowseShellServices,
} from '../../components/browse-page/browse-shell-vm';
import { callHistory } from '../../lib/voice/calls/history';

/** The hub's call records, as the page reads and marks them. */
export interface CallRecordsApi {
  list(): Promise<VoiceCallRecord[]>;
  mark(id: string, mark: VoiceUrgentMark): Promise<void>;
}

export interface CallsPageServices extends BrowseShellServices {
  records: CallRecordsApi;
}

export interface CallsPageOptions {
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
}

export type CallsPageState = 'loading' | 'ready' | 'error';

export function createCallsPageVM(services: CallsPageServices, opts: CallsPageOptions = {}) {
  const shell = createBrowseShellVM(services, opts.sidebars ? { sidebars: opts.sidebars } : {});
  const [records, setRecords] = createSignal<VoiceCallRecord[]>([]);
  const [state, setState] = createSignal<CallsPageState>('loading');
  const [marking, setMarking] = createSignal<string | undefined>();
  const [markError, setMarkError] = createSignal<string | undefined>();

  const load = () => {
    setState('loading');
    services.records.list().then(
      list => {
        setRecords(list);
        setState('ready');
      },
      () => setState('error'),
    );
  };
  load();

  const mark = async (id: string, value: VoiceUrgentMark) => {
    setMarking(id);
    setMarkError(undefined);
    try {
      await services.records.mark(id, value);
      setRecords(all => all.map(r => (r.recordId === id ? { ...r, urgentMark: value } : r)));
    } catch {
      setMarkError(format(t`The mark was not saved. Answer again to retry.`));
    } finally {
      setMarking(undefined);
    }
  };

  return {
    ...shell,
    state,
    history: createMemo(() => callHistory(records())),
    marking,
    markError,
    mark,
    retry: load,
  };
}

export type CallsPageVM = ReturnType<typeof createCallsPageVM>;

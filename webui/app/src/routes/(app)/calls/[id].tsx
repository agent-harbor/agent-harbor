/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls/{id}`, one call's page (specs/WebUI-PRD.md WCALL-AREQ7), where `{id}`
 * is its ring's id; `?display=large` shows it in large-screen mode
 * (WCALL-AREQ9), and `?answer=1`, as a ring's system notification opens it,
 * answers the ring (WCALL-AREQ3). The route only wires the page's services,
 * the id and the query into its ViewModel (WTA-AREQ4), and drops `?answer=1`
 * once the page has acted on it, so a reload or Back does not answer again.
 */

import { useParams, useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { CallPageView } from '../../../pages/calls/CallPageView';
import { createCallPageVM } from '../../../pages/calls/call-page-vm';
import { useCallPageServices } from '../../../pages/calls/call-page-services-context';

export default function CallRoute(): JSX.Element {
  const params = useParams();
  const [search, setSearch] = useSearchParams();
  const vm = createCallPageVM(useCallPageServices(), {
    id: () => params['id'] ?? '',
    display: () => (typeof search['display'] === 'string' ? search['display'] : undefined),
    answerOnOpen: () => search['answer'] === '1',
    onAnswerOnOpenDone: () => setSearch({ answer: undefined }, { replace: true }),
  });
  return <CallPageView vm={vm} />;
}

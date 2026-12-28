/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls/{id}`, one call's page (specs/WebUI-PRD.md WCALL-AREQ7), where `{id}`
 * is its ring's id; `?display=large` shows it in large-screen mode
 * (WCALL-AREQ9). Opened by a ring's system notification, its history entry
 * carries the answer-on-open mark (lib/voice/calls/answer-on-open.ts), and the
 * page answers the ring (WCALL-AREQ3); the URL alone never answers, so a link
 * cannot. The route only wires the page's services, the id, the query and the
 * mark into its ViewModel (WTA-AREQ4), and clears the mark once the page has
 * acted on it, so a reload or Back does not answer again.
 */

import { useLocation, useNavigate, useParams, useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { opensToAnswer } from '../../../lib/voice/calls/answer-on-open';
import { CallPageView } from '../../../pages/calls/CallPageView';
import { createCallPageVM } from '../../../pages/calls/call-page-vm';
import { useCallPageServices } from '../../../pages/calls/call-page-services-context';

export default function CallRoute(): JSX.Element {
  const params = useParams();
  const [search] = useSearchParams();
  const location = useLocation();
  const navigate = useNavigate();
  const vm = createCallPageVM(useCallPageServices(), {
    id: () => params['id'] ?? '',
    display: () => (typeof search['display'] === 'string' ? search['display'] : undefined),
    answerOnOpen: () => opensToAnswer(location.state, params['id'] ?? ''),
    // The same entry, its URL unchanged, without the mark.
    onAnswerOnOpenDone: () =>
      navigate(`${location.pathname}${location.search}${location.hash}`, {
        replace: true,
        state: null,
      }),
  });
  return <CallPageView vm={vm} />;
}

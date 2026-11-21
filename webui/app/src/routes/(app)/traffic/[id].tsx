/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/traffic/{sessionId}` — the session's LLM traffic
 * (`specs/LLM-Traffic-Visualizer.md` § "WebUI page").
 *
 * The view model (`createLlmTrafficPageVM`, shared with the task page's RAW
 * LLM view) owns the data over the page's services; this route keeps the
 * query and the selection in the URL (`?q=…&x=…`), so a view can be bookmarked.
 */

import { useNavigate, useParams, useSearchParams } from '@solidjs/router';

import { LlmTrafficPageView } from '../../../pages/llm-traffic/LlmTrafficPageView';
import { useLlmTrafficServices } from '../../../pages/llm-traffic/services-context';
import { createLlmTrafficPageVM } from '../../../viewmodel/llm-traffic-page-vm';
import { readUrlState, writeUrlState } from '../../../viewmodel/llm-traffic-vm';

export default function LlmTrafficPage() {
  const params = useParams();
  const [searchParams, setSearchParams] = useSearchParams();
  const navigate = useNavigate();
  const vm = createLlmTrafficPageVM(useLlmTrafficServices(), () => params['id'] ?? '', {
    read: () => readUrlState(searchParams),
    write: (next, options) => setSearchParams(writeUrlState(next), options),
  });
  // GUI opens the task page at the exchange's moment.
  const atMoment = (ms: number) =>
    navigate(`/tasks/${encodeURIComponent(params['id'] ?? '')}?at=${Math.round(ms)}`);
  return <LlmTrafficPageView vm={vm} onGui={atMoment} />;
}

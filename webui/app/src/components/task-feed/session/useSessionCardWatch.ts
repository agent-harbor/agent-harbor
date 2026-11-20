/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard card's compact cost chip and its `level=card` watch stream
 * (REST-Service/API.md § Session watch streams; WebUI-PRD.md WDASH-AREQ1; M12a).
 *
 * A card opens its stream only while it is on screen (an IntersectionObserver),
 * and only when the page's transport is HTTP/2 (`WatchTransportGate`, in
 * webui/shared/src/viewmodel/watch-stream-vm.ts). Otherwise the chip shows the
 * list item's `cost`, which the dashboard refreshes every 30 seconds with the rest
 * of the list. The stream, its URL and the preference read come from the card's
 * services (`useSessionCardServices`), so a test or a story provides fakes.
 */

import { createEffect, createMemo, createSignal, on, onCleanup } from 'solid-js';

import type { Session } from '@agent-harbor/rest-client';
import {
  SessionCardWatchVM,
  type CardWatchState,
  WatchTransportGate,
  cardCostFigure,
  compactCostChip,
  createWatchStreamLimiter,
  listNextHopProtocolOf,
  type CompactCostChip,
} from '@agent-harbor/webui-shared/viewmodel/watch-stream-vm';
import { useSessionCardServices } from '../../../contexts/SessionCardServicesContext';

/** The page-wide transport decision and stream cap, shared by every dashboard card. */
// The protocol is read from the session list request's timing entry (REST-Service/API.md
// § Fallback over HTTP/1.1): that request completes before any card renders, and a watch
// stream's entry never exists while the stream is live.
const dashboardGate = new WatchTransportGate(() => {
  if (typeof performance === 'undefined' || typeof location === 'undefined') return undefined;
  const entries = performance.getEntriesByType('resource') as PerformanceResourceTiming[];
  return listNextHopProtocolOf(entries, location.origin);
});
const dashboardLimiter = createWatchStreamLimiter();

/** The card's compact cost chip, and the root element to hand the card view. */
export interface SessionCardWatch {
  costChip: () => CompactCostChip | null;
  rootRef: (element: HTMLElement) => void;
}

export function useSessionCardWatch(session: () => Session): SessionCardWatch {
  const services = useSessionCardServices();
  const [stream, setStream] = createSignal<CardWatchState>({ card: null, status: 'idle' });
  const [showRealCost, setShowRealCost] = createSignal(true);

  const vm = new SessionCardWatchVM(
    session().id,
    { openWatch: services.openWatch, watchUrl: services.watchUrl },
    dashboardGate,
    dashboardLimiter,
  );
  const unsubscribe = vm.subscribe(() => setStream(vm.state));

  // The preference is read only once the card has a figure to show, so a card with
  // no cost makes no request.
  const hasFigure = createMemo(() => cardCostFigure(stream(), session()) !== undefined);
  createEffect(
    on(hasFigure, has => {
      if (has) void services.readShowRealCost().then(value => setShowRealCost(value));
    }),
  );

  let observer: IntersectionObserver | undefined;
  const rootRef = (element: HTMLElement) => {
    if (typeof IntersectionObserver === 'undefined') return;
    observer?.disconnect();
    observer = new IntersectionObserver(entries => {
      const visible = entries.some(entry => entry.isIntersecting);
      vm.setVisible(visible);
    });
    observer.observe(element);
  };

  const costChip = createMemo(() =>
    compactCostChip(cardCostFigure(stream(), session()), showRealCost()),
  );

  onCleanup(() => {
    observer?.disconnect();
    unsubscribe();
    vm.dispose();
  });

  return { costChip, rootRef };
}

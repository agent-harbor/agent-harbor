/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BrowserHandoffInbox — the dashboard's list of pending browser handoffs
 * (BRW-AREQ2, specs/Browser-Automation/Browser-Command.md § "Handing the page
 * to a person"): {@link useBrowserHandoffs} polls the operator role's
 * requests and {@link BrowserHandoffCard} renders them. Renders nothing while
 * no handoff waits, so the dashboard is unchanged then.
 */

import type { JSX } from 'solid-js';

import { BrowserHandoffCard } from '@agent-harbor/webui-shared/components/inbox/BrowserHandoffCard';
import { useBrowserHandoffs, type UseBrowserHandoffsOptions } from '../../hooks/useBrowserHandoffs';

export function BrowserHandoffInbox(props: UseBrowserHandoffsOptions = {}): JSX.Element {
  const handoffs = useBrowserHandoffs(props);
  return (
    <BrowserHandoffCard vm={handoffs.vm} revision={handoffs.handoffs} onAnswered={handoffs.sync} />
  );
}

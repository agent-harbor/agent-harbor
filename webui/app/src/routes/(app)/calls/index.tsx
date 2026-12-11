/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls`, the call history (specs/WebUI-PRD.md WCALL-AREQ7), reached from
 * the hamburger menu. The route only wires the page's services into its
 * ViewModel (WTA-AREQ4).
 */

import type { JSX } from 'solid-js';

import { CallsPageView } from '../../../pages/calls/CallsPageView';
import { createCallsPageVM } from '../../../pages/calls/calls-page-vm';
import { useCallsPageServices } from '../../../pages/calls/calls-services-context';

export default function CallsRoute(): JSX.Element {
  return <CallsPageView vm={createCallsPageVM(useCallsPageServices())} />;
}

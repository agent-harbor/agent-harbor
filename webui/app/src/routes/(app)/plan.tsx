/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plan Page (IP-M12)
 *
 * Adds the WebUI "Plan" affordance described in
 * `milestones/Iterative-Planning.milestones.org` IP-M12. Mirrors the
 * CLI's `ah plan` and the TUI's Plan modal: the form captures a goal,
 * iteration mode (1 / auto / N), an optional output-path override, and
 * a list of related specs, then POSTs a request body to
 * `/api/v1/tasks` whose `prompt` field carries the `/plan
 * iterations=<v>` workflow directive (resolved server-side by the
 * shared `plan_resolver` helper, matching the CLI/TUI surfaces).
 *
 * The live output-path preview is computed client-side by
 * `PlanModalVM` using the same kebab-case inference rule as the CLI
 * (see `plan-modal-vm.ts`).
 *
 * Related-spec discovery (a multi-select pulling from the repository's
 * spec directory) is *deferred* in this milestone: the daemon does not
 * yet expose a `listSpecs`-style REST endpoint that would let the WebUI
 * enumerate the spec tree. The form accepts free-text spec paths
 * instead, and the value flows through into the request bundle
 * unchanged. Wiring a real multi-select is tracked as a follow-up.
 */

import { useNavigate } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { PlanPageView } from '../../pages/plan/PlanPageView';
import { createPlanPageVM } from '../../pages/plan/plan-page-vm';
import { usePlanTaskCreation } from '../../pages/plan/services-context';

export default function PlanPage(): JSX.Element {
  const navigate = useNavigate();
  const vm = createPlanPageVM({
    createTask: usePlanTaskCreation(),
    navigate: path => navigate(path),
  });
  return <PlanPageView vm={vm} />;
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

export default function ExecutorFleetRoute() {
  return (
    <>
      <Title>Executor Fleet - Agent Harbor</Title>
      <PlatformOnly feature="managedExecutors" featureLabel="Executor Fleet">
        {/* Platform implementation will be lazy-loaded here in future milestones */}
        <div>Platform feature placeholder</div>
      </PlatformOnly>
    </>
  );
}

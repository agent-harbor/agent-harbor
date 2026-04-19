/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

export default function SubscriptionRoute() {
  return (
    <>
      <Title>Subscription Management - Agent Harbor</Title>
      <PlatformOnly feature="billing" featureLabel="Subscription Management">
        {/* Platform implementation will be lazy-loaded here in future milestones */}
        <div>Platform feature placeholder</div>
      </PlatformOnly>
    </>
  );
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Title, Meta } from '@solidjs/meta';

export default function Settings() {
  return (
    <>
      <Title>Agent Harbor — Settings</Title>
      <Meta
        name="description"
        content="Configure Agent Harbor settings including tenant configuration, RBAC, API keys, and IDE integration"
      />
      <div class="flex-1 p-6">
        <div class="mx-auto max-w-4xl">
          <h1 class="mb-6 text-2xl font-bold text-white">Settings</h1>
          <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-6 shadow-lg">
            <p class="text-gray-400">Settings panel will be implemented here.</p>
            <p class="mt-2 text-sm text-gray-500">
              This will include tenant configuration, RBAC, API keys, and IDE integration settings.
            </p>
          </div>
        </div>
      </div>
    </>
  );
}

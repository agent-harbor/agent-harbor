/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The modules of the `ah-recording` Vite plugin (vite/ah-recording-plugin.ts).
 */

declare module 'ah-recording:index' {
  import type { RecordableScenario, RecordedFixture } from '~/stories/fixtures/recorded/types';

  /** Every recordable scenario, and whether it is recorded already. */
  export const scenarios: RecordableScenario[];
  /** Imports a scenario's recording (recording it once first, when it is not). */
  export const loaders: Record<string, () => Promise<RecordedFixture>>;
}

declare module 'ah-recording:*' {
  import type { RecordedFixture } from '~/stories/fixtures/recorded/types';

  /** The scenario's recording: its events, terminal and LLM traffic. */
  const recording: RecordedFixture;
  export default recording;
}

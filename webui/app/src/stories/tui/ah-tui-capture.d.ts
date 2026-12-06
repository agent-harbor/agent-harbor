/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The modules of the `ah-tui-capture` Vite plugin (vite/ah-tui-capture-plugin.ts).
 */

declare module 'ah-tui-capture:index' {
  import type { TuiCapture, TuiCardStyle, TuiTheme } from '~/stories/tui/types';

  export const themes: readonly TuiTheme[];
  /** The card styles (AAT-AREQ3). */
  export const styles: readonly TuiCardStyle[];
  /** The key scripts' names (`webui/app/src/stories/tui/scripts/<name>.json`). */
  export const scripts: string[];
  /** The recordable scenarios. */
  export const scenarios: string[];
  /** Imports `<scenario>/<style>/<theme>/<script>`, capturing it once first when it is not. */
  export const loaders: Record<string, () => Promise<TuiCapture>>;
}

declare module 'ah-tui-capture:*' {
  import type { TuiCapture } from '~/stories/tui/types';

  const capture: TuiCapture;
  export default capture;
}
